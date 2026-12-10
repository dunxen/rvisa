//! Resource address types.

use std::fmt;

/// Interface type enumeration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InterfaceType {
    /// USB Test & Measurement Class.
    Usb,
    /// TCP/IP network.
    TcpIp,
    /// GPIB (IEEE 488).
    Gpib,
    /// Serial (RS-232).
    Serial,
    /// VXI bus.
    Vxi,
    /// PXI bus.
    Pxi,
}

impl InterfaceType {
    /// Returns the canonical string prefix for this interface type.
    pub fn prefix(&self) -> &'static str {
        match self {
            Self::Usb => "USB",
            Self::TcpIp => "TCPIP",
            Self::Gpib => "GPIB",
            Self::Serial => "ASRL",
            Self::Vxi => "VXI",
            Self::Pxi => "PXI",
        }
    }

    /// The VISA interface type code (`VI_INTF_*`), as reported by the
    /// `VI_ATTR_INTF_TYPE` attribute.
    pub fn visa_code(&self) -> u16 {
        match self {
            Self::Gpib => 1,
            Self::Vxi => 2,
            Self::Serial => 4,
            Self::Pxi => 5,
            Self::TcpIp => 6,
            Self::Usb => 7,
        }
    }
}

impl fmt::Display for InterfaceType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.prefix())
    }
}

/// Resource class - INSTR for instruments, RAW for raw access, SOCKET for TCP sockets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ResourceClass {
    /// Instrument resource.
    #[default]
    Instr,
    /// Raw USB resource.
    Raw,
    /// TCP socket resource.
    Socket,
    /// Backplane resource.
    Backplane,
}

impl ResourceClass {
    /// Get the string representation.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Instr => "INSTR",
            Self::Raw => "RAW",
            Self::Socket => "SOCKET",
            Self::Backplane => "BACKPLANE",
        }
    }
}

impl fmt::Display for ResourceClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

/// Parsed USB resource address.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct UsbAddress {
    /// Board number (default 0).
    pub board: u16,
    /// USB vendor ID.
    pub manufacturer_id: u16,
    /// USB product ID.
    pub model_code: u16,
    /// Device serial number.
    pub serial_number: String,
    /// USB interface number (optional).
    pub interface_number: Option<u8>,
    /// Resource class.
    pub resource_class: ResourceClass,
}

/// Parsed TCP/IP resource address.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TcpIpAddress {
    /// Board number (default 0).
    pub board: u16,
    /// Hostname or IP address. IPv6 addresses are stored without brackets.
    pub host: String,
    /// LAN device name (e.g., "inst0").
    pub lan_device_name: Option<String>,
    /// Port number (for SOCKET resources).
    pub port: Option<u16>,
    /// Resource class.
    pub resource_class: ResourceClass,
}

/// Parsed GPIB resource address.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GpibAddress {
    /// Board number (default 0).
    pub board: u16,
    /// Primary GPIB address (0-30).
    pub primary_address: u8,
    /// Secondary GPIB address (0-30, optional).
    pub secondary_address: Option<u8>,
    /// Resource class.
    pub resource_class: ResourceClass,
}

/// Parsed serial resource address.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SerialAddress {
    /// Port number (`ASRL1` is COM1 on Windows and `/dev/ttyS0` elsewhere).
    /// 0 when the port is given by name.
    pub board: u16,
    /// The port's system name, for resource strings such as
    /// `ASRL/dev/ttyUSB0::INSTR` or `ASRLCOM3::INSTR`.
    pub port_name: Option<String>,
    /// Resource class.
    pub resource_class: ResourceClass,
}

/// Unified parsed resource address.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ResourceAddress {
    /// USB resource.
    Usb(UsbAddress),
    /// TCP/IP resource.
    TcpIp(TcpIpAddress),
    /// GPIB resource.
    Gpib(GpibAddress),
    /// Serial resource.
    Serial(SerialAddress),
}

impl ResourceAddress {
    /// Get the interface type for this address.
    pub fn interface_type(&self) -> InterfaceType {
        match self {
            Self::Usb(_) => InterfaceType::Usb,
            Self::TcpIp(_) => InterfaceType::TcpIp,
            Self::Gpib(_) => InterfaceType::Gpib,
            Self::Serial(_) => InterfaceType::Serial,
        }
    }

    /// Get the resource class for this address.
    pub fn resource_class(&self) -> ResourceClass {
        match self {
            Self::Usb(addr) => addr.resource_class,
            Self::TcpIp(addr) => addr.resource_class,
            Self::Gpib(addr) => addr.resource_class,
            Self::Serial(addr) => addr.resource_class,
        }
    }

    /// Get the board number.
    pub fn board(&self) -> u16 {
        match self {
            Self::Usb(addr) => addr.board,
            Self::TcpIp(addr) => addr.board,
            Self::Gpib(addr) => addr.board,
            Self::Serial(addr) => addr.board,
        }
    }

    /// Convert back to canonical resource string.
    pub fn to_resource_string(&self) -> String {
        match self {
            Self::Usb(addr) => {
                let mut s = format!(
                    "USB{}::0x{:04X}::0x{:04X}::{}",
                    addr.board, addr.manufacturer_id, addr.model_code, addr.serial_number
                );
                if let Some(iface) = addr.interface_number {
                    s.push_str(&format!("::{}", iface));
                }
                s.push_str("::");
                s.push_str(addr.resource_class.as_str());
                s
            }
            Self::TcpIp(addr) => {
                // IPv6 literals contain ':' and must be bracketed to keep the
                // `::` separators unambiguous.
                let mut s = if addr.host.contains(':') {
                    format!("TCPIP{}::[{}]", addr.board, addr.host)
                } else {
                    format!("TCPIP{}::{}", addr.board, addr.host)
                };
                match addr.resource_class {
                    ResourceClass::Socket => {
                        if let Some(port) = addr.port {
                            s.push_str(&format!("::{}::SOCKET", port));
                        }
                    }
                    _ => {
                        if let Some(ref device) = addr.lan_device_name {
                            s.push_str(&format!("::{}", device));
                        }
                        s.push_str("::INSTR");
                    }
                }
                s
            }
            Self::Gpib(addr) => {
                let mut s = format!("GPIB{}::{}", addr.board, addr.primary_address);
                if let Some(secondary) = addr.secondary_address {
                    s.push_str(&format!("::{}", secondary));
                }
                s.push_str("::INSTR");
                s
            }
            Self::Serial(addr) => match &addr.port_name {
                Some(name) => format!("ASRL{name}::INSTR"),
                None => format!("ASRL{}::INSTR", addr.board),
            },
        }
    }
}

impl fmt::Display for ResourceAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.to_resource_string())
    }
}

impl SerialAddress {
    /// The system name of the port to open: the explicit name if there is
    /// one, otherwise `COM<board>` on Windows and `/dev/ttyS<board - 1>`
    /// elsewhere.
    pub fn system_port_name(&self) -> String {
        if let Some(name) = &self.port_name {
            return name.clone();
        }
        if cfg!(windows) {
            format!("COM{}", self.board)
        } else {
            format!("/dev/ttyS{}", self.board.saturating_sub(1))
        }
    }
}
