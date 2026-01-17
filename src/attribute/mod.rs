//! Type-safe VISA attribute system.
//!
//! This module provides type-safe access to VISA attributes.

use std::time::Duration;

use crate::types::ViAttr;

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

/// Common VISA attribute identifiers.
pub mod attrs {
    use super::*;

    /// Timeout value (VI_ATTR_TMO_VALUE).
    pub const TMO_VALUE: ViAttr = ViAttr::from_raw(0x3FFF001A);

    /// Termination character (VI_ATTR_TERMCHAR).
    pub const TERMCHAR: ViAttr = ViAttr::from_raw(0x3FFF0018);

    /// Termination character enable (VI_ATTR_TERMCHAR_EN).
    pub const TERMCHAR_EN: ViAttr = ViAttr::from_raw(0x3FFF0038);

    /// Send END indicator (VI_ATTR_SEND_END_EN).
    pub const SEND_END_EN: ViAttr = ViAttr::from_raw(0x3FFF0016);

    /// Resource name (VI_ATTR_RSRC_NAME).
    pub const RSRC_NAME: ViAttr = ViAttr::from_raw(0xBFFF0002);

    /// Interface type (VI_ATTR_INTF_TYPE).
    pub const INTF_TYPE: ViAttr = ViAttr::from_raw(0x3FFF0171);

    /// Interface number (VI_ATTR_INTF_NUM).
    pub const INTF_NUM: ViAttr = ViAttr::from_raw(0x3FFF0172);

    /// Manufacturer name (VI_ATTR_MANF_NAME).
    pub const MANF_NAME: ViAttr = ViAttr::from_raw(0xBFFF0072);

    /// Model name (VI_ATTR_MODEL_NAME).
    pub const MODEL_NAME: ViAttr = ViAttr::from_raw(0xBFFF0077);

    /// USB serial number (VI_ATTR_USB_SERIAL_NUM).
    pub const USB_SERIAL_NUM: ViAttr = ViAttr::from_raw(0xBFFF00A0);

    /// USB interface number (VI_ATTR_USB_INTFC_NUM).
    pub const USB_INTFC_NUM: ViAttr = ViAttr::from_raw(0x3FFF01A1);

    /// USB protocol (VI_ATTR_USB_PROTOCOL).
    pub const USB_PROTOCOL: ViAttr = ViAttr::from_raw(0x3FFF01A7);

    /// 488.2 compliant (VI_ATTR_4882_COMPLIANT).
    pub const IS_4882_COMPLIANT: ViAttr = ViAttr::from_raw(0x3FFF019F);
}
