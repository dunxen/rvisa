//! USB TMC specific error types.

use thiserror::Error;

use crate::error::Error;
use crate::types::StatusCode;

/// USB TMC specific errors.
#[derive(Debug, Error)]
pub enum TmcError {
    /// No USBTMC interface found on device.
    #[error("no USBTMC interface found on device")]
    NoTmcInterface,

    /// Missing bulk-out endpoint.
    #[error("missing bulk-out endpoint")]
    MissingBulkOutEndpoint,

    /// Missing bulk-in endpoint.
    #[error("missing bulk-in endpoint")]
    MissingBulkInEndpoint,

    /// Device clear failed.
    #[error("device clear failed")]
    ClearFailed,

    /// Abort failed.
    #[error("abort operation failed")]
    AbortFailed,

    /// Invalid response from device.
    #[error("invalid response from device")]
    InvalidResponse,

    /// bTag mismatch.
    #[error("bTag mismatch: expected {expected}, got {received}")]
    BTagMismatch {
        /// Expected bTag value.
        expected: u8,
        /// Received bTag value.
        received: u8,
    },

    /// Transfer timeout.
    #[error("transfer timeout")]
    Timeout,
}

impl From<TmcError> for Error {
    fn from(err: TmcError) -> Self {
        let code = match &err {
            TmcError::NoTmcInterface => StatusCode::ERROR_RSRC_NFOUND,
            TmcError::MissingBulkOutEndpoint | TmcError::MissingBulkInEndpoint => {
                StatusCode::ERROR_RSRC_NFOUND
            }
            TmcError::ClearFailed | TmcError::AbortFailed => StatusCode::ERROR_ABORT,
            TmcError::InvalidResponse | TmcError::BTagMismatch { .. } => StatusCode::ERROR_IO,
            TmcError::Timeout => StatusCode::ERROR_TMO,
        };

        Error::new(code).with_context(err.to_string())
    }
}
