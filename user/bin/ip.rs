#![no_std]
#![no_main]
#![feature(anonymous_lifetime_in_impl_trait)]

use user::prelude::*;

use user::net::{
    Interface, Ipv4Cidr, RouteEntry, RouteFlag, RouteKind, RouteOwner, interface_iter,
    interface_set_ipv4, resolve_interface, route_add, route_iter, route_remove,
};

const USAGE: &str = "usage: ip addr
       ip addr set <dev> <addr>/<prefix>
       ip addr clear <dev>
       ip route
       ip route add <dest>/<prefix> [via <gateway>] dev <dev> [metric <n>] [src <addr>] [replace]
       ip route remove <dest>/<prefix> [via <gateway>] dev <dev>";

const DEFAULT_METRIC: u32 = 100;

fn main(args: Args) {
    let mut rest = args.iter().skip(2);

    match (args.get(0), args.get(1)) {
        (Some("addr"), None) => addr_list_cmd(),
        (Some("addr"), Some("set")) => addr_set_cmd(&mut rest),
        (Some("addr"), Some("clear")) => addr_clear_cmd(&mut rest),
        (Some("route"), None) => route_list_cmd(),
        (Some("route"), Some("add")) => route_add_cmd(&mut rest),
        (Some("route"), Some("remove")) => route_remove_cmd(&mut rest),
        _ => exit_with_msg(USAGE),
    }
}

user::entry!(main);

fn resolve_dev(dev: &str) -> Interface {
    resolve_interface(dev)
        .or_exit("cannot resolve interface")
        .or_exit(format_args!("unknown device ({dev})"))
}

fn next_arg<'a>(rest: &mut impl Iterator<Item = &'a str>) -> &'a str {
    rest.next().or_exit(USAGE)
}

fn print_table<const N: usize>(header: [&str; N], rows: &[[String; N]]) {
    let mut widths = header.map(str::len);
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.len());
        }
    }

    print_row(header, &widths);
    for row in rows {
        print_row(row.each_ref().map(String::as_str), &widths);
    }
}

const COLUMN_GAP: usize = 2;

fn print_row<const N: usize>(cells: [&str; N], widths: &[usize; N]) {
    let Some((last, rest)) = cells.split_last() else {
        return;
    };

    for (cell, width) in rest.iter().zip(widths) {
        print!("{:<w$}", cell, w = width + COLUMN_GAP);
    }
    println!("{last}");
}

fn addr_list_cmd() {
    let rows: Vec<_> = interface_iter()
        .map(|i| {
            let i = i.or_exit("cannot list interfaces");
            let addr = i
                .ipv4
                .map_or_else(|| "unconfigured".to_string(), |c| c.to_string());

            let up = if i.is_up() { "up" } else { "down" };

            let state = if i.is_loopback() {
                format!("{up} loopback")
            } else {
                up.into()
            };

            [
                i.id.to_string(),
                i.name().to_string(),
                i.mac.to_string(),
                addr,
                state,
            ]
        })
        .collect();

    print_table(["ID", "DEVICE", "MAC", "ADDRESS", "STATE"], &rows);
}

fn addr_set_cmd(rest: &mut impl Iterator<Item = &str>) {
    let interface = resolve_dev(next_arg(rest));

    let text = next_arg(rest);
    let Ipv4Cidr { addr, prefix_len } = text
        .parse()
        .ok()
        .or_exit(format_args!("invalid address {text}"));

    if addr == Ipv4Addr::UNSPECIFIED {
        exit_with_msg("use `ip addr clear` to remove an address");
    }

    interface_set_ipv4(interface.id, addr, prefix_len).or_exit("cannot set address")
}

fn addr_clear_cmd(rest: &mut impl Iterator<Item = &str>) {
    let interface = resolve_dev(next_arg(rest));
    interface_set_ipv4(interface.id, Ipv4Addr::UNSPECIFIED, 0).or_exit("cannot clear address")
}

fn route_list_cmd() {
    // collect interfaces once and search over it
    let interfaces: Vec<_> = interface_iter()
        .collect::<Result<_, _>>()
        .or_exit("cannot list interfaces");

    let rows: Vec<_> = route_iter()
        .map(|route| {
            let route = route.or_exit("cannot list routes");

            let addr = Ipv4Cidr {
                addr: route.dest_ip,
                prefix_len: route.prefix_len,
            };

            let gateway = route
                .gateway
                .map_or_else(|| "direct".into(), |g| g.to_string());

            let interface = interfaces.iter().find(|&i| i.id == route.interface_id);

            // interface might not exist
            // it might change from when we called interface_iter() to route_iter().next()
            let device =
                interface.map_or_else(|| route.interface_id.to_string(), |i| i.name().to_string());

            let scope = if route.kind == RouteKind::Local {
                "host"
            } else if route.gateway.is_some() {
                "global"
            } else {
                "link"
            };

            let src = route
                .pref_src
                .or_else(|| interface.and_then(|i| i.ipv4.map(|c| c.addr)))
                .map_or_else(|| "-".into(), |s| s.to_string());

            [
                addr.to_string(),
                gateway,
                device,
                route.metric.to_string(),
                route.owner.to_string(),
                scope.into(),
                src,
            ]
        })
        .collect();

    print_table(
        [
            "DESTINATION",
            "GATEWAY",
            "DEVICE",
            "METRIC",
            "OWNER",
            "SCOPE",
            "SOURCE",
        ],
        &rows,
    );
}

/// Parses `<dest>/<prefix> [via <gateway>] dev <dev> [metric <n>] [src <addr>] [replace]`.
/// `metric`, `src` and `replace` are only accepted when `minimum` is unset (for `add`).
fn parse_route(rest: &mut impl Iterator<Item = &str>, minimum: bool) -> (RouteEntry, bool) {
    let text = next_arg(rest);
    let Ipv4Cidr { addr, prefix_len } = text
        .parse()
        .ok()
        .or_exit(format_args!("invalid destination address {text}"));

    let mut gateway = None;
    let mut interface = None;
    let mut metric = DEFAULT_METRIC;
    let mut pref_src = None;
    let mut replace = false;

    while let Some(keyword) = rest.next() {
        match keyword {
            "via" => {
                let text = next_arg(rest);
                gateway = Some(
                    text.parse()
                        .ok()
                        .or_exit(format_args!("invalid gateway address {text}")),
                )
            }
            "dev" => interface = Some(resolve_dev(next_arg(rest))),
            "metric" if !minimum => {
                let text = next_arg(rest);
                metric = text
                    .parse()
                    .ok()
                    .or_exit(format_args!("invalid metric {text}"))
            }
            "src" if !minimum => {
                let text = next_arg(rest);
                pref_src = Some(
                    text.parse()
                        .ok()
                        .or_exit(format_args!("invalid src address {text}")),
                );
            }
            "replace" if !minimum => replace = true,
            _ => exit_with_msg(USAGE),
        }
    }

    let interface = interface.or_exit("dev is required");

    let route = RouteEntry {
        dest_ip: addr,
        prefix_len,
        gateway,
        interface_id: interface.id,
        metric,
        owner: RouteOwner::Static,
        kind: RouteKind::Unicast,
        pref_src,
    };

    (route, replace)
}

fn route_error(e: SysError) -> ! {
    match e {
        SysError::AlreadyExists => exit_with_msg("route exists (use replace)"),
        SysError::NotPermitted => exit_with_msg("kernel routes cannot be changed"),
        SysError::NoEntry => exit_with_msg("no such route or device"),
        SysError::InvalidArgument => exit_with_msg(
            "invalid route (host bits set in destination, or gateway not reachable on dev)",
        ),
        e => exit_with_msg(format_args!("cannot change route ({e})")),
    }
}

fn route_add_cmd(rest: &mut impl Iterator<Item = &str>) {
    let (route, replace) = parse_route(rest, false);

    let mut flags = 0;
    if replace {
        flags |= RouteFlag::ROUTE_REPLACE;
    }

    route_add(&route, flags).unwrap_or_else(|e| route_error(e));
}

fn route_remove_cmd(rest: &mut impl Iterator<Item = &str>) {
    let (route, _) = parse_route(rest, true);

    route_remove(&route).unwrap_or_else(|e| route_error(e));
}
