//! VISA resource string parser using nom.

use nom::{
    branch::alt,
    bytes::complete::{tag, tag_no_case, take_while, take_while1},
    character::complete::digit1,
    combinator::{map_res, opt, value},
    sequence::preceded,
    IResult,
};

use super::types::*;
use crate::error::{Error, Result};
use crate::types::StatusCode;

/// Parse a VISA resource string.
///
/// # Examples
///
/// ```
/// use rvisa::resource::parse_resource_string;
///
/// let addr = parse_resource_string("USB0::0x1234::0x5678::SERIAL::INSTR").unwrap();
/// assert_eq!(addr.interface_type(), rvisa::InterfaceType::Usb);
/// ```
pub fn parse_resource_string(input: &str) -> Result<ResourceAddress> {
    let input = input.trim();
    if input.is_empty() {
        return Err(Error::new(StatusCode::ERROR_INV_RSRC_NAME)
            .with_context("empty resource string"));
    }

    // Try each interface parser in order
    if let Ok((_, addr)) = parse_usb(input) {
        return Ok(addr);
    }
    if let Ok((_, addr)) = parse_tcpip(input) {
        return Ok(addr);
    }
    if let Ok((_, addr)) = parse_gpib(input) {
        return Ok(addr);
    }
    if let Ok((_, addr)) = parse_serial(input) {
        return Ok(addr);
    }

    Err(Error::new(StatusCode::ERROR_INV_RSRC_NAME)
        .with_context(format!("could not parse resource string: {}", input)))
}

/// Component separator.
const SEP: &str = "::";

/// Parse the separator `::`.
fn separator(input: &str) -> IResult<&str, &str> {
    tag(SEP)(input)
}

/// Parse an optional board number (e.g., USB0, GPIB1).
fn parse_board_number(input: &str) -> IResult<&str, u16> {
    map_res(take_while(|c: char| c.is_ascii_digit()), |s: &str| {
        if s.is_empty() {
            Ok(0u16)
        } else {
            s.parse::<u16>()
        }
    })(input)
}

/// Parse a hex value (0x1234 or decimal).
fn parse_hex_u16(input: &str) -> IResult<&str, u16> {
    alt((
        // With 0x prefix
        preceded(
            tag_no_case("0x"),
            map_res(take_while1(|c: char| c.is_ascii_hexdigit()), |s: &str| {
                u16::from_str_radix(s, 16)
            }),
        ),
        // Without prefix (decimal)
        map_res(digit1, |s: &str| s.parse::<u16>()),
    ))(input)
}

/// Parse a decimal integer (u16).
fn parse_decimal_u16(input: &str) -> IResult<&str, u16> {
    map_res(digit1, |s: &str| s.parse::<u16>())(input)
}

/// Parse a decimal integer (u8).
fn parse_decimal_u8(input: &str) -> IResult<&str, u8> {
    map_res(digit1, |s: &str| s.parse::<u8>())(input)
}

/// Parse a serial number (alphanumeric string).
fn parse_serial_number(input: &str) -> IResult<&str, &str> {
    take_while1(|c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_')(input)
}

/// Parse resource class suffix.
fn parse_resource_class(input: &str) -> IResult<&str, ResourceClass> {
    alt((
        value(ResourceClass::Instr, tag_no_case("INSTR")),
        value(ResourceClass::Raw, tag_no_case("RAW")),
        value(ResourceClass::Socket, tag_no_case("SOCKET")),
        value(ResourceClass::Backplane, tag_no_case("BACKPLANE")),
    ))(input)
}

/// Parse USB resource string.
/// Format: USB[board]::manufacturer_id::model_code::serial_number[::interface_number][::INSTR|RAW]
fn parse_usb(input: &str) -> IResult<&str, ResourceAddress> {
    let (input, _) = tag_no_case("USB")(input)?;
    let (input, board) = parse_board_number(input)?;
    let (input, _) = separator(input)?;
    let (input, manufacturer_id) = parse_hex_u16(input)?;
    let (input, _) = separator(input)?;
    let (input, model_code) = parse_hex_u16(input)?;
    let (input, _) = separator(input)?;
    let (input, serial_number) = parse_serial_number(input)?;

    // Try to parse optional parts: [::interface_number][::INSTR|RAW]
    let (input, opt_parts) = opt(preceded(separator, parse_usb_optional_parts))(input)?;

    let (interface_number, resource_class) = opt_parts.unwrap_or((None, ResourceClass::Instr));

    Ok((
        input,
        ResourceAddress::Usb(UsbAddress {
            board,
            manufacturer_id,
            model_code,
            serial_number: serial_number.to_string(),
            interface_number,
            resource_class,
        }),
    ))
}

/// Parse optional USB parts: interface_number and/or resource class.
fn parse_usb_optional_parts(input: &str) -> IResult<&str, (Option<u8>, ResourceClass)> {
    // Try interface number first
    if let Ok((remaining, iface)) = parse_decimal_u8(input) {
        // Check for resource class after interface number
        if let Ok((remaining2, _)) = separator(remaining) {
            if let Ok((remaining3, class)) = parse_resource_class(remaining2) {
                return Ok((remaining3, (Some(iface), class)));
            }
        }
        return Ok((remaining, (Some(iface), ResourceClass::Instr)));
    }

    // Try resource class only
    if let Ok((remaining, class)) = parse_resource_class(input) {
        return Ok((remaining, (None, class)));
    }

    // Nothing found
    Ok((input, (None, ResourceClass::Instr)))
}

/// Parse hostname or IP address.
fn parse_host(input: &str) -> IResult<&str, &str> {
    take_while1(|c: char| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_')(input)
}

/// Parse LAN device name (e.g., "inst0", "hislip0").
fn parse_lan_device_name(input: &str) -> IResult<&str, &str> {
    take_while1(|c: char| c.is_ascii_alphanumeric() || c == ',' || c == '-' || c == '_')(input)
}

/// Parse TCPIP resource string.
/// Formats:
///   TCPIP[board]::host_address[::lan_device_name][::INSTR]
///   TCPIP[board]::host_address::port::SOCKET
fn parse_tcpip(input: &str) -> IResult<&str, ResourceAddress> {
    let (input, _) = tag_no_case("TCPIP")(input)?;
    let (input, board) = parse_board_number(input)?;
    let (input, _) = separator(input)?;
    let (input, host) = parse_host(input)?;

    // Try SOCKET format first (host::port::SOCKET)
    if let Ok((remaining, _)) = separator(input) {
        if let Ok((remaining2, port)) = parse_decimal_u16(remaining) {
            if let Ok((remaining3, _)) = separator(remaining2) {
                if let Ok((remaining4, class)) = parse_resource_class(remaining3) {
                    if class == ResourceClass::Socket {
                        return Ok((
                            remaining4,
                            ResourceAddress::TcpIp(TcpIpAddress {
                                board,
                                host: host.to_string(),
                                lan_device_name: None,
                                port: Some(port),
                                resource_class: ResourceClass::Socket,
                            }),
                        ));
                    }
                }
            }
        }
    }

    // Parse as INSTR format
    let (input, lan_device_name) = opt(preceded(separator, parse_lan_device_name))(input)?;
    let (input, resource_class) = opt(preceded(separator, parse_resource_class))(input)?;

    // Filter out INSTR from lan_device_name if it was captured there
    let lan_device_name = lan_device_name.and_then(|name| {
        if name.eq_ignore_ascii_case("INSTR") {
            None
        } else {
            Some(name.to_string())
        }
    });

    Ok((
        input,
        ResourceAddress::TcpIp(TcpIpAddress {
            board,
            host: host.to_string(),
            lan_device_name,
            port: None,
            resource_class: resource_class.unwrap_or(ResourceClass::Instr),
        }),
    ))
}

/// Parse GPIB resource string.
/// Format: GPIB[board]::primary_address[::secondary_address][::INSTR]
fn parse_gpib(input: &str) -> IResult<&str, ResourceAddress> {
    let (input, _) = tag_no_case("GPIB")(input)?;
    let (input, board) = parse_board_number(input)?;
    let (input, _) = separator(input)?;
    let (input, primary_address) = parse_decimal_u8(input)?;

    // Try to parse optional parts
    let (input, opt_parts) = opt(preceded(separator, parse_gpib_optional_parts))(input)?;

    let (secondary_address, resource_class) = opt_parts.unwrap_or((None, ResourceClass::Instr));

    Ok((
        input,
        ResourceAddress::Gpib(GpibAddress {
            board,
            primary_address,
            secondary_address,
            resource_class,
        }),
    ))
}

/// Parse optional GPIB parts: secondary_address and/or resource class.
fn parse_gpib_optional_parts(input: &str) -> IResult<&str, (Option<u8>, ResourceClass)> {
    // Try secondary address first
    if let Ok((remaining, secondary)) = parse_decimal_u8(input) {
        // Check for resource class
        if let Ok((remaining2, _)) = separator(remaining) {
            if let Ok((remaining3, class)) = parse_resource_class(remaining2) {
                return Ok((remaining3, (Some(secondary), class)));
            }
        }
        return Ok((remaining, (Some(secondary), ResourceClass::Instr)));
    }

    // Try resource class only
    if let Ok((remaining, class)) = parse_resource_class(input) {
        return Ok((remaining, (None, class)));
    }

    Ok((input, (None, ResourceClass::Instr)))
}

/// Parse Serial/ASRL resource string.
/// Format: ASRL[board][::INSTR]
fn parse_serial(input: &str) -> IResult<&str, ResourceAddress> {
    let (input, _) = tag_no_case("ASRL")(input)?;
    let (input, board) = parse_board_number(input)?;
    let (input, resource_class) = opt(preceded(separator, parse_resource_class))(input)?;

    Ok((
        input,
        ResourceAddress::Serial(SerialAddress {
            board,
            resource_class: resource_class.unwrap_or(ResourceClass::Instr),
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_usb_full() {
        let result = parse_resource_string("USB0::0x1234::0x5678::SERIALNUM::INSTR");
        assert!(result.is_ok());
        let addr = result.unwrap();
        if let ResourceAddress::Usb(usb) = addr {
            assert_eq!(usb.board, 0);
            assert_eq!(usb.manufacturer_id, 0x1234);
            assert_eq!(usb.model_code, 0x5678);
            assert_eq!(usb.serial_number, "SERIALNUM");
            assert_eq!(usb.resource_class, ResourceClass::Instr);
        } else {
            panic!("Expected USB address");
        }
    }

    #[test]
    fn test_parse_usb_raw() {
        let result = parse_resource_string("USB0::0x1234::0x5678::SN123::RAW");
        assert!(result.is_ok());
        if let ResourceAddress::Usb(usb) = result.unwrap() {
            assert_eq!(usb.resource_class, ResourceClass::Raw);
        }
    }

    #[test]
    fn test_parse_usb_with_interface() {
        let result = parse_resource_string("USB0::0x1234::0x5678::SN123::0::INSTR");
        assert!(result.is_ok());
        if let ResourceAddress::Usb(usb) = result.unwrap() {
            assert_eq!(usb.interface_number, Some(0));
        }
    }

    #[test]
    fn test_parse_tcpip_basic() {
        let result = parse_resource_string("TCPIP::192.168.1.1::INSTR");
        assert!(result.is_ok());
        if let ResourceAddress::TcpIp(tcp) = result.unwrap() {
            assert_eq!(tcp.host, "192.168.1.1");
            assert_eq!(tcp.resource_class, ResourceClass::Instr);
        }
    }

    #[test]
    fn test_parse_tcpip_socket() {
        let result = parse_resource_string("TCPIP0::192.168.1.1::5025::SOCKET");
        assert!(result.is_ok());
        if let ResourceAddress::TcpIp(tcp) = result.unwrap() {
            assert_eq!(tcp.port, Some(5025));
            assert_eq!(tcp.resource_class, ResourceClass::Socket);
        }
    }

    #[test]
    fn test_parse_gpib() {
        let result = parse_resource_string("GPIB0::22::INSTR");
        assert!(result.is_ok());
        if let ResourceAddress::Gpib(gpib) = result.unwrap() {
            assert_eq!(gpib.primary_address, 22);
        }
    }

    #[test]
    fn test_parse_gpib_with_secondary() {
        let result = parse_resource_string("GPIB0::1::2::INSTR");
        assert!(result.is_ok());
        if let ResourceAddress::Gpib(gpib) = result.unwrap() {
            assert_eq!(gpib.primary_address, 1);
            assert_eq!(gpib.secondary_address, Some(2));
        }
    }

    #[test]
    fn test_parse_serial() {
        let result = parse_resource_string("ASRL1::INSTR");
        assert!(result.is_ok());
        if let ResourceAddress::Serial(serial) = result.unwrap() {
            assert_eq!(serial.board, 1);
        }
    }

    #[test]
    fn test_roundtrip() {
        let original = "USB0::0x1234::0x5678::SN123::INSTR";
        let addr = parse_resource_string(original).unwrap();
        let reconstructed = addr.to_resource_string();
        assert_eq!(original, reconstructed);
    }
}
