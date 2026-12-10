//! rvisa - A pure Rust implementation of the VISA specification.
//!
//! This library provides a Rust-native interface for communicating with
//! test and measurement instruments using the VISA (Virtual Instrument
//! Software Architecture) standard.
//!
//! # Features
//!
//! - **Async-first design** using Tokio
//! - **USB TMC support** via the `usb` feature (enabled by default)
//! - **TCP/IP support** via the `tcpip` feature (enabled by default)
//! - **Pure Rust** - no dependency on NI-VISA or similar C libraries
//!
//! # Quick Start
//!
//! ```rust,no_run
//! use rvisa::prelude::*;
//!
//! #[tokio::main]
//! async fn main() -> rvisa::Result<()> {
//!     // Open the default resource manager
//!     let rm = DefaultRM::open().await?;
//!
//!     // Find all USB instruments
//!     let mut finder = rm.find_resources("USB?*::INSTR").await?;
//!     while let Some(rsrc) = finder.next().await {
//!         println!("Found: {}", rsrc.to_resource_string());
//!     }
//!
//!     // Open a specific instrument
//!     let instr = rm.open_resource("USB0::0x1234::0x5678::SN::INSTR").await?;
//!
//!     // Query device identification
//!     let idn = instr.query("*IDN?").await?;
//!     println!("Device: {}", idn);
//!
//!     Ok(())
//! }
//! ```

#![warn(missing_docs)]
#![warn(rust_2018_idioms)]

pub mod error;
pub mod ieee488;
pub mod resource;
pub mod types;

#[cfg(feature = "usb")]
pub mod usbtmc;

#[cfg(feature = "tcpip")]
pub mod discovery;
#[cfg(feature = "tcpip")]
pub mod hislip;
#[cfg(feature = "tcpip")]
pub mod vxi11;

pub mod attribute;
pub mod interface;
pub mod rm;
pub mod session;

// Re-export commonly used items
pub use error::{Error, Result};
pub use resource::types::{InterfaceType, ResourceAddress, ResourceClass};
pub use rm::{DefaultRM, OpenOptions};
pub use session::Session;
pub use types::{StatusCode, ViAccessMode, ViSession};

pub mod prelude {
    //! The rvisa prelude.
    //!
    //! Re-exports the most commonly used types and traits:
    //!
    //! ```rust
    //! use rvisa::prelude::*;
    //! ```

    pub use crate::attribute::Timeout;
    pub use crate::error::{Error, Result};
    pub use crate::interface::{ReadOutcome, ReadStatus};
    pub use crate::resource::types::{InterfaceType, ResourceAddress, ResourceClass};
    pub use crate::rm::{DefaultRM, OpenOptions};
    pub use crate::session::Session;
    pub use crate::types::{StatusCode, ViAccessMode, ViSession};
}
