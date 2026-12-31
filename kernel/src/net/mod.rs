use core::slice;

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;

use crate::error::{Expected, Traced};
use crate::net::arp::ArpCache;
use crate::net::eth::{EtherType, EthernetHeader};
use crate::net::interface::{InterfaceEntry, InterfaceId, NetDevice};
use crate::net::ipv4::{Ipv4Header, Ipv4Proto};
use crate::net::route::RouteEntry;
use crate::param::TICKS_PER_SEC;
use crate::printf;
use crate::proc::{self, Channel};
use crate::spinlock::SpinLock;
use crate::trap::TICKS;

pub(crate) mod arp;
pub(crate) mod eth;
pub(crate) mod icmp;
pub(crate) mod interface;
pub(crate) mod ipv4;
pub(crate) mod loopback;
pub(crate) mod packet;
pub(crate) mod route;
pub(crate) mod socket;
pub(crate) mod udp;

const OUTGOING_QUEUE_SIZE: usize = 16;
const INCOMING_QUEUE_SIZE: usize = 16;

const ARP_RESOLVE_TIMEOUT: usize = 3 * TICKS_PER_SEC;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub enum NetError {
    NotConfigured = 1,
    QueueFull,
    TableFull,
    OutOfSocket,
    PortInUse,
    BadSocket,
    InvalidAddress,
    MalformedPacket,
    TransmitFailed,
    Interrupted,
    NetworkUnreachable,
    RouteNotFound,
    RouteExists,
    PacketTooLarge,
    OutOfMemory,
    InterfaceNotFound,
    GatewayUnreachable,
    ChecksumFailed,
    TimedOut,
    NotPermitted,
    AddressUnavailable,
    InvalidSocketType,
}

impl core::fmt::Display for NetError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            NetError::NotConfigured => write!(f, "network is not configured"),
            NetError::QueueFull => write!(f, "outgoing packet queue is full"),
            NetError::TableFull => write!(f, "table is full"),
            NetError::OutOfSocket => write!(f, "out of socket"),
            NetError::PortInUse => write!(f, "port is already in use"),
            NetError::BadSocket => write!(f, "bad socket"),
            NetError::InvalidAddress => write!(f, "invalid address"),
            NetError::MalformedPacket => write!(f, "malformed packet"),
            NetError::TransmitFailed => write!(f, "packet transmission failed"),
            NetError::Interrupted => write!(f, "operation interrupted"),
            NetError::NetworkUnreachable => write!(f, "network unreachable"),
            NetError::RouteNotFound => write!(f, "route not found"),
            NetError::RouteExists => write!(f, "route already exists"),
            NetError::PacketTooLarge => write!(f, "packet is too large"),
            NetError::OutOfMemory => write!(f, "out of memory"),
            NetError::InterfaceNotFound => write!(f, "interface not found"),
            NetError::GatewayUnreachable => write!(f, "gateway unreachable"),
            NetError::ChecksumFailed => write!(f, "checksum verification failed"),
            NetError::TimedOut => write!(f, "timed out"),
            NetError::NotPermitted => write!(f, "not permitted"),
            NetError::AddressUnavailable => write!(f, "address unavailable"),
            NetError::InvalidSocketType => write!(f, "invalid socket type"),
        }
    }
}

pub type Result<T> = core::result::Result<T, Traced<NetError>>;

impl Expected for NetError {
    /// Errors caused by what arrives from the network, not by a kernel bug.
    fn is_expected(&self) -> bool {
        matches!(
            self,
            Self::NetworkUnreachable | Self::MalformedPacket | Self::ChecksumFailed
        )
    }
}

/// Trait for integer types that can be converted to/from network byte order (big-endian).
pub trait NetworkInt: Sized + Copy {
    fn to_be(self) -> Self;
    fn into_be(self) -> Self;
}

impl NetworkInt for u16 {
    fn to_be(self) -> Self {
        u16::to_be(self)
    }

    fn into_be(self) -> Self {
        u16::from_be(self)
    }
}

impl NetworkInt for u32 {
    fn to_be(self) -> Self {
        u32::to_be(self)
    }

    fn into_be(self) -> Self {
        u32::from_be(self)
    }
}

impl NetworkInt for u64 {
    fn to_be(self) -> Self {
        u64::to_be(self)
    }

    fn into_be(self) -> Self {
        u64::from_be(self)
    }
}

/// Wrapper type for network byte order (big-endian) integers, providing methods to convert to/from
/// host byte order.
#[derive(Debug, Clone, Copy)]
#[repr(transparent)]
pub struct Be<T: Copy>(T);

impl<T: NetworkInt> Be<T> {
    pub fn new(value: T) -> Self {
        Self(value.to_be())
    }

    pub fn get(self) -> T {
        self.0.into_be()
    }
}

/// MAC Address
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub struct MacAddr(pub [u8; 6]);

impl MacAddr {
    pub const UNSPECIFIED: Self = Self([0x00; 6]);
    pub const BROADCAST: Self = Self([0xff; 6]);

    pub fn is_unspecified(&self) -> bool {
        *self == Self::UNSPECIFIED
    }

    pub fn is_broadcast(&self) -> bool {
        *self == Self::BROADCAST
    }
}

impl core::fmt::Display for MacAddr {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let [a, b, c, d, e, f] = self.0;
        printf::pad_args::<17>(
            formatter,
            format_args!("{a:02x}:{b:02x}:{c:02x}:{d:02x}:{e:02x}:{f:02x}"),
        )
    }
}

/// IPv4 Address
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub struct Ipv4Addr(pub [u8; 4]);

impl Ipv4Addr {
    pub const UNSPECIFIED: Self = Self([0; 4]);
    pub const BROADCAST: Self = Self([255; 4]);
    pub const LOOPBACK: Self = Self([127, 0, 0, 1]);

    /// 0.0.0.0
    pub fn is_unspecified(&self) -> bool {
        *self == Self::UNSPECIFIED
    }

    /// 255.255.255.255
    pub fn is_broadcast(&self) -> bool {
        *self == Self::BROADCAST
    }

    /// 224.0.0.0 to 239.255.255.255 (224/4)
    pub fn is_multicast(&self) -> bool {
        self.0[0] & 0xf0 == 224
    }

    /// 127.0.0.0/8
    pub fn is_loopback(&self) -> bool {
        self.0[0] == 127
    }

    /// Returns the subnet mask corresponding to the given prefix length, or `None` if the prefix
    /// length is greater than 32.
    pub fn prefix_len_to_mask(prefix_len: u8) -> Option<Self> {
        if prefix_len == 0 {
            Some(Self([0; 4]))
        } else if prefix_len <= 32 {
            let mask = u32::MAX << (32 - prefix_len as u32);
            Some(Self(mask.to_be_bytes()))
        } else {
            None
        }
    }

    /// Returns the prefix length corresponding to the given subnet mask, or `None` if the mask is
    /// not a valid subnet mask (i.e. not contiguous 1s followed by 0s).
    pub fn mask_to_prefix_len(mask: Self) -> Option<u8> {
        let mask = u32::from_be_bytes(mask.0);

        // valid mask must be contiguous 1s then 0s.
        let prefix_len = mask.leading_ones() as u8;
        let expected = if prefix_len == 0 {
            0
        } else {
            u32::MAX << (32 - prefix_len as u32)
        };

        (mask == expected).then_some(prefix_len)
    }

    /// Returns the subnet broadcast address for the given `prefix_len`.
    /// e.g. 127.0.0.1/8 -> 127.255.255.255
    ///
    /// Returns `None` for /31 and /32, which have no broadcast address (RFC 3021), and for a
    /// prefix length over 32.
    pub fn subnet_broadcast(&self, prefix_len: u8) -> Option<Self> {
        if prefix_len > 30 {
            return None;
        }

        let mask = Self::prefix_len_to_mask(prefix_len)?;
        Some(*self | !mask)
    }
}

impl core::ops::BitAnd for Ipv4Addr {
    type Output = Self;

    fn bitand(self, rhs: Self) -> Self::Output {
        let a = u32::from_be_bytes(self.0);
        let b = u32::from_be_bytes(rhs.0);
        Self((a & b).to_be_bytes())
    }
}

impl core::ops::BitOr for Ipv4Addr {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        let a = u32::from_be_bytes(self.0);
        let b = u32::from_be_bytes(rhs.0);
        Self((a | b).to_be_bytes())
    }
}

impl core::ops::Not for Ipv4Addr {
    type Output = Self;

    fn not(self) -> Self::Output {
        Self((!u32::from_be_bytes(self.0)).to_be_bytes())
    }
}

impl core::str::FromStr for Ipv4Addr {
    type Err = NetError;

    fn from_str(s: &str) -> core::result::Result<Self, Self::Err> {
        let mut octets = [0u8; 4];
        let mut i = 0;

        for octet in s.split('.') {
            if i >= 4 {
                return Err(NetError::InvalidAddress);
            }

            octets[i] = match octet.parse() {
                Ok(n) => n,
                Err(_) => err!(NetError::InvalidAddress),
            };
            i += 1;
        }

        if i != 4 {
            err!(NetError::InvalidAddress);
        }

        Ok(Ipv4Addr(octets))
    }
}

impl From<[u8; 4]> for Ipv4Addr {
    fn from(octets: [u8; 4]) -> Self {
        Self(octets)
    }
}

impl TryFrom<&[u8]> for Ipv4Addr {
    type Error = NetError;

    fn try_from(value: &[u8]) -> core::result::Result<Self, Self::Error> {
        if value.len() != 4 {
            return Err(NetError::InvalidAddress);
        }

        let mut octets = [0u8; 4];
        octets.copy_from_slice(value);
        Ok(Ipv4Addr(octets))
    }
}

impl core::fmt::Display for Ipv4Addr {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let [a, b, c, d] = self.0;
        printf::pad_args::<15>(f, format_args!("{a}.{b}.{c}.{d}"))
    }
}

/// IPv4 CIDR configuration.
#[derive(Debug, Clone, Copy)]
pub struct Ipv4Cidr {
    /// IPv4 address
    pub addr: Ipv4Addr,
    /// Number of leading bits in the subnet mask.
    pub prefix_len: u8,
}

impl core::str::FromStr for Ipv4Cidr {
    type Err = NetError;

    fn from_str(s: &str) -> core::result::Result<Self, Self::Err> {
        let (addr, prefix_len) = s.split_once('/').unwrap_or((s, "32"));

        let Ok(prefix_len) = prefix_len.parse() else {
            return Err(NetError::InvalidAddress);
        };

        if prefix_len > 32 {
            return Err(NetError::InvalidAddress);
        }

        Ok(Self {
            addr: Ipv4Addr::from_str(addr)?,
            prefix_len,
        })
    }
}

impl core::fmt::Display for Ipv4Cidr {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        printf::pad_args::<18>(f, format_args!("{}/{}", self.addr, self.prefix_len))
    }
}

/// What to do with a packet whose next hop isn't in the ARP cache.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Unresolved {
    /// Queue it until ARP resolves or `ARP_RESOLVE_TIMEOUT` passes. For traffic a process sent.
    Queue,
    /// Drop it, but still send the ARP request. For replies the kernel generates.
    Drop,
}

/// Entry in the outgoing packet queue, containing the destination IP address, the interface to send
/// on, and the packet data.
#[derive(Clone)]
struct OutgoingQueueEntry {
    dest_ip: Ipv4Addr,
    expires_at: usize,
    interface: Arc<dyn NetDevice>,
    packet: Box<[u8]>,
}

/// Queue of outgoing packets that needs ARP resolution before they can be transmitted.
///
/// Destination MAC address is filled in when the ARP reply is received, and then the packet is
/// transmitted.
struct OutgoingQueue {
    slots: [Option<OutgoingQueueEntry>; OUTGOING_QUEUE_SIZE],
}

static OUTGOING_QUEUE: SpinLock<OutgoingQueue> = SpinLock::new(
    OutgoingQueue {
        slots: [const { None }; OUTGOING_QUEUE_SIZE],
    },
    "net_out",
);

impl OutgoingQueue {
    /// Enqueues a packet for the given destination IP address, to be transmitted once the MAC
    /// address is resolved via ARP.
    ///
    /// Returns an error if the queue is full.
    fn enqueue(dest_ip: Ipv4Addr, interface: Arc<dyn NetDevice>, packet: Box<[u8]>) -> Result<()> {
        let now = *TICKS.lock();
        let mut queue = OUTGOING_QUEUE.lock();

        if let Some(slot) = queue
            .slots
            .iter_mut()
            .find(|slot| slot.as_ref().is_none_or(|e| e.expires_at <= now))
        {
            *slot = Some(OutgoingQueueEntry {
                dest_ip,
                expires_at: now + ARP_RESOLVE_TIMEOUT,
                interface,
                packet,
            });
            Ok(())
        } else {
            err!(NetError::QueueFull)
        }
    }

    /// Dispatches any queued packets for the given IP address by filling in the destination MAC
    /// address and transmitting them.
    pub fn dispatch(ip: Ipv4Addr, mac: MacAddr) {
        let mut queue = OUTGOING_QUEUE.lock();

        for slot in queue.slots.iter_mut() {
            if let Some(entry) = slot.as_mut().filter(|s| s.dest_ip == ip) {
                // patch destination mac address
                // always the first 6 bytes of an ethernet frame
                entry.packet[..6].copy_from_slice(&mac.0);
                if let Err(e) = entry.interface.transmit(&entry.packet) {
                    report!(e, "net");
                }

                *slot = None;
            }
        }
    }
}

/// Entry in the incoming packet queue.
#[derive(Debug, Clone)]
struct IncomingPacket {
    interface_id: InterfaceId,
    data: Box<[u8]>,
}

/// Queue of incoming packets that have been received but not yet processed by the network thread.
/// This queue is shared between all network interfaces.
#[derive(Debug, Clone)]
struct IncomingQueue {
    slots: [Option<IncomingPacket>; INCOMING_QUEUE_SIZE],
    /// Index of the oldest packet.
    head: usize,
    /// Number of queue packets.
    len: usize,
}

static INCOMING_QUEUE: SpinLock<IncomingQueue> = SpinLock::new(
    IncomingQueue {
        slots: [const { None }; INCOMING_QUEUE_SIZE],
        head: 0,
        len: 0,
    },
    "net_in",
);

impl IncomingQueue {
    /// Enqueues a received packet to be processed by the network thread.
    /// Errs if queue if full.
    fn enqueue(packet: IncomingPacket) -> Result<()> {
        let mut queue = INCOMING_QUEUE.lock();

        if queue.len == INCOMING_QUEUE_SIZE {
            err!(NetError::QueueFull);
        }

        let index = (queue.head + queue.len) % INCOMING_QUEUE_SIZE;
        queue.slots[index] = Some(packet);
        queue.len += 1;

        Ok(())
    }

    /// Dequeues a packet for processing by the network thread, returning `None` if the queue is
    /// empty.
    ///
    /// Unlike other queue methods, caller holds the lock since it will sleep on the channel with
    /// the lock if the queue is empty.
    fn dequeue(&mut self) -> Option<IncomingPacket> {
        if self.len == 0 {
            return None;
        }

        let packet = self.slots[self.head]
            .take()
            .expect("incoming queue should have a packet");
        self.head = (self.head + 1) % INCOMING_QUEUE_SIZE;
        self.len -= 1;

        Some(packet)
    }
}

/// Enqueues an incoming packet to be processed by the network thread.
/// It wakes up the thread regardless of the enqueue result, since if the queue is full, the thread
/// should be awoken to drain it.
pub fn enqueue_incoming(interface_id: InterfaceId, packet: Box<[u8]>) -> Result<()> {
    let result = IncomingQueue::enqueue(IncomingPacket {
        interface_id,
        data: packet,
    });
    proc::wakeup(Channel::Network);
    result
}

/// Trait for parsing and serializing network headers.
///
/// # Safety
/// Implementors must ensure that the struct is `repr(C, packed)` and contains only plain data
/// fields, so that it can be safely transmuted to/from a byte slice without violating Rust's
/// aliasing or alignment rules.
pub unsafe trait NetworkHeader: Sized {
    /// Any struct implementing this trait must have `repr(packed)` to force alignment to 1.
    /// So that Self can live at any address and still be valid.
    const ALIGNED: () = assert!(
        align_of::<Self>() == 1,
        "network header must be repr(packed)"
    );

    /// Parses a header from the start of the given byte slice, returning `None` if the data is too
    /// short.
    fn from_bytes(data: &[u8]) -> Option<&Self> {
        let () = Self::ALIGNED;

        if data.len() < size_of::<Self>() {
            return None;
        }

        // # Safety: the data is long enough, and the alignment is handled by the invariant of this
        // trait that the struct is `repr(C, packed)` with only plain data fields.
        Some(unsafe { &*(data.as_ptr() as *const Self) })
    }

    /// Parses a header from the start of the given byte slice, returning the header and a slice of
    /// the remaining data after the header, or `None` if the data is too short.
    fn from_bytes_with_rest(data: &[u8]) -> Option<(&Self, &[u8])> {
        let header = Self::from_bytes(data)?;
        let rest = &data[size_of::<Self>()..];
        Some((header, rest))
    }

    /// Returns a byte slice view of this header, for use in checksum calculations and serialization.
    fn as_bytes(&self) -> &[u8] {
        let () = Self::ALIGNED;

        // # Safety: the struct is `repr(C, packed)` with only plain data fields, so it can be
        // safe to view it as a byte slice of the appropriate length.
        unsafe { slice::from_raw_parts(self as *const Self as *const u8, size_of::<Self>()) }
    }

    /// Appends the byte representation of this header to the given buffer at the specified offset,
    /// and advances the offset by the size of this header.
    fn append_to(&self, buf: &mut [u8], offset: &mut usize) {
        let bytes = self.as_bytes();
        let len = bytes.len();

        buf[*offset..*offset + len].copy_from_slice(bytes);

        *offset += len;
    }
}

/// Computes the one's-complement internet checksum (RFC 1071) over multiple segments.
///
/// The algorithm sums all 16-bit big-endian words, folds any carry bits back into the low 16 bits,
/// then returns the one's complement.
///
/// Before calling this, zero out the checksum field in the header so it is not included.
fn internet_checksum(segments: &[&[u8]]) -> u16 {
    // Use a 32-bit accumulator to prevent overflows.
    let mut sum: u32 = 0;
    let mut carry: Option<u8> = None;

    for segment in segments {
        if segment.is_empty() {
            continue;
        }

        // Account for the carry byte from the previous segment if any.
        let data = if let Some(byte) = carry.take() {
            sum += u16::from_be_bytes([byte, segment[0]]) as u32;
            &segment[1..]
        } else {
            segment
        };

        // Sum up 16-bit big-endian words in this segment.
        let (chunks, remainder) = data.as_chunks::<2>();
        for chunk in chunks {
            sum += u16::from_be_bytes([chunk[0], chunk[1]]) as u32;
        }

        // If there is a trailing odd byte, save it for the next segment.
        carry = remainder.first().copied();
    }

    // There was a trailing odd byte after the last segment, pad by 0x00 and add to the sum.
    if let Some(byte) = carry.take() {
        sum += u16::from_be_bytes([byte, 0]) as u32;
    }

    // Fold the 32-bit accumulator into 16 bits.
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }

    // Negate the result.
    !(sum as u16)
}

/// Source address for a packet sent via `route` on `interface`.
pub fn source_addr(route: &RouteEntry, interface: &InterfaceEntry) -> Option<Ipv4Addr> {
    route.pref_src.or(interface.config.ipv4.map(|c| c.addr))
}

/// Returns the Ethernet destination for `dest` if it does not need ARP: broadcast or multicast.
/// `cidr` is the egress interface's address, for its subnet broadcast.
fn link_destination(dest: Ipv4Addr, cidr: Ipv4Cidr) -> Option<MacAddr> {
    if dest.is_broadcast() || Some(dest) == cidr.addr.subnet_broadcast(cidr.prefix_len) {
        return Some(MacAddr::BROADCAST);
    }

    if dest.is_multicast() {
        // 01:00:5e plus the low 23 bits of the address (RFC 1112 §6.4)
        return Some(MacAddr([
            0x01,
            0x00,
            0x5e,
            dest.0[1] & 0x7f,
            dest.0[2],
            dest.0[3],
        ]));
    }

    None
}

/// Transmits a packet after looking up the best route for the destination IP address, and passing
/// it to the corresponding interface.
/// Packets are passed as a list of segments that will be concatenated together.
///
/// Currently only support IPv4 packets.
pub fn transmit(
    dest_ip: Ipv4Addr,
    proto: Ipv4Proto,
    segments: &[&[u8]],
    unresolved: Unresolved,
) -> Result<()> {
    let route = route::best_route_for(dest_ip, None).ok_or(NetError::NetworkUnreachable)?;

    let Some(interface) = interface::find_interface_by_id(route::egress_interface(&route)) else {
        err!(NetError::InterfaceNotFound);
    };

    transmit_with_route(route, interface, dest_ip, proto, segments, unresolved)
}

/// Transmits a packet on the given interface with the specified route.
/// Packets are passed as a list of segments that will be concatenated together.
///
/// Currently only support IPv4 packets.
pub fn transmit_with_route(
    route: RouteEntry,
    interface: InterfaceEntry,
    dest_ip: Ipv4Addr,
    proto: Ipv4Proto,
    segments: &[&[u8]],
    unresolved: Unresolved,
) -> Result<()> {
    let src_mac = interface.config.mac;
    let Some(src_ipv4) = source_addr(&route, &interface) else {
        err!(NetError::NotConfigured);
    };

    let payload_len = segments.iter().fold(0, |acc, &s| acc + s.len());

    let eth = EthernetHeader::new(MacAddr::UNSPECIFIED, src_mac, EtherType::Ipv4);
    let ipv4 = Ipv4Header::new(src_ipv4, dest_ip, proto, payload_len).add_checksum();

    let mut packet = Vec::with_capacity(EthernetHeader::SIZE + ipv4.len() as usize);

    packet.extend_from_slice(eth.as_bytes());
    packet.extend_from_slice(ipv4.as_bytes());

    for segment in segments {
        packet.extend_from_slice(segment);
    }

    let mut packet = packet.into_boxed_slice();

    if !interface.device.needs_arp() {
        // packet does not require address resolution, send it.
        interface.device.transmit(&packet)
    } else {
        if let Some(cidr) = interface.config.ipv4
            && let Some(mac) = link_destination(dest_ip, cidr)
        {
            packet[..6].copy_from_slice(&mac.0);
            let sent = interface.device.transmit(&packet);

            // the NIC does not see its own frames, so deliver local broadcasts ourselves.
            // loopback does not need this since it already loops back.
            if mac.is_broadcast() {
                let _ = enqueue_incoming(interface.id, packet.clone());
            }

            return sent;
        }

        // if gateway is specified, ARP for the gateway IP instead of the destination IP, since
        // that's the next hop we need to send the packet to.
        let arp_target = route.gateway.unwrap_or(dest_ip);

        if let Some(dest_mac) = ArpCache::lookup(arp_target) {
            // packet requires MAC address but we have it cached, fill it and send it.
            packet[..6].copy_from_slice(&dest_mac.0);
            interface.device.transmit(&packet)
        } else {
            // packet requires MAC address and we don't have it:
            // - queue or drop the packet, and send an ARP request.
            // - once the reply is received, the packet will be sent if queued.
            //
            // queue before requesting: the reply may be handled before we enqueue, and the packet
            // would miss the dispatch.
            //
            // if the queue is full, send the arp request anyways before returning the error.
            // the packet will be dropped but the arp request might resolve previously pending or
            // future entries, thus clearing out the queue.
            let queued = match unresolved {
                Unresolved::Queue => OutgoingQueue::enqueue(arp_target, interface.device, packet),
                Unresolved::Drop => Ok(()),
            };
            arp::request(interface.id, arp_target)?;
            queued
        }
    }
}

/// Receives a packet, parses the Ethernet header, and dispatches to the appropriate handler based
/// on the EtherType.
fn receive(id: InterfaceId, frame: Box<[u8]>) -> Result<()> {
    let Some((eth, data)) = EthernetHeader::from_bytes_with_rest(&frame) else {
        err!(NetError::MalformedPacket);
    };

    packet::deliver_all(id, eth, &frame);

    match eth.ether_type() {
        EtherType::Arp => arp::handle_arp(id, eth, data),
        EtherType::Ipv4 => ipv4::handle_ipv4(id, data),
        EtherType::Unknown => Ok(()),
    }
}

/// Kernel thread that continuously receives packets from the incoming queue and processes them by
/// calling `receive()`.
///
/// This thread is woken up whenever a new packet is enqueued to the incoming queue, and it will
/// process all packets in the queue before going back to sleep.
fn net_thread() {
    loop {
        let mut queue = INCOMING_QUEUE.lock();

        if let Some(packet) = queue.dequeue() {
            drop(queue);
            if let Err(e) = receive(packet.interface_id, packet.data) {
                report!(e, "net");
            }
        } else {
            queue = proc::sleep(Channel::Network, queue);
        }
    }
}

/// Initializes the network stack by spawning a kernel thread to handle incoming packets.
pub fn init() {
    loopback::init();
    proc::spawn_kernel_thread(net_thread, "net");

    println!("net  init");
}
