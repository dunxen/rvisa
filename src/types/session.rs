//! Session and object handle types.

use std::fmt;

/// VISA session handle.
///
/// This is an opaque handle that identifies an open session to a resource
/// or to the resource manager itself.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct ViSession(pub(crate) u32);

impl ViSession {
    /// Create a new session handle from a raw value.
    pub const fn from_raw(value: u32) -> Self {
        Self(value)
    }

    /// Get the raw value of this session handle.
    pub const fn raw(&self) -> u32 {
        self.0
    }

    /// Check if this is a null/invalid session.
    pub const fn is_null(&self) -> bool {
        self.0 == 0
    }
}

impl fmt::Debug for ViSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ViSession(0x{:08X})", self.0)
    }
}

impl fmt::Display for ViSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "0x{:08X}", self.0)
    }
}

/// Null session constant.
pub const VI_NULL: ViSession = ViSession(0);

/// VISA object handle (alias for session).
pub type ViObject = ViSession;

/// VISA find list handle for resource enumeration.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct ViFindList(pub(crate) u32);

impl ViFindList {
    /// Create a new find list handle from a raw value.
    pub const fn from_raw(value: u32) -> Self {
        Self(value)
    }

    /// Get the raw value of this find list handle.
    pub const fn raw(&self) -> u32 {
        self.0
    }
}

impl fmt::Debug for ViFindList {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ViFindList(0x{:08X})", self.0)
    }
}

/// Event handle.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct ViEvent(pub(crate) u32);

impl ViEvent {
    /// Create a new event handle from a raw value.
    pub const fn from_raw(value: u32) -> Self {
        Self(value)
    }

    /// Get the raw value of this event handle.
    pub const fn raw(&self) -> u32 {
        self.0
    }
}

impl fmt::Debug for ViEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ViEvent(0x{:08X})", self.0)
    }
}

/// Event type identifier.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct ViEventType(pub(crate) u32);

impl ViEventType {
    /// Create a new event type from a raw value.
    pub const fn from_raw(value: u32) -> Self {
        Self(value)
    }

    /// Get the raw value of this event type.
    pub const fn raw(&self) -> u32 {
        self.0
    }
}

impl fmt::Debug for ViEventType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ViEventType(0x{:08X})", self.0)
    }
}

// Event type constants
impl ViEventType {
    /// Service request event.
    pub const SERVICE_REQ: Self = Self(0x3FFF200B);
    /// I/O completion event.
    pub const IO_COMPLETION: Self = Self(0x3FFF2009);
    /// Trigger event.
    pub const TRIG: Self = Self(0xBFFF200A);
    /// Clear event.
    pub const CLEAR: Self = Self(0x3FFF200D);
    /// Exception event.
    pub const EXCEPTION: Self = Self(0xBFFF200E);
    /// GPIB CIC event.
    pub const GPIB_CIC: Self = Self(0x3FFF2012);
    /// GPIB talk event.
    pub const GPIB_TALK: Self = Self(0x3FFF2013);
    /// GPIB listen event.
    pub const GPIB_LISTEN: Self = Self(0x3FFF2014);
    /// USB interrupt event.
    pub const USB_INTR: Self = Self(0x3FFF2037);
    /// TCP/IP connect event.
    pub const TCPIP_CONNECT: Self = Self(0x3FFF2036);
}

/// Attribute identifier.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct ViAttr(pub(crate) u32);

impl ViAttr {
    /// Create a new attribute from a raw value.
    pub const fn from_raw(value: u32) -> Self {
        Self(value)
    }

    /// Get the raw value of this attribute.
    pub const fn raw(&self) -> u32 {
        self.0
    }
}

impl fmt::Debug for ViAttr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ViAttr(0x{:08X})", self.0)
    }
}
