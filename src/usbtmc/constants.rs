//! USB TMC protocol constants.

/// USB class code for application-specific.
pub const USB_CLASS_APPLICATION_SPECIFIC: u8 = 0xFE;

/// USBTMC subclass code.
pub const USBTMC_SUBCLASS: u8 = 0x03;

/// USBTMC protocol (no subclass).
pub const USBTMC_PROTOCOL: u8 = 0x00;

/// USB488 protocol.
pub const USB488_PROTOCOL: u8 = 0x01;

/// USBTMC message IDs.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MsgId {
    /// Device-dependent message out (host to device).
    DevDepMsgOut = 1,
    /// Request device-dependent message in / Device-dependent message in response.
    DevDepMsgIn = 2,
    /// Vendor-specific message out.
    VendorSpecificOut = 126,
    /// Request vendor-specific message in.
    RequestVendorSpecificIn = 127,
    /// USB488 trigger message.
    Trigger = 128,
}

/// USBTMC control request codes (bRequest values).
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlRequest {
    /// Initiate abort of bulk-out.
    InitiateAbortBulkOut = 1,
    /// Check abort bulk-out status.
    CheckAbortBulkOutStatus = 2,
    /// Initiate abort of bulk-in.
    InitiateAbortBulkIn = 3,
    /// Check abort bulk-in status.
    CheckAbortBulkInStatus = 4,
    /// Initiate clear.
    InitiateClear = 5,
    /// Check clear status.
    CheckClearStatus = 6,
    /// Get capabilities.
    GetCapabilities = 7,
    /// Indicator pulse.
    IndicatorPulse = 64,
    /// USB488: Read status byte.
    ReadStatusByte = 128,
    /// USB488: REN control.
    RenControl = 160,
    /// USB488: Go to local.
    GoToLocal = 161,
    /// USB488: Local lockout.
    LocalLockout = 162,
}

/// USBTMC status codes returned in control responses.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TmcStatus {
    /// Success.
    Success = 0x01,
    /// Pending.
    Pending = 0x02,
    /// Interrupt-in busy.
    InterruptInBusy = 0x20,
    /// Failed.
    Failed = 0x80,
    /// Transfer not in progress.
    TransferNotInProgress = 0x81,
    /// Split not in progress.
    SplitNotInProgress = 0x82,
    /// Split in progress.
    SplitInProgress = 0x83,
}
