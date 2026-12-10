//! Type-safe VISA attribute system.
//!
//! Attributes are read and written with
//! [`Session::get_attribute`](crate::Session::get_attribute) and
//! [`Session::set_attribute`](crate::Session::set_attribute), using the
//! identifiers in [`attrs`] and values of type [`AttrValue`].

use std::fmt;
use std::time::Duration;

use crate::error::{Error, Result};
use crate::types::{StatusCode, ViAttr};

/// Timeout value for I/O operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Timeout {
    /// Immediate timeout (no wait).
    Immediate,
    /// Infinite timeout (wait forever).
    Infinite,
    /// Timeout in milliseconds.
    Milliseconds(u32),
}

impl Timeout {
    /// Convert to milliseconds value.
    pub fn as_millis(&self) -> u32 {
        match self {
            Self::Immediate => 0,
            Self::Infinite => 0xFFFFFFFF,
            Self::Milliseconds(ms) => *ms,
        }
    }

    /// Convert from milliseconds value.
    pub fn from_millis(ms: u32) -> Self {
        match ms {
            0 => Self::Immediate,
            0xFFFFFFFF => Self::Infinite,
            ms => Self::Milliseconds(ms),
        }
    }

    /// Convert to Duration.
    pub fn as_duration(&self) -> Option<Duration> {
        match self {
            Self::Immediate => Some(Duration::ZERO),
            Self::Infinite => None,
            Self::Milliseconds(ms) => Some(Duration::from_millis(*ms as u64)),
        }
    }
}

impl Default for Timeout {
    fn default() -> Self {
        Self::Milliseconds(2000)
    }
}

impl From<Duration> for Timeout {
    fn from(d: Duration) -> Self {
        let ms = d.as_millis();
        if ms == 0 {
            Self::Immediate
        } else if ms > u32::MAX as u128 {
            Self::Infinite
        } else {
            Self::Milliseconds(ms as u32)
        }
    }
}

/// The value of a VISA attribute.
///
/// Each attribute has one type, given in its documentation in [`attrs`].
/// Setting an attribute with a value of the wrong type fails with
/// `VI_ERROR_NSUP_ATTR_STATE`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum AttrValue {
    /// `ViBoolean`.
    Bool(bool),
    /// `ViUInt8`.
    U8(u8),
    /// `ViUInt16` (and `ViInt16` attributes whose values are never negative).
    U16(u16),
    /// `ViUInt32`.
    U32(u32),
    /// `ViString`.
    String(String),
}

impl AttrValue {
    fn type_name(&self) -> &'static str {
        match self {
            Self::Bool(_) => "bool",
            Self::U8(_) => "u8",
            Self::U16(_) => "u16",
            Self::U32(_) => "u32",
            Self::String(_) => "string",
        }
    }

    fn wrong_type(&self, attr: ViAttr, expected: &str) -> Error {
        Error::new(StatusCode::ERROR_NSUP_ATTR_STATE).with_context(format!(
            "attribute {attr:?} takes a {expected} value, not a {}",
            self.type_name()
        ))
    }

    /// The value as a `bool`, for `attr`.
    pub fn as_bool(&self, attr: ViAttr) -> Result<bool> {
        match self {
            Self::Bool(v) => Ok(*v),
            other => Err(other.wrong_type(attr, "bool")),
        }
    }

    /// The value as a `u8`, for `attr`.
    pub fn as_u8(&self, attr: ViAttr) -> Result<u8> {
        match self {
            Self::U8(v) => Ok(*v),
            other => Err(other.wrong_type(attr, "u8")),
        }
    }

    /// The value as a `u16`, for `attr`.
    pub fn as_u16(&self, attr: ViAttr) -> Result<u16> {
        match self {
            Self::U16(v) => Ok(*v),
            other => Err(other.wrong_type(attr, "u16")),
        }
    }

    /// The value as a `u32`, for `attr`.
    pub fn as_u32(&self, attr: ViAttr) -> Result<u32> {
        match self {
            Self::U32(v) => Ok(*v),
            other => Err(other.wrong_type(attr, "u32")),
        }
    }

    /// The value as a string, for `attr`.
    pub fn as_str(&self, attr: ViAttr) -> Result<&str> {
        match self {
            Self::String(v) => Ok(v),
            other => Err(other.wrong_type(attr, "string")),
        }
    }
}

impl fmt::Display for AttrValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bool(v) => write!(f, "{v}"),
            Self::U8(v) => write!(f, "{v}"),
            Self::U16(v) => write!(f, "{v}"),
            Self::U32(v) => write!(f, "{v}"),
            Self::String(v) => write!(f, "{v}"),
        }
    }
}

impl From<bool> for AttrValue {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}

impl From<u8> for AttrValue {
    fn from(v: u8) -> Self {
        Self::U8(v)
    }
}

impl From<u16> for AttrValue {
    fn from(v: u16) -> Self {
        Self::U16(v)
    }
}

impl From<u32> for AttrValue {
    fn from(v: u32) -> Self {
        Self::U32(v)
    }
}

impl From<&str> for AttrValue {
    fn from(v: &str) -> Self {
        Self::String(v.to_string())
    }
}

impl From<String> for AttrValue {
    fn from(v: String) -> Self {
        Self::String(v)
    }
}

/// Error for an attribute a session doesn't support.
pub(crate) fn not_supported(attr: ViAttr) -> Error {
    Error::new(StatusCode::ERROR_NSUP_ATTR).with_context(format!(
        "attribute {attr:?} is not supported by this session"
    ))
}

/// Error for writing a read-only attribute.
pub(crate) fn read_only(attr: ViAttr) -> Error {
    Error::new(StatusCode::ERROR_ATTR_READONLY)
        .with_context(format!("attribute {attr:?} is read-only"))
}

/// VISA attribute identifiers.
///
/// Values match the VISA specification (`visa.h`). Each constant's
/// documentation gives its [`AttrValue`] type and whether it can be written.
pub mod attrs {
    use super::*;

    /// Resource class, e.g. `"INSTR"` (`VI_ATTR_RSRC_CLASS`). String, read-only.
    pub const RSRC_CLASS: ViAttr = ViAttr::from_raw(0xBFFF0001);

    /// Resource name (`VI_ATTR_RSRC_NAME`). String, read-only.
    pub const RSRC_NAME: ViAttr = ViAttr::from_raw(0xBFFF0002);

    /// Lock state (`VI_ATTR_RSRC_LOCK_STATE`): 0 unlocked, 1 exclusive. U32, read-only.
    pub const RSRC_LOCK_STATE: ViAttr = ViAttr::from_raw(0x3FFF0004);

    /// Send END with the last byte of each write (`VI_ATTR_SEND_END_EN`). Bool.
    pub const SEND_END_EN: ViAttr = ViAttr::from_raw(0x3FFF0016);

    /// Termination character (`VI_ATTR_TERMCHAR`). U8.
    pub const TERMCHAR: ViAttr = ViAttr::from_raw(0x3FFF0018);

    /// Timeout in milliseconds (`VI_ATTR_TMO_VALUE`). U32.
    pub const TMO_VALUE: ViAttr = ViAttr::from_raw(0x3FFF001A);

    /// Termination character enable (`VI_ATTR_TERMCHAR_EN`). Bool.
    pub const TERMCHAR_EN: ViAttr = ViAttr::from_raw(0x3FFF0038);

    /// Manufacturer name (`VI_ATTR_MANF_NAME`). String, read-only.
    pub const MANF_NAME: ViAttr = ViAttr::from_raw(0xBFFF0072);

    /// Model name (`VI_ATTR_MODEL_NAME`). String, read-only.
    pub const MODEL_NAME: ViAttr = ViAttr::from_raw(0xBFFF0077);

    /// Manufacturer ID, e.g. the USB vendor ID (`VI_ATTR_MANF_ID`). U16, read-only.
    pub const MANF_ID: ViAttr = ViAttr::from_raw(0x3FFF00D9);

    /// Model code, e.g. the USB product ID (`VI_ATTR_MODEL_CODE`). U16, read-only.
    pub const MODEL_CODE: ViAttr = ViAttr::from_raw(0x3FFF00DF);

    /// Interface instance name, e.g. `"USB0"` (`VI_ATTR_INTF_INST_NAME`). String, read-only.
    pub const INTF_INST_NAME: ViAttr = ViAttr::from_raw(0xBFFF00E9);

    /// Interface type (`VI_ATTR_INTF_TYPE`), see
    /// [`InterfaceType::visa_code`](crate::InterfaceType::visa_code). U16, read-only.
    pub const INTF_TYPE: ViAttr = ViAttr::from_raw(0x3FFF0171);

    /// GPIB primary address (`VI_ATTR_GPIB_PRIMARY_ADDR`). U16, read-only.
    pub const GPIB_PRIMARY_ADDR: ViAttr = ViAttr::from_raw(0x3FFF0172);

    /// GPIB secondary address, `0xFFFF` if none (`VI_ATTR_GPIB_SECONDARY_ADDR`). U16, read-only.
    pub const GPIB_SECONDARY_ADDR: ViAttr = ViAttr::from_raw(0x3FFF0173);

    /// Interface (board) number (`VI_ATTR_INTF_NUM`). U16, read-only.
    pub const INTF_NUM: ViAttr = ViAttr::from_raw(0x3FFF0176);

    /// TCP/IP address as given in the resource string (`VI_ATTR_TCPIP_ADDR`). String, read-only.
    pub const TCPIP_ADDR: ViAttr = ViAttr::from_raw(0xBFFF0195);

    /// TCP/IP host name (`VI_ATTR_TCPIP_HOSTNAME`). String, read-only.
    pub const TCPIP_HOSTNAME: ViAttr = ViAttr::from_raw(0xBFFF0196);

    /// TCP/IP port (`VI_ATTR_TCPIP_PORT`). U16, read-only.
    pub const TCPIP_PORT: ViAttr = ViAttr::from_raw(0x3FFF0197);

    /// LAN device name, e.g. `"inst0"` (`VI_ATTR_TCPIP_DEVICE_NAME`). String, read-only.
    pub const TCPIP_DEVICE_NAME: ViAttr = ViAttr::from_raw(0xBFFF0199);

    /// Disable Nagle's algorithm (`VI_ATTR_TCPIP_NODELAY`). Bool.
    pub const TCPIP_NODELAY: ViAttr = ViAttr::from_raw(0x3FFF019A);

    /// TCP keepalive (`VI_ATTR_TCPIP_KEEPALIVE`). Bool.
    pub const TCPIP_KEEPALIVE: ViAttr = ViAttr::from_raw(0x3FFF019B);

    /// 488.2 compliant (`VI_ATTR_4882_COMPLIANT`). Bool, read-only.
    pub const IS_4882_COMPLIANT: ViAttr = ViAttr::from_raw(0x3FFF019F);

    /// USB serial number (`VI_ATTR_USB_SERIAL_NUM`). String, read-only.
    pub const USB_SERIAL_NUM: ViAttr = ViAttr::from_raw(0xBFFF01A0);

    /// USB interface number (`VI_ATTR_USB_INTFC_NUM`). U16, read-only.
    pub const USB_INTFC_NUM: ViAttr = ViAttr::from_raw(0x3FFF01A1);

    /// USB protocol: 0 USBTMC, 1 USB488 (`VI_ATTR_USB_PROTOCOL`). U16, read-only.
    pub const USB_PROTOCOL: ViAttr = ViAttr::from_raw(0x3FFF01A7);

    /// Serial baud rate (`VI_ATTR_ASRL_BAUD`). U32.
    pub const ASRL_BAUD: ViAttr = ViAttr::from_raw(0x3FFF0021);

    /// Serial data bits, 5-8 (`VI_ATTR_ASRL_DATA_BITS`). U16.
    pub const ASRL_DATA_BITS: ViAttr = ViAttr::from_raw(0x3FFF0022);

    /// Serial parity, see [`asrl`] (`VI_ATTR_ASRL_PARITY`). U16.
    pub const ASRL_PARITY: ViAttr = ViAttr::from_raw(0x3FFF0023);

    /// Serial stop bits, see [`asrl`] (`VI_ATTR_ASRL_STOP_BITS`). U16.
    pub const ASRL_STOP_BITS: ViAttr = ViAttr::from_raw(0x3FFF0024);

    /// Serial flow control, see [`asrl`] (`VI_ATTR_ASRL_FLOW_CNTRL`). U16.
    pub const ASRL_FLOW_CNTRL: ViAttr = ViAttr::from_raw(0x3FFF0025);

    /// Bytes waiting in the serial input buffer (`VI_ATTR_ASRL_AVAIL_NUM`). U32, read-only.
    pub const ASRL_AVAIL_NUM: ViAttr = ViAttr::from_raw(0x3FFF00AC);

    /// How serial reads detect END, see [`asrl`] (`VI_ATTR_ASRL_END_IN`). U16.
    pub const ASRL_END_IN: ViAttr = ViAttr::from_raw(0x3FFF00B3);

    /// How serial writes send END, see [`asrl`] (`VI_ATTR_ASRL_END_OUT`). U16.
    pub const ASRL_END_OUT: ViAttr = ViAttr::from_raw(0x3FFF00B4);
}

/// Values for the serial (ASRL) attributes.
pub mod asrl {
    /// No parity.
    pub const PAR_NONE: u16 = 0;
    /// Odd parity.
    pub const PAR_ODD: u16 = 1;
    /// Even parity.
    pub const PAR_EVEN: u16 = 2;
    /// Mark parity.
    pub const PAR_MARK: u16 = 3;
    /// Space parity.
    pub const PAR_SPACE: u16 = 4;

    /// One stop bit.
    pub const STOP_ONE: u16 = 10;
    /// One and a half stop bits.
    pub const STOP_ONE5: u16 = 15;
    /// Two stop bits.
    pub const STOP_TWO: u16 = 20;

    /// No flow control.
    pub const FLOW_NONE: u16 = 0;
    /// XON/XOFF software flow control.
    pub const FLOW_XON_XOFF: u16 = 1;
    /// RTS/CTS hardware flow control.
    pub const FLOW_RTS_CTS: u16 = 2;
    /// DTR/DSR hardware flow control.
    pub const FLOW_DTR_DSR: u16 = 4;

    /// No END indicator.
    pub const END_NONE: u16 = 0;
    /// END is the last bit (9th data bit).
    pub const END_LAST_BIT: u16 = 1;
    /// END is the termination character.
    pub const END_TERMCHAR: u16 = 2;
    /// END is a break.
    pub const END_BREAK: u16 = 3;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attribute_ids_match_visa_h() {
        // Two IDs here used to be wrong (INTF_NUM, USB_SERIAL_NUM).
        assert_eq!(attrs::INTF_NUM.raw(), 0x3FFF0176);
        assert_eq!(attrs::USB_SERIAL_NUM.raw(), 0xBFFF01A0);
        assert_eq!(attrs::GPIB_PRIMARY_ADDR.raw(), 0x3FFF0172);
    }

    #[test]
    fn typed_access() {
        let v = AttrValue::from(5u32);
        assert_eq!(v.as_u32(attrs::TMO_VALUE).unwrap(), 5);
        let err = v.as_bool(attrs::TERMCHAR_EN).unwrap_err();
        assert_eq!(err.code(), StatusCode::ERROR_NSUP_ATTR_STATE);
        assert_eq!(AttrValue::from("x").to_string(), "x");
    }
}
