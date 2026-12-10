//! Error types and result alias for rvisa operations.

use std::fmt;

use crate::types::StatusCode;

/// Main error type for rvisa operations.
///
/// This error type wraps a VISA status code along with optional context
/// and source error information for debugging.
#[derive(Debug)]
pub struct Error {
    /// The VISA status code
    code: StatusCode,
    /// Optional additional context
    context: Option<String>,
    /// Source error if wrapping another error
    source: Option<Box<dyn std::error::Error + Send + Sync>>,
}

impl Error {
    /// Create a new error from a status code.
    pub fn new(code: StatusCode) -> Self {
        Self {
            code,
            context: None,
            source: None,
        }
    }

    /// Add context to the error.
    pub fn with_context(mut self, context: impl Into<String>) -> Self {
        self.context = Some(context.into());
        self
    }

    /// Wrap a source error.
    pub fn with_source(mut self, source: impl std::error::Error + Send + Sync + 'static) -> Self {
        self.source = Some(Box::new(source));
        self
    }

    /// Get the VISA status code.
    pub fn code(&self) -> StatusCode {
        self.code
    }

    /// Check if this is a success/warning (non-negative status).
    pub fn is_success(&self) -> bool {
        self.code.is_success()
    }

    /// Check if this is a warning.
    pub fn is_warning(&self) -> bool {
        self.code.is_warning()
    }

    /// Get the context message, if any.
    pub fn context(&self) -> Option<&str> {
        self.context.as_deref()
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "VISA error {}: {}",
            self.code.raw(),
            self.code.description()
        )?;
        if let Some(ref ctx) = self.context {
            write!(f, " ({})", ctx)?;
        }
        Ok(())
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source
            .as_ref()
            .map(|s| s.as_ref() as &(dyn std::error::Error + 'static))
    }
}

/// Result type alias for rvisa operations.
pub type Result<T> = std::result::Result<T, Error>;

// Conversion from std::io::Error
impl From<std::io::Error> for Error {
    fn from(err: std::io::Error) -> Self {
        use std::io::ErrorKind;
        let code = match err.kind() {
            ErrorKind::TimedOut => StatusCode::ERROR_TMO,
            ErrorKind::NotFound => StatusCode::ERROR_RSRC_NFOUND,
            ErrorKind::PermissionDenied => StatusCode::ERROR_NPERMISSION,
            ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted => {
                StatusCode::ERROR_CONN_LOST
            }
            ErrorKind::WouldBlock => StatusCode::ERROR_IN_PROGRESS,
            _ => StatusCode::ERROR_IO,
        };
        Error::new(code).with_source(err)
    }
}

// Conversion from nusb errors (opening devices, claiming interfaces, ...).
#[cfg(feature = "usb")]
impl From<nusb::Error> for Error {
    fn from(err: nusb::Error) -> Self {
        use nusb::ErrorKind;
        let code = match err.kind() {
            ErrorKind::Disconnected => StatusCode::ERROR_CONN_LOST,
            ErrorKind::Busy => StatusCode::ERROR_RSRC_BUSY,
            ErrorKind::PermissionDenied => StatusCode::ERROR_NPERMISSION,
            ErrorKind::NotFound => StatusCode::ERROR_RSRC_NFOUND,
            ErrorKind::Unsupported => StatusCode::ERROR_NSUP_OPER,
            _ => StatusCode::ERROR_IO,
        };
        Error::new(code)
            .with_context(format!("USB error: {err}"))
            .with_source(err)
    }
}

// Conversion from nusb transfer errors
#[cfg(feature = "usb")]
impl From<nusb::transfer::TransferError> for Error {
    fn from(err: nusb::transfer::TransferError) -> Self {
        use nusb::transfer::TransferError;
        let code = match err {
            TransferError::Cancelled => StatusCode::ERROR_ABORT,
            TransferError::Disconnected => StatusCode::ERROR_CONN_LOST,
            TransferError::InvalidArgument => StatusCode::ERROR_INV_PARAMETER,
            TransferError::Stall | TransferError::Fault | TransferError::Unknown(_) => {
                StatusCode::ERROR_IO
            }
        };
        Error::new(code).with_context(format!("USB transfer error: {}", err))
    }
}

// Conversion from nusb active configuration error
#[cfg(feature = "usb")]
impl From<nusb::ActiveConfigurationError> for Error {
    fn from(err: nusb::ActiveConfigurationError) -> Self {
        Error::new(StatusCode::ERROR_RSRC_NFOUND)
            .with_context(format!("USB configuration error: {}", err))
    }
}
