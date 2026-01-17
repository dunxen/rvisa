//! Primitive type aliases matching the VISA specification.

/// Unsigned 8-bit integer.
pub type ViUInt8 = u8;

/// Signed 8-bit integer.
pub type ViInt8 = i8;

/// Unsigned 16-bit integer.
pub type ViUInt16 = u16;

/// Signed 16-bit integer.
pub type ViInt16 = i16;

/// Unsigned 32-bit integer.
pub type ViUInt32 = u32;

/// Signed 32-bit integer.
pub type ViInt32 = i32;

/// Unsigned 64-bit integer.
pub type ViUInt64 = u64;

/// Signed 64-bit integer.
pub type ViInt64 = i64;

/// Boolean type (VI_TRUE = 1, VI_FALSE = 0).
pub type ViBool = ViUInt16;

/// Boolean true value.
pub const VI_TRUE: ViBool = 1;

/// Boolean false value.
pub const VI_FALSE: ViBool = 0;

/// Access mode for opening resources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u32)]
pub enum ViAccessMode {
    /// No lock requested.
    #[default]
    NoLock = 0,
    /// Exclusive lock.
    ExclusiveLock = 1,
    /// Shared lock.
    SharedLock = 2,
    /// Load configuration.
    LoadConfig = 4,
}

/// Lock type for viLock operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum ViLockType {
    /// No lock.
    None = 0,
    /// Exclusive lock.
    Exclusive = 1,
    /// Shared lock.
    Shared = 2,
}

/// Timeout values.
pub mod timeout {
    use super::ViUInt32;

    /// Immediate timeout (no wait).
    pub const VI_TMO_IMMEDIATE: ViUInt32 = 0;

    /// Infinite timeout.
    pub const VI_TMO_INFINITE: ViUInt32 = 0xFFFFFFFF;
}
