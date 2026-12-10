//! VISA resource string parser.
//!
//! A resource string is a sequence of components separated by `::`. The first
//! component names the interface type and board (`USB0`, `TCPIP`, `GPIB1`, ...);
//! the rest depend on the interface type. Parsing is strict: every component
//! must be valid and the whole string must be consumed, so a typo is reported
//! rather than silently ignored.

use std::net::Ipv6Addr;

use super::types::*;
use crate::error::{Error, Result};
use crate::types::StatusCode;

/// Parse a VISA resource string.
///
/// Interface prefixes and resource classes are case-insensitive. Leading and
/// trailing whitespace is ignored.
///
/// Supported forms:
///
/// - `USB[board]::manufacturer_id::model_code::serial_number[::interface_number][::INSTR|RAW]`
/// - `TCPIP[board]::host[::lan_device_name][::INSTR]`
/// - `TCPIP[board]::host::port::SOCKET`
/// - `GPIB[board]::primary_address[::secondary_address][::INSTR]`
/// - `ASRL[board][::INSTR]`
///
/// IPv6 hosts are written in brackets, e.g. `TCPIP0::[fe80::1]::INSTR`.
///
/// # Examples
///
/// ```
/// use rvisa::resource::parse_resource_string;
///
/// let addr = parse_resource_string("USB0::0x1234::0x5678::SERIAL::INSTR").unwrap();
/// assert_eq!(addr.interface_type(), rvisa::InterfaceType::Usb);
///
/// // Trailing input is an error rather than being ignored.
/// assert!(parse_resource_string("GPIB0::22::INSTR garbage").is_err());
/// ```
pub fn parse_resource_string(input: &str) -> Result<ResourceAddress> {
    let input = input.trim();
    if input.is_empty() {
        return Err(
            Error::new(StatusCode::ERROR_INV_RSRC_NAME).with_context("empty resource string")
        );
    }

    let p = Parser { input };
    let components = p.split_components()?;
    let rest = &components[1..];
    if let Some(name) = serial_port_name(components[0]) {
        return p.parse_serial(0, Some(name), rest);
    }
    let (prefix, board) = p.parse_interface(components[0])?;

    match prefix.to_ascii_uppercase().as_str() {
        "USB" => p.parse_usb(board, rest),
        "TCPIP" => p.parse_tcpip(board, rest),
        "GPIB" => p.parse_gpib(board, rest),
        "ASRL" => p.parse_serial(board, None, rest),
        _ => Err(p.invalid(format!("unknown interface type '{prefix}'"))),
    }
}

impl std::str::FromStr for ResourceAddress {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        parse_resource_string(s)
    }
}

/// Holds the input so that every error can quote it.
struct Parser<'a> {
    input: &'a str,
}

impl<'a> Parser<'a> {
    fn invalid(&self, msg: impl std::fmt::Display) -> Error {
        Error::new(StatusCode::ERROR_INV_RSRC_NAME)
            .with_context(format!("invalid resource string '{}': {}", self.input, msg))
    }

    /// Split the input on `::`.
    ///
    /// A component that starts with `[` runs to the matching `]`, so that a
    /// bracketed IPv6 address such as `[fe80::1]` stays in one piece. Empty
    /// components are rejected.
    fn split_components(&self) -> Result<Vec<&'a str>> {
        let s = self.input;
        let mut components = Vec::new();
        let mut start = 0;

        loop {
            let end = if s[start..].starts_with('[') {
                let close = s[start..]
                    .find(']')
                    .ok_or_else(|| self.invalid("unclosed '[' in component"))?;
                let end = start + close + 1;
                if end != s.len() && !s[end..].starts_with("::") {
                    return Err(self.invalid("unexpected characters after ']'"));
                }
                end
            } else {
                s[start..].find("::").map_or(s.len(), |i| start + i)
            };

            let component = &s[start..end];
            if component.is_empty() {
                return Err(self.invalid("empty component"));
            }
            if component.chars().any(char::is_control) {
                return Err(self.invalid("control character in component"));
            }
            components.push(component);

            if end == s.len() {
                return Ok(components);
            }
            start = end + 2;
            if start == s.len() {
                return Err(self.invalid("trailing '::'"));
            }
        }
    }

    /// Split the first component into its interface prefix and board number.
    fn parse_interface(&self, component: &'a str) -> Result<(&'a str, u16)> {
        let split = component
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(component.len());
        let (prefix, board) = component.split_at(split);
        if prefix.is_empty() {
            return Err(self.invalid("missing interface type"));
        }
        let board = if board.is_empty() {
            0
        } else {
            self.parse_decimal::<u16>(board, "board number")?
        };
        Ok((prefix, board))
    }

    fn parse_decimal<T: std::str::FromStr>(&self, s: &str, what: &str) -> Result<T> {
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
            return Err(self.invalid(format!("{what} '{s}' is not a decimal number")));
        }
        s.parse()
            .map_err(|_| self.invalid(format!("{what} '{s}' is out of range")))
    }

    /// Parse a `0x`-prefixed hexadecimal or a plain decimal `u16`.
    fn parse_id(&self, s: &str, what: &str) -> Result<u16> {
        match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
            Some(hex) => {
                if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(self.invalid(format!("{what} '{s}' is not a hex number")));
                }
                u16::from_str_radix(hex, 16)
                    .map_err(|_| self.invalid(format!("{what} '{s}' is out of range")))
            }
            None => self.parse_decimal(s, what),
        }
    }

    fn parse_class(&self, s: &str) -> Result<ResourceClass> {
        resource_class(s).ok_or_else(|| self.invalid(format!("unknown resource class '{s}'")))
    }

    fn expect_class(
        &self,
        s: &str,
        interface: InterfaceType,
        allowed: &[ResourceClass],
    ) -> Result<ResourceClass> {
        let class = self.parse_class(s)?;
        if allowed.contains(&class) {
            Ok(class)
        } else {
            Err(self.invalid(format!(
                "resource class {class} is not valid for {interface} resources"
            )))
        }
    }

    fn parse_usb(&self, board: u16, rest: &[&str]) -> Result<ResourceAddress> {
        const CLASSES: &[ResourceClass] = &[ResourceClass::Instr, ResourceClass::Raw];

        let [manufacturer, model, serial, tail @ ..] = rest else {
            return Err(
                self.invalid("USB resources need a manufacturer ID, model code and serial number")
            );
        };
        let manufacturer_id = self.parse_id(manufacturer, "manufacturer ID")?;
        let model_code = self.parse_id(model, "model code")?;

        let (interface_number, resource_class) = match tail {
            [] => (None, ResourceClass::Instr),
            [x] if x.bytes().all(|b| b.is_ascii_digit()) => (
                Some(self.parse_decimal(x, "USB interface number")?),
                ResourceClass::Instr,
            ),
            [class] => (None, self.expect_class(class, InterfaceType::Usb, CLASSES)?),
            [iface, class] => (
                Some(self.parse_decimal(iface, "USB interface number")?),
                self.expect_class(class, InterfaceType::Usb, CLASSES)?,
            ),
            _ => return Err(self.invalid("too many components for a USB resource")),
        };

        Ok(ResourceAddress::Usb(UsbAddress {
            board,
            manufacturer_id,
            model_code,
            serial_number: (*serial).to_string(),
            interface_number,
            resource_class,
        }))
    }

    fn parse_tcpip(&self, board: u16, rest: &[&str]) -> Result<ResourceAddress> {
        let [host, tail @ ..] = rest else {
            return Err(self.invalid("TCPIP resources need a host address"));
        };
        let host = self.parse_host(host)?;

        let (lan_device_name, port, resource_class) = match tail {
            [] => (None, None, ResourceClass::Instr),
            [x] => match resource_class(x) {
                Some(ResourceClass::Instr) => (None, None, ResourceClass::Instr),
                Some(ResourceClass::Socket) => {
                    return Err(self.invalid("SOCKET resources need a port number"));
                }
                Some(class) => {
                    return Err(self.invalid(format!(
                        "resource class {class} is not valid for TCPIP resources"
                    )));
                }
                None => (
                    Some(self.parse_lan_device_name(x)?),
                    None,
                    ResourceClass::Instr,
                ),
            },
            [x, class] => match self.expect_class(
                class,
                InterfaceType::TcpIp,
                &[ResourceClass::Instr, ResourceClass::Socket],
            )? {
                ResourceClass::Socket => (
                    None,
                    Some(self.parse_decimal::<u16>(x, "port")?),
                    ResourceClass::Socket,
                ),
                _ => (
                    Some(self.parse_lan_device_name(x)?),
                    None,
                    ResourceClass::Instr,
                ),
            },
            _ => return Err(self.invalid("too many components for a TCPIP resource")),
        };

        Ok(ResourceAddress::TcpIp(TcpIpAddress {
            board,
            host,
            lan_device_name,
            port,
            resource_class,
        }))
    }

    /// Parse a host name, IPv4 address or bracketed IPv6 address.
    ///
    /// IPv6 addresses are returned without their brackets.
    fn parse_host(&self, s: &str) -> Result<String> {
        if let Some(inner) = s.strip_prefix('[') {
            let inner = inner
                .strip_suffix(']')
                .ok_or_else(|| self.invalid("unclosed '[' in host"))?;
            let (addr, zone) = match inner.split_once('%') {
                Some((addr, zone)) => (addr, Some(zone)),
                None => (inner, None),
            };
            if addr.parse::<Ipv6Addr>().is_err() {
                return Err(self.invalid(format!("'{inner}' is not a valid IPv6 address")));
            }
            if let Some(zone) = zone
                && (zone.is_empty()
                    || !zone
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')))
            {
                return Err(self.invalid(format!("invalid IPv6 zone '{zone}'")));
            }
            return Ok(inner.to_string());
        }

        if s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        {
            Ok(s.to_string())
        } else {
            Err(self.invalid(format!(
                "invalid host '{s}' (IPv6 addresses must be written in brackets)"
            )))
        }
    }

    /// Parse a LAN device name such as `inst0`, `gpib0,2` or `hislip0`.
    fn parse_lan_device_name(&self, s: &str) -> Result<String> {
        if s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ',' | '-' | '_' | '.'))
        {
            Ok(s.to_string())
        } else {
            Err(self.invalid(format!("invalid LAN device name '{s}'")))
        }
    }

    fn parse_gpib(&self, board: u16, rest: &[&str]) -> Result<ResourceAddress> {
        const CLASSES: &[ResourceClass] = &[ResourceClass::Instr];

        let [primary, tail @ ..] = rest else {
            return Err(self.invalid("GPIB resources need a primary address"));
        };
        let primary_address = self.parse_gpib_address(primary, "primary address")?;

        let (secondary_address, resource_class) = match tail {
            [] => (None, ResourceClass::Instr),
            [x] if x.bytes().all(|b| b.is_ascii_digit()) => (
                Some(self.parse_gpib_address(x, "secondary address")?),
                ResourceClass::Instr,
            ),
            [class] => (
                None,
                self.expect_class(class, InterfaceType::Gpib, CLASSES)?,
            ),
            [secondary, class] => (
                Some(self.parse_gpib_address(secondary, "secondary address")?),
                self.expect_class(class, InterfaceType::Gpib, CLASSES)?,
            ),
            _ => return Err(self.invalid("too many components for a GPIB resource")),
        };

        Ok(ResourceAddress::Gpib(GpibAddress {
            board,
            primary_address,
            secondary_address,
            resource_class,
        }))
    }

    /// GPIB primary and secondary addresses are 0-30.
    fn parse_gpib_address(&self, s: &str, what: &str) -> Result<u8> {
        let value = self.parse_decimal::<u8>(s, what)?;
        if value > 30 {
            return Err(self.invalid(format!("GPIB {what} {value} is out of range 0-30")));
        }
        Ok(value)
    }

    fn parse_serial(
        &self,
        board: u16,
        port_name: Option<&str>,
        rest: &[&str],
    ) -> Result<ResourceAddress> {
        let resource_class = match rest {
            [] => ResourceClass::Instr,
            [class] => self.expect_class(class, InterfaceType::Serial, &[ResourceClass::Instr])?,
            _ => return Err(self.invalid("too many components for an ASRL resource")),
        };
        Ok(ResourceAddress::Serial(SerialAddress {
            board,
            port_name: port_name.map(str::to_string),
            resource_class,
        }))
    }
}

/// The port name in `ASRL/dev/ttyUSB0` or `ASRLCOM3`, if `component` is a
/// serial interface given by name rather than number.
fn serial_port_name(component: &str) -> Option<&str> {
    if !component.get(..4)?.eq_ignore_ascii_case("ASRL") {
        return None;
    }
    let name = &component[4..];
    let is_com = name.len() > 3
        && name[..3].eq_ignore_ascii_case("COM")
        && name[3..].bytes().all(|b| b.is_ascii_digit());
    (name.starts_with('/') && name.len() > 1 || is_com).then_some(name)
}

/// Recognise a resource class name, case-insensitively.
fn resource_class(s: &str) -> Option<ResourceClass> {
    [
        ResourceClass::Instr,
        ResourceClass::Raw,
        ResourceClass::Socket,
        ResourceClass::Backplane,
    ]
    .into_iter()
    .find(|class| class.as_str().eq_ignore_ascii_case(s))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usb(s: &str) -> UsbAddress {
        match parse_resource_string(s).unwrap() {
            ResourceAddress::Usb(a) => a,
            other => panic!("expected USB address, got {other:?}"),
        }
    }

    fn tcpip(s: &str) -> TcpIpAddress {
        match parse_resource_string(s).unwrap() {
            ResourceAddress::TcpIp(a) => a,
            other => panic!("expected TCPIP address, got {other:?}"),
        }
    }

    fn gpib(s: &str) -> GpibAddress {
        match parse_resource_string(s).unwrap() {
            ResourceAddress::Gpib(a) => a,
            other => panic!("expected GPIB address, got {other:?}"),
        }
    }

    fn assert_invalid(s: &str) {
        match parse_resource_string(s) {
            Err(e) => assert_eq!(e.code(), StatusCode::ERROR_INV_RSRC_NAME, "{s}"),
            Ok(a) => panic!("'{s}' should be rejected, parsed as {a:?}"),
        }
    }

    #[test]
    fn test_parse_usb_full() {
        let a = usb("USB0::0x1234::0x5678::SERIALNUM::INSTR");
        assert_eq!(a.board, 0);
        assert_eq!(a.manufacturer_id, 0x1234);
        assert_eq!(a.model_code, 0x5678);
        assert_eq!(a.serial_number, "SERIALNUM");
        assert_eq!(a.interface_number, None);
        assert_eq!(a.resource_class, ResourceClass::Instr);
    }

    #[test]
    fn test_parse_usb_variants() {
        assert_eq!(
            usb("USB0::0x1234::0x5678::SN123::RAW").resource_class,
            ResourceClass::Raw
        );
        let a = usb("USB0::0x1234::0x5678::SN123::0::INSTR");
        assert_eq!(a.interface_number, Some(0));
        let a = usb("USB0::0x1234::0x5678::SN123::2");
        assert_eq!(a.interface_number, Some(2));
        assert_eq!(a.resource_class, ResourceClass::Instr);
        // Class is optional, decimal IDs are allowed, board defaults to 0.
        let a = usb("usb::4660::22136::SN");
        assert_eq!(
            (a.board, a.manufacturer_id, a.model_code),
            (0, 0x1234, 0x5678)
        );
        assert_eq!(usb("USB3::0X1aB2::0x0001::SN::instr").board, 3);
    }

    #[test]
    fn test_usb_serial_keeps_all_characters() {
        // Previously "SN.1" was silently truncated to "SN", which could open
        // a different device.
        assert_eq!(
            usb("USB0::0x1234::0x5678::SN.1::INSTR").serial_number,
            "SN.1"
        );
        assert_eq!(
            usb("USB0::0x1234::0x5678::A/B+C#1::INSTR").serial_number,
            "A/B+C#1"
        );
    }

    #[test]
    fn test_parse_tcpip_basic() {
        let a = tcpip("TCPIP::192.168.1.1::INSTR");
        assert_eq!(a.host, "192.168.1.1");
        assert_eq!(a.lan_device_name, None);
        assert_eq!(a.resource_class, ResourceClass::Instr);

        let a = tcpip("TCPIP0::scope.lab.example");
        assert_eq!(a.host, "scope.lab.example");
        assert_eq!(a.resource_class, ResourceClass::Instr);
    }

    #[test]
    fn test_parse_tcpip_lan_device_name() {
        let a = tcpip("TCPIP0::10.0.0.5::hislip0::INSTR");
        assert_eq!(a.lan_device_name.as_deref(), Some("hislip0"));
        let a = tcpip("TCPIP0::10.0.0.5::gpib0,2");
        assert_eq!(a.lan_device_name.as_deref(), Some("gpib0,2"));
        assert_eq!(a.resource_class, ResourceClass::Instr);
    }

    #[test]
    fn test_parse_tcpip_socket() {
        let a = tcpip("TCPIP0::192.168.1.1::5025::SOCKET");
        assert_eq!(a.port, Some(5025));
        assert_eq!(a.lan_device_name, None);
        assert_eq!(a.resource_class, ResourceClass::Socket);
    }

    #[test]
    fn test_parse_tcpip_ipv6() {
        let a = tcpip("TCPIP0::[fe80::1]::INSTR");
        assert_eq!(a.host, "fe80::1");
        let a = tcpip("TCPIP0::[2001:db8::42]::5025::SOCKET");
        assert_eq!(a.host, "2001:db8::42");
        assert_eq!(a.port, Some(5025));
        let a = tcpip("TCPIP0::[fe80::1%eth0]::inst0::INSTR");
        assert_eq!(a.host, "fe80::1%eth0");

        let s = "TCPIP0::[2001:db8::42]::5025::SOCKET";
        assert_eq!(parse_resource_string(s).unwrap().to_resource_string(), s);
    }

    #[test]
    fn test_parse_gpib() {
        assert_eq!(gpib("GPIB0::22::INSTR").primary_address, 22);
        let a = gpib("GPIB0::1::2::INSTR");
        assert_eq!(a.primary_address, 1);
        assert_eq!(a.secondary_address, Some(2));
        let a = gpib("GPIB1::5::30");
        assert_eq!((a.board, a.secondary_address), (1, Some(30)));
    }

    #[test]
    fn test_parse_serial() {
        match parse_resource_string("ASRL1::INSTR").unwrap() {
            ResourceAddress::Serial(s) => assert_eq!(s.board, 1),
            other => panic!("expected serial address, got {other:?}"),
        }
        assert!(parse_resource_string("ASRL7").is_ok());

        for (s, name) in [
            ("ASRL/dev/ttyUSB0::INSTR", "/dev/ttyUSB0"),
            (
                "asrl/dev/cu.usbserial-A10K::INSTR",
                "/dev/cu.usbserial-A10K",
            ),
            ("ASRLCOM3::INSTR", "COM3"),
            ("ASRLcom12", "com12"),
        ] {
            match parse_resource_string(s).unwrap() {
                ResourceAddress::Serial(a) => {
                    assert_eq!((a.board, a.port_name.as_deref()), (0, Some(name)), "{s}")
                }
                other => panic!("expected serial address, got {other:?}"),
            }
        }
        for s in [
            "ASRL/::INSTR",
            "ASRLCOM::INSTR",
            "ASRLCOMX::INSTR",
            "ASRL/dev/x::SOCKET",
        ] {
            assert_invalid(s);
        }
    }

    #[test]
    fn test_whitespace_is_trimmed() {
        assert_eq!(usb("  USB0::0x1::0x2::SN::INSTR\n").serial_number, "SN");
    }

    #[test]
    fn test_rejects_trailing_input() {
        for s in [
            "USB0::0x1234::0x5678::SN::INSTRxyz",
            "USB0::0x1234::0x5678::SN::INSTR::junk",
            "USB0::0x1234::0x5678::SN::0::INSTR::junk",
            "TCPIP0::host::inst0::INSTR::junk",
            "TCPIP0::host::5025::SOCKET::junk",
            "GPIB0::22::INSTR garbage",
            "GPIB0::1::2::INSTR::3",
            "ASRL1zzz",
            "ASRL1::INSTR::x",
        ] {
            assert_invalid(s);
        }
    }

    #[test]
    fn test_rejects_malformed() {
        for s in [
            "",
            "   ",
            "INSTR",
            "0::INSTR",
            "FOO0::1::INSTR",
            "USB0",
            "USB0::0x1234::0x5678",
            "USB0::0x1234::::SN::INSTR",
            "USB0::0x1234::0x5678::SN::",
            "USB0::0x12345::0x5678::SN::INSTR",
            "USB0::0xZZ::0x5678::SN::INSTR",
            "USB0::0x::0x5678::SN::INSTR",
            "USB0::0x1234::0x5678::SN::256::INSTR",
            "USB0::0x1234::0x5678::SN::SOCKET",
            "USB99999::0x1234::0x5678::SN::INSTR",
            "TCPIP0::host::SOCKET",
            "TCPIP0::host::RAW",
            "TCPIP0::host::notaport::SOCKET",
            "TCPIP0::host::70000::SOCKET",
            "TCPIP0::host::inst0::RAW",
            "TCPIP0::bad host::INSTR",
            "TCPIP0::fe80::1::2::INSTR",
            "TCPIP0::[fe80::1::INSTR",
            "TCPIP0::[not-ipv6]::INSTR",
            "TCPIP0::[fe80::1]x::INSTR",
            "TCPIP0::[fe80::1%]::INSTR",
            "GPIB0::31::INSTR",
            "GPIB0::1::31::INSTR",
            "GPIB0::INSTR",
            "GPIB0::22::RAW",
            "ASRL1::SOCKET",
            "USB0::0x1234::0x5678::S\u{7}N::INSTR",
        ] {
            assert_invalid(s);
        }
    }

    #[test]
    fn test_from_str() {
        let a: ResourceAddress = "GPIB0::22::INSTR".parse().unwrap();
        assert_eq!(a.interface_type(), InterfaceType::Gpib);
        assert!("nope".parse::<ResourceAddress>().is_err());
    }

    #[test]
    fn test_roundtrip() {
        for s in [
            "USB0::0x1234::0x5678::SN123::INSTR",
            "USB1::0xABCD::0x0001::SN.1::3::RAW",
            "TCPIP0::192.168.1.1::INSTR",
            "TCPIP0::host::hislip0::INSTR",
            "TCPIP2::host::5025::SOCKET",
            "TCPIP0::[::1]::INSTR",
            "GPIB0::22::INSTR",
            "GPIB0::1::2::INSTR",
            "ASRL1::INSTR",
        ] {
            assert_eq!(parse_resource_string(s).unwrap().to_resource_string(), s);
        }
    }

    mod prop {
        use super::*;
        use proptest::prelude::*;

        fn usb_address() -> impl Strategy<Value = ResourceAddress> {
            (
                any::<u16>(),
                any::<u16>(),
                any::<u16>(),
                "[A-Za-z0-9._/+#-]{1,24}",
                proptest::option::of(any::<u8>()),
                prop_oneof![Just(ResourceClass::Instr), Just(ResourceClass::Raw)],
            )
                .prop_map(|(board, mid, model, serial, iface, class)| {
                    ResourceAddress::Usb(UsbAddress {
                        board,
                        manufacturer_id: mid,
                        model_code: model,
                        serial_number: serial,
                        interface_number: iface,
                        resource_class: class,
                    })
                })
        }

        fn host() -> impl Strategy<Value = String> {
            prop_oneof![
                "[a-z][a-z0-9-]{0,10}(\\.[a-z0-9-]{1,8}){0,2}",
                any::<std::net::Ipv4Addr>().prop_map(|a| a.to_string()),
                any::<std::net::Ipv6Addr>().prop_map(|a| a.to_string()),
            ]
        }

        fn tcpip_address() -> impl Strategy<Value = ResourceAddress> {
            let instr = (
                any::<u16>(),
                host(),
                proptest::option::of("[a-z][a-z0-9_]{0,6}(,[0-9]{1,4})?"),
            )
                .prop_map(|(board, host, lan)| {
                    ResourceAddress::TcpIp(TcpIpAddress {
                        board,
                        host,
                        lan_device_name: lan,
                        port: None,
                        resource_class: ResourceClass::Instr,
                    })
                });
            let socket = (any::<u16>(), host(), any::<u16>()).prop_map(|(board, host, port)| {
                ResourceAddress::TcpIp(TcpIpAddress {
                    board,
                    host,
                    lan_device_name: None,
                    port: Some(port),
                    resource_class: ResourceClass::Socket,
                })
            });
            prop_oneof![instr, socket]
        }

        fn gpib_address() -> impl Strategy<Value = ResourceAddress> {
            (any::<u16>(), 0u8..=30, proptest::option::of(0u8..=30)).prop_map(
                |(board, primary, secondary)| {
                    ResourceAddress::Gpib(GpibAddress {
                        board,
                        primary_address: primary,
                        secondary_address: secondary,
                        resource_class: ResourceClass::Instr,
                    })
                },
            )
        }

        fn serial_address() -> impl Strategy<Value = ResourceAddress> {
            prop_oneof![
                any::<u16>().prop_map(|board| (board, None)),
                "(/dev/tty[A-Za-z0-9._-]{1,8}|COM[0-9]{1,3})".prop_map(|n| (0, Some(n))),
            ]
            .prop_map(|(board, port_name)| {
                ResourceAddress::Serial(SerialAddress {
                    board,
                    port_name,
                    resource_class: ResourceClass::Instr,
                })
            })
        }

        fn address() -> impl Strategy<Value = ResourceAddress> {
            prop_oneof![
                usb_address(),
                tcpip_address(),
                gpib_address(),
                serial_address()
            ]
        }

        proptest! {
            #[test]
            fn formatted_addresses_parse_back(addr in address()) {
                let s = addr.to_resource_string();
                let parsed = parse_resource_string(&s);
                prop_assert_eq!(parsed.ok(), Some(addr), "{}", s);
            }

            #[test]
            fn parsing_never_panics(s in "\\PC{0,64}") {
                let _ = parse_resource_string(&s);
            }

            #[test]
            fn parsing_is_canonical(
                s in "(USB|TCPIP|GPIB|ASRL|usb|tcpip)[0-9]{0,2}(::[A-Za-z0-9.,\\[\\]:%-]{1,10}){0,5}"
            ) {
                // Anything accepted formats to a string that parses to the same address.
                if let Ok(addr) = parse_resource_string(&s) {
                    let again = parse_resource_string(&addr.to_resource_string());
                    prop_assert_eq!(again.ok(), Some(addr));
                }
            }
        }
    }
}
