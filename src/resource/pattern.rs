//! VISA pattern matching for viFindRsrc.

use regex::Regex;
use crate::error::{Error, Result};
use crate::types::StatusCode;

/// Compiled VISA pattern for matching resource strings.
#[derive(Debug, Clone)]
pub struct VisaPattern {
    /// The original pattern string.
    original: String,
    /// Compiled regex for matching.
    regex: Regex,
}

impl VisaPattern {
    /// Compile a VISA pattern expression.
    ///
    /// # VISA Pattern Syntax
    ///
    /// - `?` matches any single character
    /// - `*` after `?` makes `?*` match any characters (0 or more)
    /// - `[list]` matches any character in list
    /// - `[^list]` matches any character NOT in list
    ///
    /// # Examples
    ///
    /// ```
    /// use rvisa::resource::VisaPattern;
    ///
    /// let pattern = VisaPattern::compile("USB?*INSTR").unwrap();
    /// assert!(pattern.matches("USB0::0x1234::0x5678::SN::INSTR"));
    /// assert!(!pattern.matches("GPIB0::22::INSTR"));
    /// ```
    pub fn compile(pattern: &str) -> Result<Self> {
        let regex_str = Self::visa_to_regex(pattern)?;
        let regex = Regex::new(&format!("(?i)^{}$", regex_str))
            .map_err(|e| Error::new(StatusCode::ERROR_INV_EXPR)
                .with_context(format!("invalid pattern: {}", e)))?;

        Ok(Self {
            original: pattern.to_string(),
            regex,
        })
    }

    /// Convert VISA pattern syntax to regex.
    fn visa_to_regex(pattern: &str) -> Result<String> {
        let mut result = String::with_capacity(pattern.len() * 2);
        let mut chars = pattern.chars().peekable();

        while let Some(c) = chars.next() {
            match c {
                // Escape character
                '\\' => {
                    if let Some(next) = chars.next() {
                        result.push_str(&regex::escape(&next.to_string()));
                    }
                }
                // ? matches any single character
                '?' => {
                    result.push('.');
                }
                // * matches zero or more of preceding
                '*' => {
                    if result.ends_with('.') {
                        result.push('*');
                    } else {
                        result.push_str(".*");
                    }
                }
                // + matches one or more of preceding
                '+' => {
                    if result.ends_with('.') {
                        result.push('+');
                    } else {
                        result.push_str(".+");
                    }
                }
                // Character class
                '[' => {
                    result.push('[');
                    let mut found_close = false;
                    // Check for negation
                    if chars.peek() == Some(&'^') {
                        result.push(chars.next().unwrap());
                    }
                    // Copy until closing bracket
                    for inner in chars.by_ref() {
                        if inner == ']' {
                            result.push(']');
                            found_close = true;
                            break;
                        }
                        if inner == '-' || inner.is_ascii_alphanumeric() {
                            result.push(inner);
                        } else {
                            result.push('\\');
                            result.push(inner);
                        }
                    }
                    if !found_close {
                        return Err(Error::new(StatusCode::ERROR_INV_EXPR)
                            .with_context("unmatched bracket in pattern"));
                    }
                }
                // OR operator
                '|' => {
                    result.push('|');
                }
                // Grouping
                '(' => result.push('('),
                ')' => result.push(')'),
                // The :: separator
                ':' => {
                    result.push(':');
                }
                // All other characters - escape if needed
                _ => {
                    result.push_str(&regex::escape(&c.to_string()));
                }
            }
        }

        Ok(result)
    }

    /// Test if a resource string matches this pattern.
    pub fn matches(&self, resource_string: &str) -> bool {
        self.regex.is_match(resource_string)
    }

    /// Get the original pattern string.
    pub fn original(&self) -> &str {
        &self.original
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pattern_any_instr() {
        let pattern = VisaPattern::compile("?*::INSTR").unwrap();
        assert!(pattern.matches("USB0::0x1234::0x5678::SN123::INSTR"));
        assert!(pattern.matches("GPIB0::22::INSTR"));
        assert!(pattern.matches("TCPIP::192.168.1.1::INSTR"));
        assert!(!pattern.matches("USB0::0x1234::0x5678::SN123::RAW"));
    }

    #[test]
    fn test_pattern_usb_only() {
        let pattern = VisaPattern::compile("USB?*INSTR").unwrap();
        assert!(pattern.matches("USB0::0x1234::0x5678::SN123::INSTR"));
        assert!(!pattern.matches("GPIB0::22::INSTR"));
    }

    #[test]
    fn test_pattern_case_insensitive() {
        let pattern = VisaPattern::compile("usb?*instr").unwrap();
        assert!(pattern.matches("USB0::0x1234::0x5678::SN123::INSTR"));
    }

    #[test]
    fn test_pattern_gpib_range() {
        let pattern = VisaPattern::compile("GPIB?*").unwrap();
        assert!(pattern.matches("GPIB0::22::INSTR"));
        assert!(pattern.matches("GPIB1::5::INSTR"));
    }
}
