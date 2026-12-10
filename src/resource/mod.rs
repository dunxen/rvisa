//! Resource string parsing and resource address types.
//!
//! This module provides parsing of VISA resource strings and types
//! for representing resource addresses.

pub mod parser;
pub mod pattern;
pub mod types;

pub use parser::parse_resource_string;
pub use pattern::VisaPattern;
pub use types::*;
