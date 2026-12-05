use super::{FormatError, Formatter};
use crate::numeric::{Decimal, MAX_DECIMAL_DIGITS};

impl Formatter {
    /// Reads a localized decimal using this formatter's symbols, digits, and grouping sizes.
    /// Grouping is optional, but must be correct when present. Currency signs, percent signs,
    /// exponent notation, and trailing text are rejected.
    /// Thai locales using Latin digits additionally accept Thai digits, including mixed input.
    ///
    /// # Errors
    /// Returns an error for malformed input or a decimal exceeding the framework's limits.
    pub fn parse_number(&self, text: &str) -> Result<Decimal, FormatError> {
        // Bound work before normalization. Digits may occupy four UTF-8 bytes and group affixes
        // add overhead; the canonical Decimal parser enforces the actual digit count as well.
        if text.len() > MAX_DECIMAL_DIGITS * 8 + 64 {
            return Err(FormatError::Number);
        }
        let symbols = self.symbols.get();
        let accept_thai_digits =
            self.locale.id.language.as_str() == "th" && self.digits.get().iter().copied().eq('0'..='9');
        let normalized_signs = normalize_signs(text);
        let text = normalized_signs.trim();
        let mut negative = false;
        let mut unsigned = text;
        for (prefix, suffix, minus) in [
            (
                &normalize_signs(symbols.minus_sign_prefix()),
                &normalize_signs(symbols.minus_sign_suffix()),
                true,
            ),
            (
                &normalize_signs(symbols.plus_sign_prefix()),
                &normalize_signs(symbols.plus_sign_suffix()),
                false,
            ),
        ] {
            if (!prefix.is_empty() || !suffix.is_empty())
                && let Some(inner) = text
                    .strip_prefix(prefix.as_str())
                    .and_then(|v| v.strip_suffix(suffix.as_str()))
            {
                unsigned = inner;
                negative = minus;
                break;
            }
        }
        if unsigned == text
            && let Some(inner) = text.strip_prefix('-')
        {
            unsigned = inner;
            negative = true;
        }
        let grouping = symbols.grouping_separator();
        let normalized;
        if grouping.chars().any(char::is_whitespace) {
            normalized = unsigned.replace([' ', '\u{a0}', '\u{202f}'], grouping);
            unsigned = &normalized;
        }
        let (integer, fraction) = unsigned
            .split_once(symbols.decimal_separator())
            .map_or((unsigned, None), |(a, b)| (a, Some(b)));
        let groups: Vec<&str> = if grouping.is_empty() {
            vec![integer]
        } else {
            integer.split(grouping).collect()
        };
        let map_digits = |part: &str| -> Result<String, FormatError> {
            if part.is_empty() {
                return Err(FormatError::Number);
            }
            part.chars()
                .map(|c| {
                    if c.is_ascii_digit() {
                        return Ok(c);
                    }
                    if accept_thai_digits && ('๐'..='๙').contains(&c) {
                        return Ok(char::from(b'0' + (c as u32 - '๐' as u32) as u8));
                    }
                    self.digits
                        .get()
                        .iter()
                        .position(|d| *d == c)
                        .map(|i| char::from(b'0' + i as u8))
                        .ok_or(FormatError::Number)
                })
                .collect()
        };
        let groups: Vec<String> = groups.into_iter().map(map_digits).collect::<Result<_, _>>()?;
        if groups.len() > 1 {
            let primary = usize::from(symbols.grouping_sizes.primary);
            let secondary = usize::from(if symbols.grouping_sizes.secondary == 0 {
                symbols.grouping_sizes.primary
            } else {
                symbols.grouping_sizes.secondary
            });
            if primary == 0
                || secondary == 0
                || groups.last().is_none_or(|g| g.len() != primary)
                || groups[0].len() > secondary
                || groups[1..groups.len() - 1].iter().any(|g| g.len() != secondary)
            {
                return Err(FormatError::Number);
            }
        }
        let mut canonical = if negative { "-".to_owned() } else { String::new() };
        for group in groups {
            canonical.push_str(&group);
        }
        if let Some(fraction) = fraction {
            canonical.push('.');
            canonical.push_str(&map_digits(fraction)?);
        }
        canonical.parse().map_err(|_| FormatError::Number)
    }
}

fn normalize_signs(text: &str) -> String {
    text.chars()
        .filter(|c| !matches!(c, '\u{200e}' | '\u{200f}' | '\u{61c}'))
        .map(|c| if c == '−' { '-' } else { c })
        .collect()
}
