//! Serializable numeric payloads for bound results.
//!
//! Bounds are carried as canonical decimal text rather than binary floats so
//! that arbitrary-precision integers and outward-rounded decimals survive
//! serialization without a lossy round-trip (design doc §7.1). The
//! *provenance* of any rounding lives in [`crate::Derivation`], not here:
//! [`NumericValue::Decimal`] only records that the value is non-integer or
//! rounded — an empirical f64 margin is still [`crate::Derivation::Empirical`]
//! and never a sound bound.

use std::fmt;

use serde::{Deserialize, Serialize};

/// A numeric bound endpoint.
///
/// Serializes as `{"integer":"<canonical decimal>"}` or
/// `{"decimal":"<canonical decimal/exponent>"}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NumericValue {
    /// Canonical base-10 integer, e.g. `"19999900000"`.
    Integer(IntegerText),
    /// Canonical decimal/exponent form, e.g. `"7.8e6"` or `"-1.5e-3"`.
    Decimal(DecimalText),
}

impl NumericValue {
    /// An exact integer endpoint.
    #[must_use]
    pub fn from_i128(value: i128) -> Self {
        Self::Integer(IntegerText::from_i128(value))
    }

    /// A decimal endpoint from an `f64`. Returns `None` for non-finite
    /// values. The result is [`crate::Derivation::Empirical`] material at
    /// best — binary-float provenance must be recorded by the producer.
    #[must_use]
    pub fn from_f64(value: f64) -> Option<Self> {
        if !value.is_finite() {
            return None;
        }
        DecimalText::from_f64(value).map(Self::Decimal)
    }

    /// The canonical text of the endpoint.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Integer(i) => i.as_str(),
            Self::Decimal(d) => d.as_str(),
        }
    }
}

impl fmt::Display for NumericValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Validated canonical integer text: optional `-`, then digits, no leading
/// zeros (`"0"` itself excepted, `"-0"` rejected).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct IntegerText(String);

impl IntegerText {
    /// Validates and wraps `text`.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidNumericLiteral`] when `text` is not a canonical
    /// integer.
    pub fn new(text: &str) -> Result<Self, InvalidNumericLiteral> {
        if is_canonical_integer(text) {
            Ok(Self(text.to_owned()))
        } else {
            Err(InvalidNumericLiteral {
                input: text.to_owned(),
                expected: "canonical integer",
            })
        }
    }

    /// Wraps an `i128` in canonical form.
    #[must_use]
    pub fn from_i128(value: i128) -> Self {
        Self(value.to_string())
    }

    /// The canonical text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for IntegerText {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let text = String::deserialize(deserializer)?;
        Self::new(&text).map_err(serde::de::Error::custom)
    }
}

/// Validated canonical decimal/exponent text, e.g. `"7.8e6"`, `"0.5"`,
/// `"-1.25e-3"`. Same integer-part rules as [`IntegerText`]; an optional
/// fraction and a lowercase `e` exponent are allowed.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct DecimalText(String);

impl DecimalText {
    /// Validates and wraps `text`.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidNumericLiteral`] when `text` is not a canonical
    /// decimal.
    pub fn new(text: &str) -> Result<Self, InvalidNumericLiteral> {
        if is_canonical_decimal(text) {
            Ok(Self(text.to_owned()))
        } else {
            Err(InvalidNumericLiteral {
                input: text.to_owned(),
                expected: "canonical decimal",
            })
        }
    }

    /// Formats an `f64` in canonical decimal/exponent form. Returns `None`
    /// for non-finite values.
    #[must_use]
    pub fn from_f64(value: f64) -> Option<Self> {
        if !value.is_finite() {
            return None;
        }
        // LowerExp always emits the canonical `d[.ddd]e<signed-int>` shape.
        let text = format!("{value:e}");
        debug_assert!(is_canonical_decimal(&text), "unexpected format: {text}");
        Some(Self(text))
    }

    /// The canonical text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for DecimalText {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let text = String::deserialize(deserializer)?;
        Self::new(&text).map_err(serde::de::Error::custom)
    }
}

/// Rejection reason for a non-canonical numeric literal.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid numeric literal {input:?}: expected {expected}")]
pub struct InvalidNumericLiteral {
    /// The rejected input text.
    pub input: String,
    /// What canonical form was expected.
    pub expected: &'static str,
}

fn is_canonical_integer(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    if digits == "0" {
        return !text.starts_with('-');
    }
    !digits.starts_with('0')
}

fn is_canonical_decimal(text: &str) -> bool {
    let bytes = text.as_bytes();
    let (mantissa, exponent) = match bytes.iter().position(|&b| b == b'e' || b == b'E') {
        Some(pos) => {
            // Canonical form uses a lowercase 'e' exponent marker.
            if bytes[pos] != b'e' {
                return false;
            }
            (&text[..pos], Some(&text[pos + 1..]))
        }
        None => (text, None),
    };
    if let Some(exp) = exponent {
        let digits = exp.strip_prefix(['+', '-']).unwrap_or(exp);
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
    }
    is_canonical_mantissa(mantissa)
}

fn is_canonical_mantissa(mantissa: &str) -> bool {
    let unsigned = mantissa.strip_prefix('-').unwrap_or(mantissa);
    let (int_part, frac_part) = match unsigned.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (unsigned, None),
    };
    if int_part.is_empty() || !int_part.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    if int_part.len() > 1 && int_part.starts_with('0') {
        return false;
    }
    match frac_part {
        Some(frac) => !frac.is_empty() && frac.bytes().all(|b| b.is_ascii_digit()),
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integer_canonical_forms() {
        assert!(IntegerText::new("0").is_ok());
        assert!(IntegerText::new("19999900000").is_ok());
        assert!(IntegerText::new("-42").is_ok());
        for bad in ["", "-", "00", "007", "-0", "+1", "1.0", "1e3", " 1", "1 "] {
            assert!(IntegerText::new(bad).is_err(), "accepted {bad:?}");
        }
    }

    #[test]
    fn decimal_canonical_forms() {
        for good in ["0.5", "7.8e6", "-1.5e-3", "1e2", "3.14", "-0.25e+4"] {
            assert!(DecimalText::new(good).is_ok(), "rejected {good:?}");
        }
        for bad in ["", ".5", "5.", "1.2.3", "1e", "1e+", "e3", "00.5", "1E3"] {
            assert!(DecimalText::new(bad).is_err(), "accepted {bad:?}");
        }
    }

    #[test]
    fn serde_round_trip_and_validation() {
        let value = NumericValue::Integer(IntegerText::new("123").unwrap());
        let json = serde_json::to_string(&value).unwrap();
        assert_eq!(json, r#"{"integer":"123"}"#);
        assert_eq!(serde_json::from_str::<NumericValue>(&json).unwrap(), value);

        // Deserialization validates canonical form.
        assert!(serde_json::from_str::<NumericValue>(r#"{"integer":"007"}"#).is_err());
        assert!(serde_json::from_str::<NumericValue>(r#"{"decimal":"1E3"}"#).is_err());
    }

    #[test]
    fn from_i128_and_f64() {
        assert_eq!(NumericValue::from_i128(-7).as_str(), "-7");
        assert_eq!(NumericValue::from_f64(1.5).unwrap().as_str(), "1.5e0");
        assert_eq!(NumericValue::from_f64(f64::NAN), None);
        assert_eq!(NumericValue::from_f64(f64::INFINITY), None);
    }
}
