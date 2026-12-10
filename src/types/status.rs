//! VISA status codes.

use std::fmt;

/// VISA Status Code.
///
/// Status codes follow the VISA specification:
/// - Positive values (including 0) indicate success or warnings
/// - Negative values indicate errors
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct StatusCode(i32);

impl StatusCode {
    /// Create from raw value.
    pub const fn from_raw(value: i32) -> Self {
        Self(value)
    }

    /// Get the raw value.
    pub const fn raw(&self) -> i32 {
        self.0
    }

    /// Check if this is a success code (>= 0).
    pub const fn is_success(&self) -> bool {
        self.0 >= 0
    }

    /// Check if this is a warning (positive, non-zero).
    pub const fn is_warning(&self) -> bool {
        self.0 > 0
    }

    /// Check if this is an error (negative).
    pub const fn is_error(&self) -> bool {
        self.0 < 0
    }

    /// Get human-readable description.
    pub fn description(&self) -> &'static str {
        match *self {
            // Success codes
            Self::SUCCESS => "Operation completed successfully",
            Self::SUCCESS_EVENT_EN => "Event already enabled for specified mechanism",
            Self::SUCCESS_EVENT_DIS => "Event already disabled for specified mechanism",
            Self::SUCCESS_QUEUE_EMPTY => "Event queue was empty",
            Self::SUCCESS_TERM_CHAR => "Read terminated due to termination character",
            Self::SUCCESS_MAX_CNT => "Read terminated due to count limit",
            Self::SUCCESS_DEV_NPRESENT => "Device not present",
            Self::SUCCESS_TRIG_MAPPED => "Trigger line already mapped",
            Self::SUCCESS_QUEUE_NEMPTY => "Event queue not empty",
            Self::SUCCESS_NCHAIN => "No more handlers on chain",
            Self::SUCCESS_NESTED_SHARED => "Nested shared lock obtained",
            Self::SUCCESS_NESTED_EXCLUSIVE => "Nested exclusive lock obtained",
            Self::SUCCESS_SYNC => "Asynchronous operation completed synchronously",

            // Warning codes
            Self::WARN_QUEUE_OVERFLOW => "Event queue overflow",
            Self::WARN_CONFIG_NLOADED => "Configuration not loaded",
            Self::WARN_NULL_OBJECT => "Null object specified",
            Self::WARN_NSUP_ATTR_STATE => "Attribute state not supported",
            Self::WARN_UNKNOWN_STATUS => "Unknown status code",
            Self::WARN_NSUP_BUF => "Buffer not supported",
            Self::WARN_EXT_FUNC_NIMPL => "Extended function not implemented",

            // Error codes
            Self::ERROR_SYSTEM_ERROR => "Unknown system error",
            Self::ERROR_INV_OBJECT => "Invalid object reference",
            Self::ERROR_RSRC_LOCKED => "Resource is locked",
            Self::ERROR_INV_EXPR => "Invalid expression",
            Self::ERROR_RSRC_NFOUND => "Resource not found",
            Self::ERROR_INV_RSRC_NAME => "Invalid resource name",
            Self::ERROR_INV_ACC_MODE => "Invalid access mode",
            Self::ERROR_TMO => "Timeout expired",
            Self::ERROR_CLOSING_FAILED => "Unable to close resource",
            Self::ERROR_INV_DEGREE => "Invalid degree for operation",
            Self::ERROR_INV_JOB_ID => "Invalid job ID",
            Self::ERROR_NSUP_ATTR => "Attribute not supported",
            Self::ERROR_NSUP_ATTR_STATE => "Attribute state not supported",
            Self::ERROR_ATTR_READONLY => "Attribute is read-only",
            Self::ERROR_INV_LOCK_TYPE => "Invalid lock type",
            Self::ERROR_INV_ACCESS_KEY => "Invalid access key",
            Self::ERROR_INV_EVENT => "Invalid event type",
            Self::ERROR_INV_MECH => "Invalid mechanism",
            Self::ERROR_HNDLR_NINSTALLED => "Handler not installed",
            Self::ERROR_INV_HNDLR_REF => "Invalid handler reference",
            Self::ERROR_INV_CONTEXT => "Invalid context",
            Self::ERROR_QUEUE_OVERFLOW => "Event queue overflow",
            Self::ERROR_NENABLED => "Event not enabled",
            Self::ERROR_ABORT => "Operation aborted",
            Self::ERROR_RAW_WR_PROT_VIOL => "Raw write protocol violation",
            Self::ERROR_RAW_RD_PROT_VIOL => "Raw read protocol violation",
            Self::ERROR_OUTP_PROT_VIOL => "Output protocol violation",
            Self::ERROR_INP_PROT_VIOL => "Input protocol violation",
            Self::ERROR_BERR => "Bus error",
            Self::ERROR_IN_PROGRESS => "Operation already in progress",
            Self::ERROR_INV_SETUP => "Invalid setup",
            Self::ERROR_QUEUE_ERROR => "Queue error",
            Self::ERROR_ALLOC => "Insufficient system resources",
            Self::ERROR_INV_MASK => "Invalid mask",
            Self::ERROR_IO => "I/O error",
            Self::ERROR_INV_FMT => "Invalid format",
            Self::ERROR_NSUP_FMT => "Format not supported",
            Self::ERROR_LINE_IN_USE => "Line in use",
            Self::ERROR_NSUP_MODE => "Mode not supported",
            Self::ERROR_SRQ_NOCCURRED => "SRQ not occurred",
            Self::ERROR_INV_SPACE => "Invalid address space",
            Self::ERROR_INV_OFFSET => "Invalid offset",
            Self::ERROR_INV_WIDTH => "Invalid access width",
            Self::ERROR_NSUP_OFFSET => "Offset not supported",
            Self::ERROR_NSUP_VAR_WIDTH => "Variable width not supported",
            Self::ERROR_WINDOW_NMAPPED => "Window not mapped",
            Self::ERROR_RESP_PENDING => "Response pending",
            Self::ERROR_NLISTENERS => "No listeners",
            Self::ERROR_NCIC => "Not controller-in-charge",
            Self::ERROR_NSYS_CNTLR => "Not system controller",
            Self::ERROR_NSUP_OPER => "Operation not supported",
            Self::ERROR_INTR_PENDING => "Interrupt pending",
            Self::ERROR_ASRL_PARITY => "Serial parity error",
            Self::ERROR_ASRL_FRAMING => "Serial framing error",
            Self::ERROR_ASRL_OVERRUN => "Serial overrun error",
            Self::ERROR_TRIG_NMAPPED => "Trigger not mapped",
            Self::ERROR_NSUP_ALIGN_OFFSET => "Alignment offset not supported",
            Self::ERROR_USER_BUF => "User buffer error",
            Self::ERROR_RSRC_BUSY => "Resource busy",
            Self::ERROR_NSUP_WIDTH => "Width not supported",
            Self::ERROR_INV_PARAMETER => "Invalid parameter",
            Self::ERROR_INV_PROT => "Invalid protocol",
            Self::ERROR_INV_SIZE => "Invalid size",
            Self::ERROR_WINDOW_MAPPED => "Window already mapped",
            Self::ERROR_NIMPL_OPER => "Operation not implemented",
            Self::ERROR_INV_LENGTH => "Invalid length",
            Self::ERROR_INV_MODE => "Invalid mode",
            Self::ERROR_SESN_NLOCKED => "Session not locked",
            Self::ERROR_MEM_NSHARED => "Memory not shared",
            Self::ERROR_LIBRARY_NFOUND => "Library not found",
            Self::ERROR_NSUP_INTR => "Interrupt not supported",
            Self::ERROR_INV_LINE => "Invalid line",
            Self::ERROR_FILE_ACCESS => "File access error",
            Self::ERROR_FILE_IO => "File I/O error",
            Self::ERROR_NSUP_LINE => "Line not supported",
            Self::ERROR_NSUP_MECH => "Mechanism not supported",
            Self::ERROR_INTF_NUM_NCONFIG => "Interface number not configured",
            Self::ERROR_CONN_LOST => "Connection lost",
            Self::ERROR_MACHINE_NAVAIL => "Machine not available",
            Self::ERROR_NPERMISSION => "No permission",

            _ => "Unknown error",
        }
    }
}

impl fmt::Debug for StatusCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_error() {
            write!(
                f,
                "StatusCode(0x{:08X}, {})",
                self.0 as u32,
                self.description()
            )
        } else {
            write!(f, "StatusCode(0x{:08X}, {})", self.0, self.description())
        }
    }
}

impl fmt::Display for StatusCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.description())
    }
}

// Define all status code constants
impl StatusCode {
    // ========== Success codes ==========
    /// Operation completed successfully.
    pub const SUCCESS: Self = Self(0);
    /// Event already enabled for specified mechanism.
    pub const SUCCESS_EVENT_EN: Self = Self(0x3FFF0002_u32 as i32);
    /// Event already disabled for specified mechanism.
    pub const SUCCESS_EVENT_DIS: Self = Self(0x3FFF0003_u32 as i32);
    /// Event queue was empty.
    pub const SUCCESS_QUEUE_EMPTY: Self = Self(0x3FFF0004_u32 as i32);
    /// Read terminated due to termination character.
    pub const SUCCESS_TERM_CHAR: Self = Self(0x3FFF0005_u32 as i32);
    /// Read terminated due to count limit.
    pub const SUCCESS_MAX_CNT: Self = Self(0x3FFF0006_u32 as i32);
    /// Device not present.
    pub const SUCCESS_DEV_NPRESENT: Self = Self(0x3FFF007D_u32 as i32);
    /// Trigger line already mapped.
    pub const SUCCESS_TRIG_MAPPED: Self = Self(0x3FFF007E_u32 as i32);
    /// Event queue not empty.
    pub const SUCCESS_QUEUE_NEMPTY: Self = Self(0x3FFF0080_u32 as i32);
    /// No more handlers on chain.
    pub const SUCCESS_NCHAIN: Self = Self(0x3FFF0098_u32 as i32);
    /// Nested shared lock obtained.
    pub const SUCCESS_NESTED_SHARED: Self = Self(0x3FFF0099_u32 as i32);
    /// Nested exclusive lock obtained.
    pub const SUCCESS_NESTED_EXCLUSIVE: Self = Self(0x3FFF009A_u32 as i32);
    /// Asynchronous operation completed synchronously.
    pub const SUCCESS_SYNC: Self = Self(0x3FFF009B_u32 as i32);

    // ========== Warning codes ==========
    /// Event queue overflow.
    pub const WARN_QUEUE_OVERFLOW: Self = Self(0x3FFF000C_u32 as i32);
    /// Configuration not loaded.
    pub const WARN_CONFIG_NLOADED: Self = Self(0x3FFF0077_u32 as i32);
    /// Null object specified.
    pub const WARN_NULL_OBJECT: Self = Self(0x3FFF0082_u32 as i32);
    /// Attribute state not supported.
    pub const WARN_NSUP_ATTR_STATE: Self = Self(0x3FFF0084_u32 as i32);
    /// Unknown status code.
    pub const WARN_UNKNOWN_STATUS: Self = Self(0x3FFF0085_u32 as i32);
    /// Buffer not supported.
    pub const WARN_NSUP_BUF: Self = Self(0x3FFF0088_u32 as i32);
    /// Extended function not implemented.
    pub const WARN_EXT_FUNC_NIMPL: Self = Self(0x3FFF00A9_u32 as i32);

    // ========== Error codes ==========
    /// Unknown system error.
    pub const ERROR_SYSTEM_ERROR: Self = Self(0xBFFF0000_u32 as i32);
    /// Invalid object reference.
    pub const ERROR_INV_OBJECT: Self = Self(0xBFFF000E_u32 as i32);
    /// Resource is locked.
    pub const ERROR_RSRC_LOCKED: Self = Self(0xBFFF000F_u32 as i32);
    /// Invalid expression.
    pub const ERROR_INV_EXPR: Self = Self(0xBFFF0010_u32 as i32);
    /// Resource not found.
    pub const ERROR_RSRC_NFOUND: Self = Self(0xBFFF0011_u32 as i32);
    /// Invalid resource name.
    pub const ERROR_INV_RSRC_NAME: Self = Self(0xBFFF0012_u32 as i32);
    /// Invalid access mode.
    pub const ERROR_INV_ACC_MODE: Self = Self(0xBFFF0013_u32 as i32);
    /// Timeout expired.
    pub const ERROR_TMO: Self = Self(0xBFFF0015_u32 as i32);
    /// Unable to close resource.
    pub const ERROR_CLOSING_FAILED: Self = Self(0xBFFF0016_u32 as i32);
    /// Invalid degree for operation.
    pub const ERROR_INV_DEGREE: Self = Self(0xBFFF001B_u32 as i32);
    /// Invalid job ID.
    pub const ERROR_INV_JOB_ID: Self = Self(0xBFFF001C_u32 as i32);
    /// Attribute not supported.
    pub const ERROR_NSUP_ATTR: Self = Self(0xBFFF001D_u32 as i32);
    /// Attribute state not supported.
    pub const ERROR_NSUP_ATTR_STATE: Self = Self(0xBFFF001E_u32 as i32);
    /// Attribute is read-only.
    pub const ERROR_ATTR_READONLY: Self = Self(0xBFFF001F_u32 as i32);
    /// Invalid lock type.
    pub const ERROR_INV_LOCK_TYPE: Self = Self(0xBFFF0020_u32 as i32);
    /// Invalid access key.
    pub const ERROR_INV_ACCESS_KEY: Self = Self(0xBFFF0021_u32 as i32);
    /// Invalid event type.
    pub const ERROR_INV_EVENT: Self = Self(0xBFFF0026_u32 as i32);
    /// Invalid mechanism.
    pub const ERROR_INV_MECH: Self = Self(0xBFFF0027_u32 as i32);
    /// Handler not installed.
    pub const ERROR_HNDLR_NINSTALLED: Self = Self(0xBFFF0028_u32 as i32);
    /// Invalid handler reference.
    pub const ERROR_INV_HNDLR_REF: Self = Self(0xBFFF0029_u32 as i32);
    /// Invalid context.
    pub const ERROR_INV_CONTEXT: Self = Self(0xBFFF002A_u32 as i32);
    /// Event queue overflow.
    pub const ERROR_QUEUE_OVERFLOW: Self = Self(0xBFFF002D_u32 as i32);
    /// Event not enabled.
    pub const ERROR_NENABLED: Self = Self(0xBFFF002F_u32 as i32);
    /// Operation aborted.
    pub const ERROR_ABORT: Self = Self(0xBFFF0030_u32 as i32);
    /// Raw write protocol violation.
    pub const ERROR_RAW_WR_PROT_VIOL: Self = Self(0xBFFF0034_u32 as i32);
    /// Raw read protocol violation.
    pub const ERROR_RAW_RD_PROT_VIOL: Self = Self(0xBFFF0035_u32 as i32);
    /// Output protocol violation.
    pub const ERROR_OUTP_PROT_VIOL: Self = Self(0xBFFF0036_u32 as i32);
    /// Input protocol violation.
    pub const ERROR_INP_PROT_VIOL: Self = Self(0xBFFF0037_u32 as i32);
    /// Bus error.
    pub const ERROR_BERR: Self = Self(0xBFFF0038_u32 as i32);
    /// Operation already in progress.
    pub const ERROR_IN_PROGRESS: Self = Self(0xBFFF0039_u32 as i32);
    /// Invalid setup.
    pub const ERROR_INV_SETUP: Self = Self(0xBFFF003A_u32 as i32);
    /// Queue error.
    pub const ERROR_QUEUE_ERROR: Self = Self(0xBFFF003B_u32 as i32);
    /// Insufficient system resources.
    pub const ERROR_ALLOC: Self = Self(0xBFFF003C_u32 as i32);
    /// Invalid mask.
    pub const ERROR_INV_MASK: Self = Self(0xBFFF003D_u32 as i32);
    /// I/O error.
    pub const ERROR_IO: Self = Self(0xBFFF003E_u32 as i32);
    /// Invalid format.
    pub const ERROR_INV_FMT: Self = Self(0xBFFF003F_u32 as i32);
    /// Format not supported.
    pub const ERROR_NSUP_FMT: Self = Self(0xBFFF0041_u32 as i32);
    /// Line in use.
    pub const ERROR_LINE_IN_USE: Self = Self(0xBFFF0042_u32 as i32);
    /// Mode not supported.
    pub const ERROR_NSUP_MODE: Self = Self(0xBFFF0046_u32 as i32);
    /// SRQ not occurred.
    pub const ERROR_SRQ_NOCCURRED: Self = Self(0xBFFF004A_u32 as i32);
    /// Invalid address space.
    pub const ERROR_INV_SPACE: Self = Self(0xBFFF004E_u32 as i32);
    /// Invalid offset.
    pub const ERROR_INV_OFFSET: Self = Self(0xBFFF0051_u32 as i32);
    /// Invalid access width.
    pub const ERROR_INV_WIDTH: Self = Self(0xBFFF0052_u32 as i32);
    /// Offset not supported.
    pub const ERROR_NSUP_OFFSET: Self = Self(0xBFFF0054_u32 as i32);
    /// Variable width not supported.
    pub const ERROR_NSUP_VAR_WIDTH: Self = Self(0xBFFF0055_u32 as i32);
    /// Window not mapped.
    pub const ERROR_WINDOW_NMAPPED: Self = Self(0xBFFF0057_u32 as i32);
    /// Response pending.
    pub const ERROR_RESP_PENDING: Self = Self(0xBFFF0059_u32 as i32);
    /// No listeners.
    pub const ERROR_NLISTENERS: Self = Self(0xBFFF005F_u32 as i32);
    /// Not controller-in-charge.
    pub const ERROR_NCIC: Self = Self(0xBFFF0060_u32 as i32);
    /// Not system controller.
    pub const ERROR_NSYS_CNTLR: Self = Self(0xBFFF0061_u32 as i32);
    /// Operation not supported.
    pub const ERROR_NSUP_OPER: Self = Self(0xBFFF0067_u32 as i32);
    /// Interrupt pending.
    pub const ERROR_INTR_PENDING: Self = Self(0xBFFF0068_u32 as i32);
    /// Serial parity error.
    pub const ERROR_ASRL_PARITY: Self = Self(0xBFFF006A_u32 as i32);
    /// Serial framing error.
    pub const ERROR_ASRL_FRAMING: Self = Self(0xBFFF006B_u32 as i32);
    /// Serial overrun error.
    pub const ERROR_ASRL_OVERRUN: Self = Self(0xBFFF006C_u32 as i32);
    /// Trigger not mapped.
    pub const ERROR_TRIG_NMAPPED: Self = Self(0xBFFF006E_u32 as i32);
    /// Alignment offset not supported.
    pub const ERROR_NSUP_ALIGN_OFFSET: Self = Self(0xBFFF0070_u32 as i32);
    /// User buffer error.
    pub const ERROR_USER_BUF: Self = Self(0xBFFF0071_u32 as i32);
    /// Resource busy.
    pub const ERROR_RSRC_BUSY: Self = Self(0xBFFF0072_u32 as i32);
    /// Width not supported.
    pub const ERROR_NSUP_WIDTH: Self = Self(0xBFFF0076_u32 as i32);
    /// Invalid parameter.
    pub const ERROR_INV_PARAMETER: Self = Self(0xBFFF0078_u32 as i32);
    /// Invalid protocol.
    pub const ERROR_INV_PROT: Self = Self(0xBFFF0079_u32 as i32);
    /// Invalid size.
    pub const ERROR_INV_SIZE: Self = Self(0xBFFF007B_u32 as i32);
    /// Window already mapped.
    pub const ERROR_WINDOW_MAPPED: Self = Self(0xBFFF0080_u32 as i32);
    /// Operation not implemented.
    pub const ERROR_NIMPL_OPER: Self = Self(0xBFFF0081_u32 as i32);
    /// Invalid length.
    pub const ERROR_INV_LENGTH: Self = Self(0xBFFF0083_u32 as i32);
    /// Invalid mode.
    pub const ERROR_INV_MODE: Self = Self(0xBFFF0091_u32 as i32);
    /// Session not locked.
    pub const ERROR_SESN_NLOCKED: Self = Self(0xBFFF009C_u32 as i32);
    /// Memory not shared.
    pub const ERROR_MEM_NSHARED: Self = Self(0xBFFF009D_u32 as i32);
    /// Library not found.
    pub const ERROR_LIBRARY_NFOUND: Self = Self(0xBFFF009E_u32 as i32);
    /// Interrupt not supported.
    pub const ERROR_NSUP_INTR: Self = Self(0xBFFF009F_u32 as i32);
    /// Invalid line.
    pub const ERROR_INV_LINE: Self = Self(0xBFFF00A0_u32 as i32);
    /// File access error.
    pub const ERROR_FILE_ACCESS: Self = Self(0xBFFF00A1_u32 as i32);
    /// File I/O error.
    pub const ERROR_FILE_IO: Self = Self(0xBFFF00A2_u32 as i32);
    /// Line not supported.
    pub const ERROR_NSUP_LINE: Self = Self(0xBFFF00A3_u32 as i32);
    /// Mechanism not supported.
    pub const ERROR_NSUP_MECH: Self = Self(0xBFFF00A4_u32 as i32);
    /// Interface number not configured.
    pub const ERROR_INTF_NUM_NCONFIG: Self = Self(0xBFFF00A5_u32 as i32);
    /// Connection lost.
    pub const ERROR_CONN_LOST: Self = Self(0xBFFF00A6_u32 as i32);
    /// Machine not available.
    pub const ERROR_MACHINE_NAVAIL: Self = Self(0xBFFF00A7_u32 as i32);
    /// No permission.
    pub const ERROR_NPERMISSION: Self = Self(0xBFFF00A8_u32 as i32);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_success_codes() {
        assert!(StatusCode::SUCCESS.is_success());
        assert!(!StatusCode::SUCCESS.is_warning());
        assert!(!StatusCode::SUCCESS.is_error());
    }

    #[test]
    fn test_warning_codes() {
        assert!(StatusCode::WARN_QUEUE_OVERFLOW.is_success());
        assert!(StatusCode::WARN_QUEUE_OVERFLOW.is_warning());
        assert!(!StatusCode::WARN_QUEUE_OVERFLOW.is_error());
    }

    #[test]
    fn test_error_codes() {
        assert!(!StatusCode::ERROR_TMO.is_success());
        assert!(!StatusCode::ERROR_TMO.is_warning());
        assert!(StatusCode::ERROR_TMO.is_error());
    }
}
