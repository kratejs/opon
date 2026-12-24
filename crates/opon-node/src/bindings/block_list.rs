//! `block_list`: `net.SocketAddress` and `net.BlockList`.

use super::messaging::Part;
use crate::sockaddr;
use crate::support::{
    Binding, class, int_arg, new_target_prototype, set, set_number, string_arg, throw_code,
};
use opon_vm::cell::Kind;
use opon_vm::error::ErrorKind;
use opon_vm::heap::Marker;
use opon_vm::object::NativeData;
use opon_vm::{Args, Object, Result, Runtime, Value};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, PoisonError, RwLock};

pub static BINDING: Binding = Binding {
    name: "block_list",
    init,
};

/// Immutable, so clones share nothing.
struct Address(SocketAddr);
impl NativeData for Address {
    const KIND: Kind = Kind::Native;
    fn trace(&self, _: &mut Marker) {}
}

#[derive(Clone, Copy, PartialEq)]
enum Rule {
    Address(IpAddr),
    Range(IpAddr, IpAddr),
    Subnet(IpAddr, u8),
}

/// Rules, the latest first. Clones, in other threads too, share the list.
#[derive(Clone, Default)]
pub struct List(Arc<RwLock<Vec<Rule>>>);
impl NativeData for List {
    const KIND: Kind = Kind::Native;
    fn trace(&self, _: &mut Marker) {}
}

struct Classes {
    address: Object,
    list: Object,
}
impl NativeData for Classes {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.values(&[self.address.into(), self.list.into()]);
    }
}

fn init(rt: &mut Runtime, target: Object) -> Result<()> {
    let (address, list) = classes(rt);
    set(rt, target, "SocketAddress", address.into());
    set(rt, target, "BlockList", list.into());
    set_number(rt, target, "AF_INET", libc::AF_INET as f64);
    set_number(rt, target, "AF_INET6", libc::AF_INET6 as f64);
    Ok(())
}

fn classes(rt: &mut Runtime) -> (Object, Object) {
    if let Some(classes) = rt.extension::<Classes>() {
        return (classes.address, classes.list);
    }
    let address = class(
        rt,
        "SocketAddress",
        None,
        new_address,
        &[
            ("detail", |rt, args| {
                let address = address_of(rt, args.this)?;
                let out = crate::support::object_arg(rt, args, 0)?;
                crate::support::set_string(rt, out, "address", &sockaddr::ip_text(&address));
                set_number(rt, out, "port", address.port() as f64);
                let family = if address.is_ipv4() {
                    libc::AF_INET
                } else {
                    libc::AF_INET6
                };
                set_number(rt, out, "family", family as f64);
                set_number(rt, out, "flowlabel", flow_label(&address) as f64);
                Ok(out.into())
            }),
            ("legacyDetail", |rt, args| {
                let address = address_of(rt, args.this)?;
                let out = rt.new_object();
                sockaddr::fill(rt, out, &address);
                Ok(out.into())
            }),
            ("flowlabel", |rt, args| {
                Ok(Value::number(flow_label(&address_of(rt, args.this)?) as f64))
            }),
        ],
    );
    let list = class(
        rt,
        "BlockList",
        None,
        new_list,
        &[
            ("addAddress", |rt, args| {
                let ip = address_of(rt, args.get(0))?.ip();
                add(rt, args, Rule::Address(ip))
            }),
            ("addAddresses", |rt, args| {
                let addresses = rt.list_from_array_like(args.get(0))?;
                for &address in addresses.iter() {
                    let ip = address_of(rt, address)?.ip();
                    add(rt, args, Rule::Address(ip))?;
                }
                Ok(Value::UNDEFINED)
            }),
            ("addRange", |rt, args| {
                let (start, end) = (
                    address_of(rt, args.get(0))?.ip(),
                    address_of(rt, args.get(1))?.ip(),
                );
                // Of different families, or the wrong way round.
                if !matches!(
                    compare(start, end),
                    Some(std::cmp::Ordering::Less | std::cmp::Ordering::Equal)
                ) {
                    return Ok(false.into());
                }
                add(rt, args, Rule::Range(start, end))?;
                Ok(Value::UNDEFINED)
            }),
            ("addSubnet", |rt, args| {
                let rule = subnet(rt, args)?;
                add(rt, args, rule)
            }),
            ("removeAddress", |rt, args| {
                let ip = address_of(rt, args.get(0))?.ip();
                remove(rt, args, Rule::Address(ip))
            }),
            ("removeRange", |rt, args| {
                let rule = Rule::Range(
                    address_of(rt, args.get(0))?.ip(),
                    address_of(rt, args.get(1))?.ip(),
                );
                remove(rt, args, rule)
            }),
            ("removeSubnet", |rt, args| {
                let rule = subnet(rt, args)?;
                remove(rt, args, rule)
            }),
            ("check", |rt, args| {
                let ip = address_of(rt, args.get(0))?.ip();
                Ok(list_of(rt, args.this)?.blocks(ip).into())
            }),
            ("checkString", |rt, args| {
                let list = list_of(rt, args.this)?;
                let text = string_arg(rt, args, 0)?;
                let address = sockaddr::parse(&text, 0, int_arg(args, 1) == libc::AF_INET6);
                Ok(address
                    .is_ok_and(|address| list.blocks(address.ip()))
                    .into())
            }),
            ("getRules", |rt, args| {
                let list = list_of(rt, args.this)?;
                let rules: Vec<String> =
                    list.read(|rules| rules.iter().rev().map(describe).collect());
                let array = rt.new_array_from(&[]);
                for rule in rules {
                    let rule = rt.string_value(&rule);
                    crate::support::push(rt, array, rule);
                }
                Ok(array.into())
            }),
            ("getSize", |rt, args| {
                let list = list_of(rt, args.this)?;
                Ok(list.read(|rules| rules.len()).into())
            }),
            ("clear", |rt, args| {
                list_of(rt, args.this)?.write(|rules| rules.clear());
                Ok(Value::UNDEFINED)
            }),
        ],
    );
    rt.set_extension(Classes { address, list });
    (address, list)
}

/// (address, port, family, flow label)
fn new_address(rt: &mut Runtime, args: &Args) -> Result {
    let text = string_arg(rt, args, 0)?;
    let is_v6 = int_arg(args, 2) == libc::AF_INET6;
    match sockaddr::parse(&text, int_arg(args, 1) as u16, is_v6) {
        Ok(mut address) => {
            if let SocketAddr::V6(v6) = &mut address {
                v6.set_flowinfo(int_arg(args, 3) as u32);
            }
            let proto = new_target_prototype(rt, args)?;
            Ok(rt.new_native(Some(proto), Address(address)).into())
        }
        Err(_) => throw_code(
            rt,
            ErrorKind::Error,
            "ERR_INVALID_ADDRESS",
            "Invalid address",
        ),
    }
}
fn new_list(rt: &mut Runtime, args: &Args) -> Result {
    let proto = new_target_prototype(rt, args)?;
    Ok(rt.new_native(Some(proto), List::default()).into())
}

fn address_of(rt: &mut Runtime, value: Value) -> Result<SocketAddr> {
    match value.as_object().and_then(|o| o.data::<Address>()) {
        Some(address) => Ok(address.0),
        None => rt.throw_type("Illegal invocation"),
    }
}
fn list_of(rt: &mut Runtime, value: Value) -> Result<List> {
    match value.as_object().and_then(|o| o.data::<List>()) {
        Some(list) => Ok((*list).clone()),
        None => rt.throw_type("Illegal invocation"),
    }
}
fn flow_label(address: &SocketAddr) -> u32 {
    match address {
        SocketAddr::V4(_) => 0,
        SocketAddr::V6(v6) => v6.flowinfo(),
    }
}

fn subnet(rt: &mut Runtime, args: &Args) -> Result<Rule> {
    let network = address_of(rt, args.get(0))?.ip();
    let longest = if network.is_ipv4() { 32 } else { 128 };
    Ok(Rule::Subnet(
        network,
        int_arg(args, 1).clamp(0, longest) as u8,
    ))
}
fn add(rt: &mut Runtime, args: &Args, rule: Rule) -> Result {
    list_of(rt, args.this)?.write(|rules| {
        // An address is there once; other rules may be there again.
        if !matches!(rule, Rule::Address(_)) || !rules.contains(&rule) {
            rules.push(rule);
        }
    });
    Ok(Value::UNDEFINED)
}
fn remove(rt: &mut Runtime, args: &Args, rule: Rule) -> Result {
    list_of(rt, args.this)?.write(|rules| {
        if let Some(i) = rules.iter().rposition(|r| *r == rule) {
            rules.remove(i);
        }
    });
    Ok(Value::UNDEFINED)
}

impl List {
    fn read<T>(&self, f: impl FnOnce(&Vec<Rule>) -> T) -> T {
        f(&self.0.read().unwrap_or_else(PoisonError::into_inner))
    }
    fn write<T>(&self, f: impl FnOnce(&mut Vec<Rule>) -> T) -> T {
        f(&mut self.0.write().unwrap_or_else(PoisonError::into_inner))
    }
    pub fn blocks(&self, ip: IpAddr) -> bool {
        self.read(|rules| rules.iter().any(|rule| applies(rule, ip)))
    }
}

/// An IPv4 address, also in the form of an IPv6 one. A rule for one form
/// applies to the other, or it would be easy to get around.
fn as_v4(ip: IpAddr) -> Option<u32> {
    match ip {
        IpAddr::V4(v4) => Some(v4.into()),
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(Into::into),
    }
}
fn compare(a: IpAddr, b: IpAddr) -> Option<std::cmp::Ordering> {
    if let (Some(a), Some(b)) = (as_v4(a), as_v4(b)) {
        return Some(a.cmp(&b));
    }
    match (a, b) {
        (IpAddr::V6(a), IpAddr::V6(b)) => Some(a.cmp(&b)),
        _ => None,
    }
}
fn applies(rule: &Rule, ip: IpAddr) -> bool {
    match *rule {
        Rule::Address(address) => compare(address, ip).is_some_and(|o| o.is_eq()),
        Rule::Range(start, end) => {
            compare(start, ip).is_some_and(|o| o.is_le())
                && compare(ip, end).is_some_and(|o| o.is_le())
        }
        Rule::Subnet(network, prefix) => {
            let is_same = |a: u128, b: u128, bits: u32| {
                let ignored = bits.saturating_sub(prefix as u32);
                // Shifting by all the bits there are is not defined.
                ignored >= 128 || (a >> ignored) == (b >> ignored)
            };
            match (network, ip) {
                (IpAddr::V6(network), IpAddr::V6(ip)) => is_same(network.into(), ip.into(), 128),
                (IpAddr::V4(network), ip) => {
                    as_v4(ip).is_some_and(|ip| is_same(u32::from(network) as u128, ip as u128, 32))
                }
                (IpAddr::V6(network), IpAddr::V4(ip)) => {
                    is_same(network.into(), ip.to_ipv6_mapped().into(), 128)
                }
            }
        }
    }
}

fn describe(rule: &Rule) -> String {
    let family = |ip: &IpAddr| if ip.is_ipv4() { "IPv4" } else { "IPv6" };
    match rule {
        Rule::Address(ip) => format!("Address: {} {ip}", family(ip)),
        Rule::Range(start, end) => format!("Range: {} {start}-{end}", family(start)),
        Rule::Subnet(network, prefix) => format!("Subnet: {} {network}/{prefix}", family(network)),
    }
}

// ---------------------------------------------------------------------------
// Cloning

impl Part for Address {
    fn receive(self: Box<Self>, rt: &mut Runtime) -> Result<Object> {
        let class = classes(rt).0;
        let proto = crate::support::prototype_of(rt, class);
        Ok(rt.new_native(Some(proto), *self))
    }
    fn copy(&self) -> Option<Box<dyn Part>> {
        Some(Box::new(Address(self.0)))
    }
}
impl Part for List {
    fn receive(self: Box<Self>, rt: &mut Runtime) -> Result<Object> {
        let class = classes(rt).1;
        let proto = crate::support::prototype_of(rt, class);
        Ok(rt.new_native(Some(proto), *self))
    }
    fn copy(&self) -> Option<Box<dyn Part>> {
        Some(Box::new(self.clone()))
    }
}
pub fn to_part(o: Object) -> Option<Box<dyn Part>> {
    if let Some(address) = o.data::<Address>() {
        return Some(Box::new(Address(address.0)));
    }
    Some(Box::new((*o.data::<List>()?).clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    #[test]
    fn rules_apply_to_mapped_addresses() {
        let range = Rule::Range(ip("10.0.0.1"), ip("10.0.0.10"));
        assert!(applies(&range, ip("10.0.0.5")));
        assert!(applies(&range, ip("::ffff:10.0.0.5")));
        assert!(!applies(&range, ip("10.0.0.11")));
        assert!(!applies(&range, ip("::1")));
        assert!(applies(&Rule::Address(ip("::ffff:1.1.1.1")), ip("1.1.1.1")));
    }

    #[test]
    fn subnets_need_not_end_at_a_byte() {
        let rule = Rule::Subnet(ip("10.0.0.0"), 27);
        assert!(applies(&rule, ip("10.0.0.31")));
        assert!(!applies(&rule, ip("10.0.0.32")));
        let rule = Rule::Subnet(ip("8592:757c:efaf::"), 51);
        assert!(applies(
            &rule,
            ip("8592:757c:efaf:1fff:ffff:ffff:ffff:ffff")
        ));
        assert!(!applies(&rule, ip("8592:757c:efaf:2000::")));
        assert!(applies(
            &Rule::Subnet(ip("0.0.0.0"), 0),
            ip("255.255.255.255")
        ));
        assert!(applies(&Rule::Subnet(ip("::"), 0), ip("ffff::")));
    }
}
