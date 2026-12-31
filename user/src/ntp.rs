//! SNTP client (RFC 5905 section 14).

use core::time::Duration;

use kernel::abi::{Be, NetworkHeader, SockAddr, SocketType, SysError};

use crate::net::Socket;
use crate::random;
use crate::time;

/// NTP Header (RFC 5905 section 7.3)
#[repr(C, packed)]
struct NtpHeader {
    flags: u8, // leap indicator (2b), version (3b), mode (3b)
    stratum: u8,
    poll: u8,
    precision: u8,
    root_delay: Be<u32>,
    root_dispersion: Be<u32>,
    reference_id: Be<u32>,
    reference: Be<u64>,
    origin: Be<u64>,   // our transmit timestamp, echoed
    receive: Be<u64>,  // T2
    transmit: Be<u64>, // T3
}

const _: () = assert!(NtpHeader::SIZE == 48);

unsafe impl NetworkHeader for NtpHeader {}

impl NtpHeader {
    const SIZE: usize = size_of::<Self>();
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NtpError {
    /// The server isn't synchronized, refused the request, or sent times that make no sense.
    Unusable,
    /// Request timed out.
    TimedOut,
    /// System error.
    Sys(SysError),
}

impl core::fmt::Display for NtpError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            NtpError::Unusable => write!(f, "unusable reply"),
            NtpError::TimedOut => write!(f, "request timed out"),
            NtpError::Sys(e) => write!(f, "{e}"),
        }
    }
}

impl From<SysError> for NtpError {
    fn from(value: SysError) -> Self {
        Self::Sys(value)
    }
}

/// Converts an NTP timestamp (32-bit seconds since 1900 and a 32-bit binary fraction) to the
/// duration since 1970 (UTC).
fn to_unix(timestamp: u64) -> Duration {
    // seconds from 1900 to 1970.
    const UNIX_EPOCH: u64 = 2_208_988_800;

    let seconds = timestamp >> 32;

    // if seconds wrapped the 32-bit value, unwrap by adding the 33rd bit.
    // works until 2106 (end of era 1).
    let seconds = if seconds < UNIX_EPOCH {
        seconds + (1 << 32)
    } else {
        seconds
    };

    // move epoch from 1900 to 1970.
    let seconds = seconds - UNIX_EPOCH;

    let fraction = timestamp & 0xFFFF_FFFF;
    // fraction is in 2^-32 seconds
    // multiply first since division first is always 0
    let nanos = (fraction * 1_000_000_000) >> 32;

    Duration::new(seconds, nanos as u32)
}

/// Valid reply from a server.
struct Reply {
    receive: Duration,  // T2
    transmit: Duration, // T3
}

impl Reply {
    fn parse(data: &[u8], nonce: u64) -> Option<Result<Self, NtpError>> {
        let header = NtpHeader::from_bytes(data)?;

        // mode == 4 (server)
        if header.flags & 0x7 != 4 || header.origin.get() != nonce {
            return None;
        }

        // leap != 3 (unknown)
        // stratum in [1, 15] (primary or secondary server)
        if header.flags >> 6 == 3
            || !(1..=15).contains(&header.stratum)
            || header.transmit.get() == 0
        {
            return Some(Err(NtpError::Unusable));
        }

        Some(Ok(Self {
            receive: to_unix(header.receive.get()),
            transmit: to_unix(header.transmit.get()),
        }))
    }
}

/// The time according to a server.
#[derive(Debug, Clone, Copy)]
pub struct Sample {
    /// Wall time when the reply arrived.
    pub time: Duration,
    /// Uptime when the reply arrived.
    pub received_at: Duration,
    /// Time spent on the network.
    /// Error in `time` is at most half of this.
    pub delay: Duration,
}

/// Request `server` for the time once.
pub fn query(server: SockAddr, timeout: Duration) -> Result<Sample, NtpError> {
    let mut nonce = [0u8; 8];
    random::random(&mut nonce)?;
    let nonce = u64::from_le_bytes(nonce);

    let request = NtpHeader {
        flags: 0x23, // leap = 0 (no warning), version = 4, mode = 3 (client)
        stratum: 0,
        poll: 0,
        precision: 0,
        root_delay: Be::new(0),
        root_dispersion: Be::new(0),
        reference_id: Be::new(0),
        reference: Be::new(0),
        origin: Be::new(0),
        receive: Be::new(0),
        transmit: Be::new(nonce),
    };

    let socket = Socket::new(SocketType::Udp, SockAddr::any_inet())?;
    let sent_at = time::uptime();
    socket.send(request.as_bytes(), server)?;

    let mut buf = [0u8; NtpHeader::SIZE];
    let deadline = sent_at + timeout;

    loop {
        let remaining = deadline.saturating_sub(time::uptime());
        if remaining.is_zero() {
            return Err(NtpError::TimedOut);
        }

        socket.set_recv_timeout(Some(remaining))?;

        let received = match socket.receive(&mut buf) {
            Ok(r) => r,
            Err(SysError::TimedOut) => return Err(NtpError::TimedOut),
            Err(e) => return Err(e.into()),
        };

        let received_at = time::uptime();

        if received.src != server {
            continue;
        }

        let reply = match Reply::parse(received.data, nonce) {
            Some(Ok(r)) => r,
            Some(Err(e)) => return Err(e),
            None => continue,
        };

        let processing = reply
            .transmit
            .checked_sub(reply.receive)
            .ok_or(NtpError::Unusable)?;
        let delay = (received_at - sent_at).saturating_sub(processing);
        let time = reply.transmit + delay / 2;

        return Ok(Sample {
            time,
            received_at,
            delay,
        });
    }
}
