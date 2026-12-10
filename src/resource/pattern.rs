//! VISA pattern matching for viFindRsrc.

use crate::error::{Error, Result};
use crate::types::StatusCode;
use regex::Regex;

/// Compiled VISA pattern for matching resource strings.
#[derive(Debug, Clone)]
pub struct VisaPattern {
    /// The original pattern string.
    original: String,
    /// Compiled regex for matching.
    regex: Regex,
}

fn invalid(msg: impl std::fmt::Display) -> Error {
    Error::new(StatusCode::ERROR_INV_EXPR).with_context(format!("invalid pattern: {msg}"))
}

impl VisaPattern {
    /// Compile a VISA pattern expression.
    ///
    /// The whole resource string must match, and matching ignores case.
    ///
    /// # VISA Pattern Syntax
    ///
    /// - `?` matches any single character
    /// - `\c` matches the character `c` literally
    /// - `[list]` matches any one character in `list`; ranges such as `0-9`
    ///   are allowed
    /// - `[^list]` matches any one character *not* in `list`
    /// - `*` matches zero or more of the preceding character or expression,
    ///   so `?*` matches any sequence of characters
    /// - `+` matches one or more of the preceding character or expression
    /// - `exp|exp` matches either expression
    /// - `(exp)` groups an expression
    ///
    /// Attribute expressions (`{VI_ATTR_... == ...}`) are not supported yet and
    /// are rejected.
    ///
    /// # Examples
    ///
    /// ```
    /// use rvisa::resource::VisaPattern;
    ///
    /// let pattern = VisaPattern::compile("USB?*INSTR").unwrap();
    /// assert!(pattern.matches("USB0::0x1234::0x5678::SN::INSTR"));
    /// assert!(!pattern.matches("GPIB0::22::INSTR"));
    ///
    /// let pattern = VisaPattern::compile("(USB|GPIB)[0-9]+::?*").unwrap();
    /// assert!(pattern.matches("GPIB12::22::INSTR"));
    /// assert!(!pattern.matches("GPIB::22::INSTR"));
    /// ```
    pub fn compile(pattern: &str) -> Result<Self> {
        let regex_str = Self::visa_to_regex(pattern)?;
        // The group keeps the anchors around the whole expression when it
        // contains a top-level `|`.
        let regex = Regex::new(&format!("(?i)^(?:{regex_str})$")).map_err(invalid)?;

        Ok(Self {
            original: pattern.to_string(),
            regex,
        })
    }

    /// Convert VISA pattern syntax to regex.
    fn visa_to_regex(pattern: &str) -> Result<String> {
        let mut result = String::with_capacity(pattern.len() * 2);
        let mut chars = pattern.chars();
        // Whether the previous token can be repeated by `*` or `+`.
        let mut after_atom = false;
        let mut depth = 0usize;

        while let Some(c) = chars.next() {
            match c {
                '\\' => {
                    let next = chars
                        .next()
                        .ok_or_else(|| invalid("trailing '\\' escapes nothing"))?;
                    result.push_str(&regex::escape(next.encode_utf8(&mut [0; 4])));
                    after_atom = true;
                }
                '?' => {
                    result.push('.');
                    after_atom = true;
                }
                '*' | '+' => {
                    if !after_atom {
                        return Err(invalid(format!(
                            "'{c}' must follow a character or expression"
                        )));
                    }
                    result.push(c);
                    after_atom = false;
                }
                '[' => {
                    Self::push_class(&mut chars, &mut result)?;
                    after_atom = true;
                }
                '|' => {
                    result.push('|');
                    after_atom = false;
                }
                '(' => {
                    depth += 1;
                    result.push('(');
                    after_atom = false;
                }
                ')' => {
                    depth = depth
                        .checked_sub(1)
                        .ok_or_else(|| invalid("unmatched ')'"))?;
                    result.push(')');
                    after_atom = true;
                }
                '{' => {
                    return Err(invalid("attribute expressions ({...}) are not supported"));
                }
                _ => {
                    result.push_str(&regex::escape(c.encode_utf8(&mut [0; 4])));
                    after_atom = true;
                }
            }
        }

        if depth != 0 {
            return Err(invalid("unmatched '('"));
        }
        Ok(result)
    }

    /// Translate a `[...]` character class; the opening `[` is already consumed.
    fn push_class(chars: &mut std::str::Chars<'_>, result: &mut String) -> Result<()> {
        result.push('[');
        let mut empty = true;
        let mut first = true;
        loop {
            let c = chars
                .next()
                .ok_or_else(|| invalid("unmatched '[' in pattern"))?;
            match c {
                ']' if empty => return Err(invalid("empty character class '[]'")),
                ']' => break,
                '^' if first => result.push('^'),
                '-' => {
                    result.push('-');
                    empty = false;
                }
                '\\' => {
                    let next = chars
                        .next()
                        .ok_or_else(|| invalid("unmatched '[' in pattern"))?;
                    push_class_char(result, next);
                    empty = false;
                }
                _ => {
                    push_class_char(result, c);
                    empty = false;
                }
            }
            first = false;
        }
        result.push(']');
        Ok(())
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

/// Push one literal character inside a regex character class.
fn push_class_char(result: &mut String, c: char) {
    if c.is_ascii_alphanumeric() || !c.is_ascii() {
        result.push(c);
    } else {
        // Escaping any ASCII punctuation is valid inside a regex class.
        result.push('\\');
        result.push(c);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pat(p: &str) -> VisaPattern {
        VisaPattern::compile(p).unwrap()
    }

    #[test]
    fn test_pattern_any_instr() {
        let pattern = pat("?*::INSTR");
        assert!(pattern.matches("USB0::0x1234::0x5678::SN123::INSTR"));
        assert!(pattern.matches("GPIB0::22::INSTR"));
        assert!(pattern.matches("TCPIP::192.168.1.1::INSTR"));
        assert!(!pattern.matches("USB0::0x1234::0x5678::SN123::RAW"));
    }

    #[test]
    fn test_pattern_usb_only() {
        let pattern = pat("USB?*INSTR");
        assert!(pattern.matches("USB0::0x1234::0x5678::SN123::INSTR"));
        assert!(!pattern.matches("GPIB0::22::INSTR"));
    }

    #[test]
    fn test_pattern_case_insensitive() {
        let pattern = pat("usb?*instr");
        assert!(pattern.matches("USB0::0x1234::0x5678::SN123::INSTR"));
    }

    #[test]
    fn test_pattern_gpib_range() {
        let pattern = pat("GPIB?*");
        assert!(pattern.matches("GPIB0::22::INSTR"));
        assert!(pattern.matches("GPIB1::5::INSTR"));
    }

    #[test]
    fn test_star_repeats_preceding_atom() {
        // `0*` is zero or more '0', not "0 followed by anything".
        let pattern = pat("GPIB0*::INSTR");
        assert!(!pattern.matches("GPIB0::22::INSTR"));
        assert!(pattern.matches("GPIB::INSTR"));
        assert!(pattern.matches("GPIB00::INSTR"));
    }

    #[test]
    fn test_plus_and_classes() {
        let pattern = pat("USB[0-9]+::?*");
        assert!(pattern.matches("USB12::0x1::0x2::SN::INSTR"));
        assert!(!pattern.matches("USB::0x1::0x2::SN::INSTR"));

        let pattern = pat("[^U]?*::INSTR");
        assert!(pattern.matches("GPIB0::22::INSTR"));
        assert!(!pattern.matches("USB0::0x1::0x2::SN::INSTR"));

        let pattern = pat("GPIB0::[12][0-9]::INSTR");
        assert!(pattern.matches("GPIB0::22::INSTR"));
        assert!(!pattern.matches("GPIB0::5::INSTR"));
    }

    #[test]
    fn test_alternation_is_anchored() {
        let pattern = pat("USB?*INSTR|GPIB?*INSTR");
        assert!(pattern.matches("USB0::0x1::0x2::SN::INSTR"));
        assert!(pattern.matches("GPIB0::22::INSTR"));
        // Previously matched via the unanchored start of the second branch.
        assert!(!pattern.matches("TCPIP0::gpib-bridge::INSTR"));
        // ...and via the unanchored end of the first branch.
        assert!(!pattern.matches("USB0::0x1::0x2::SN::INSTR::RAW"));
    }

    #[test]
    fn test_groups() {
        let pattern = pat("(USB|GPIB)?*::INSTR");
        assert!(pattern.matches("GPIB0::22::INSTR"));
        assert!(!pattern.matches("TCPIP0::host::INSTR"));

        let pattern = pat("(ab)+");
        assert!(pattern.matches("ABAB"));
        assert!(!pattern.matches("ABA"));
    }

    #[test]
    fn test_escapes_and_literals() {
        let pattern = pat("a\\?b");
        assert!(pattern.matches("a?b"));
        assert!(!pattern.matches("axb"));
        // Regex metacharacters are literal in VISA patterns.
        let pattern = pat("TCPIP0::10.0.0.1::INSTR");
        assert!(pattern.matches("TCPIP0::10.0.0.1::INSTR"));
        assert!(!pattern.matches("TCPIP0::10x0x0x1::INSTR"));
        let pattern = pat("x[.^]y");
        assert!(pattern.matches("x.y"));
        assert!(pattern.matches("x^y"));
        assert!(!pattern.matches("xzy"));
    }

    #[test]
    fn test_invalid_patterns() {
        for p in [
            "*",
            "+USB",
            "?**",
            "USB|*",
            "(*)",
            "(USB",
            "USB)",
            "[abc",
            "[]",
            "abc\\",
            "?*{VI_ATTR_MANF_ID==0x1AB1}",
        ] {
            let err = VisaPattern::compile(p).unwrap_err();
            assert_eq!(err.code(), StatusCode::ERROR_INV_EXPR, "{p}");
        }
    }
}
