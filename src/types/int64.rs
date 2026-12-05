//! 64-bit integer scalars for records, written in JSON as decimal strings.
//!
//! GraphQL's `Int` is 32 bits. A JSON number cannot carry every 64-bit value exactly through JavaScript or the
//! number rules of RFC 8785, so these are strings in one spelling: no sign on a positive value, no leading zeros, and
//! no `-0`.

use std::fmt;
use std::ops::Deref;
use std::str::FromStr;

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Why a string is not a 64-bit integer in its one spelling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Int64Error(String);

impl fmt::Display for Int64Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} is not a 64-bit integer written as a decimal with no sign or leading zeros",
            self.0
        )
    }
}

impl std::error::Error for Int64Error {}

/// Checks that unsigned decimal digits are in their one spelling: at least one digit, no leading zero.
fn canonical_digits(digits: &str) -> bool {
    !digits.is_empty() && digits.bytes().all(|c| c.is_ascii_digit()) && (digits == "0" || !digits.starts_with('0'))
}

macro_rules! decimal_string_integer {
    ($name:ident, $rust:ty, $graphql:literal, $parse:expr) => {
        #[doc = concat!("The `", $graphql, "` scalar: a `", stringify!($rust), "` written as a decimal string.")]
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(pub $rust);

        impl Deref for $name {
            type Target = $rust;

            fn deref(&self) -> &$rust {
                &self.0
            }
        }

        impl From<$rust> for $name {
            fn from(value: $rust) -> Self {
                $name(value)
            }
        }

        impl From<$name> for $rust {
            fn from(value: $name) -> Self {
                value.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Display::fmt(&self.0, f)
            }
        }

        impl FromStr for $name {
            type Err = Int64Error;

            fn from_str(text: &str) -> Result<Self, Self::Err> {
                let parse: fn(&str) -> Option<$rust> = $parse;
                parse(text).map($name).ok_or_else(|| Int64Error(text.to_string()))
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.collect_str(&self.0)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                struct DecimalVisitor;

                impl Visitor<'_> for DecimalVisitor {
                    type Value = $name;

                    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                        f.write_str(concat!("a ", $graphql, " as a decimal string"))
                    }

                    fn visit_str<E: de::Error>(self, text: &str) -> Result<$name, E> {
                        text.parse().map_err(E::custom)
                    }
                }

                deserializer.deserialize_str(DecimalVisitor)
            }
        }
    };
}

decimal_string_integer!(Int64, i64, "Int64", |text| {
    let digits = text.strip_prefix('-').unwrap_or(text);
    if !canonical_digits(digits) || text == "-0" {
        return None;
    }
    text.parse().ok()
});

decimal_string_integer!(UInt64, u64, "UInt64", |text| {
    if !canonical_digits(text) {
        return None;
    }
    text.parse().ok()
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_extremes_are_written_and_read_as_strings() {
        for value in [0, 1, -1, i64::MAX, i64::MIN] {
            let json = serde_json::to_string(&Int64(value)).unwrap();
            assert_eq!(json, format!("\"{value}\""));
            assert_eq!(serde_json::from_str::<Int64>(&json).unwrap(), Int64(value));
        }
        let json = serde_json::to_string(&UInt64(u64::MAX)).unwrap();
        assert_eq!(json, "\"18446744073709551615\"");
        assert_eq!(serde_json::from_str::<UInt64>(&json).unwrap(), UInt64(u64::MAX));
    }

    #[test]
    fn other_spellings_and_numbers_are_refused() {
        for text in ["", "-", "-0", "+1", "01", " 1", "1.0", "1e3", "9223372036854775808"] {
            assert!(text.parse::<Int64>().is_err(), "{text:?}");
        }
        for text in ["-1", "+1", "01", "18446744073709551616"] {
            assert!(text.parse::<UInt64>().is_err(), "{text:?}");
        }
        assert!(serde_json::from_str::<Int64>("12").is_err());
    }
}
