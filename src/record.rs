//! The runtime for record types: data objects which `bruce_graphql_builder::records` generates from a GraphQL schema,
//! with no queries, for JSON documents an application stores, signs and exchanges.
//!
//! A record is read from a string which the caller keeps, and borrows from it: each string field is a [`Str`], which
//! points into the source unless JSON escapes forced a copy. [`Parsed`] holds the source beside the record read from
//! it, so that a signature or a hash can be checked over the exact bytes that were received, which a record written
//! out again need not reproduce.

use std::borrow::{Borrow, Cow};
use std::fmt;
use std::ops::Deref;

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A record type generated from a schema.
pub trait Record<'a>: Serialize + Deserialize<'a> {
    /// The same record with no borrowed data, which outlives the source it was read from.
    type Owned: Record<'static> + 'static;

    /// The type's name in the schema.
    const NAME: &'static str;

    /// Copies whatever the record borrows, so that it no longer needs its source.
    fn into_owned(self) -> Self::Owned;
}

/// One value of a generated enum, with what the schema says about it, for code which offers the values to people,
/// e.g. a user interface building a list to choose from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EnumValue<T: 'static> {
    /// The value.
    pub value: T,
    /// The value's name in the schema, e.g. `CHINESE_WALL`.
    pub name: &'static str,
    /// The value's description in the schema, or `None` where it has none.
    pub description: Option<&'static str>,
    /// The value exactly as it is written in JSON: for an enum whose values have `@bruce_id`, the Canonical form of the
    /// value's ID; for any other enum, its name.
    pub serialized: &'static str,
}

/// An enum generated from a record schema, which code can offer the values of without knowing which enum it is.
pub trait RecordEnum: Copy + 'static {
    /// The enum's name in the schema.
    const NAME: &'static str;

    /// The enum's description in the schema, or `None` where it has none.
    const DESCRIPTION: Option<&'static str>;

    /// Every value with its details, in the schema's order.
    const VALUES: &'static [EnumValue<Self>];
}

/// A string field of a record: borrowed from the record's source where it could be, owned where it could not.
///
/// A JSON string with no escapes is borrowed. One with escapes is unescaped into a copy, as is every string read from
/// a reader rather than from a `&str`.
#[derive(Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Str<'a>(Cow<'a, str>);

impl<'a> Str<'a> {
    /// The string.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether the string points into its source rather than being a copy.
    pub fn is_borrowed(&self) -> bool {
        matches!(self.0, Cow::Borrowed(_))
    }

    /// Copies the string if it is borrowed, so that it no longer needs its source.
    pub fn into_owned(self) -> Str<'static> {
        Str(Cow::Owned(self.0.into_owned()))
    }

    /// Unwraps the string.
    pub fn into_cow(self) -> Cow<'a, str> {
        self.0
    }
}

impl Deref for Str<'_> {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for Str<'_> {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl Borrow<str> for Str<'_> {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl<'a> From<&'a str> for Str<'a> {
    fn from(text: &'a str) -> Self {
        Str(Cow::Borrowed(text))
    }
}

impl From<String> for Str<'_> {
    fn from(text: String) -> Self {
        Str(Cow::Owned(text))
    }
}

impl<'a> From<Cow<'a, str>> for Str<'a> {
    fn from(text: Cow<'a, str>) -> Self {
        Str(text)
    }
}

impl PartialEq<str> for Str<'_> {
    fn eq(&self, other: &str) -> bool {
        *self.0 == *other
    }
}

impl PartialEq<&str> for Str<'_> {
    fn eq(&self, other: &&str) -> bool {
        *self.0 == **other
    }
}

impl fmt::Debug for Str<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&*self.0, f)
    }
}

impl fmt::Display for Str<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for Str<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de: 'a, 'a> Deserialize<'de> for Str<'a> {
    /// Borrows the string from the source where the deserializer can lend it, and copies it otherwise.
    ///
    /// serde's own `Cow<str>` always copies when it is inside an `Option` or a `Vec`; this type borrows there too.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct StrVisitor;

        impl<'de> Visitor<'de> for StrVisitor {
            type Value = Str<'de>;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a string")
            }

            fn visit_borrowed_str<E: de::Error>(self, text: &'de str) -> Result<Str<'de>, E> {
                Ok(Str(Cow::Borrowed(text)))
            }

            fn visit_str<E: de::Error>(self, text: &str) -> Result<Str<'de>, E> {
                Ok(Str(Cow::Owned(text.to_owned())))
            }

            fn visit_string<E: de::Error>(self, text: String) -> Result<Str<'de>, E> {
                Ok(Str(Cow::Owned(text)))
            }
        }

        deserializer.deserialize_str(StrVisitor)
    }
}

/// A record and the exact text it was read from.
///
/// The text is kept because a record written out again may differ from what was received, in its field order, its
/// white space or its escapes, or by fields this version of the schema does not know, which reading skips. A
/// signature or a hash over the received bytes is checked against [`Parsed::source`], never against the record
/// serialized again.
#[derive(Clone, Debug)]
pub struct Parsed<'a, T> {
    source: &'a str,
    value: T,
}

impl<'a, T: Deserialize<'a>> Parsed<'a, T> {
    /// Reads a record from JSON text, borrowing its strings from the text where it can.
    pub fn parse(source: &'a str) -> Result<Self, serde_json::Error> {
        Ok(Parsed {
            source,
            value: serde_json::from_str(source)?,
        })
    }
}

impl<'a, T> Parsed<'a, T> {
    /// The text the record was read from, exactly as given.
    pub fn source(&self) -> &'a str {
        self.source
    }

    /// The record.
    pub fn value(&self) -> &T {
        &self.value
    }

    /// The record, giving up the source.
    pub fn into_value(self) -> T {
        self.value
    }

    /// The source and the record.
    pub fn into_parts(self) -> (&'a str, T) {
        (self.source, self.value)
    }
}

impl<T> Deref for Parsed<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Deserialize, Serialize)]
    struct Example<'a> {
        #[serde(borrow)]
        name: Str<'a>,
        #[serde(borrow)]
        nickname: Option<Str<'a>>,
        #[serde(borrow)]
        tags: Vec<Str<'a>>,
    }

    #[test]
    fn strings_without_escapes_are_borrowed_even_in_options_and_lists() {
        let source = r#"{"name":"Ada","nickname":"A","tags":["x","y\"z"]}"#;
        let parsed = Parsed::<Example>::parse(source).unwrap();
        assert_eq!(parsed.source(), source);
        assert!(parsed.name.is_borrowed());
        assert!(parsed.nickname.as_ref().unwrap().is_borrowed());
        assert!(parsed.tags[0].is_borrowed());
        assert!(!parsed.tags[1].is_borrowed());
        assert_eq!(parsed.tags[1], "y\"z");
    }

    #[test]
    fn strings_which_cannot_be_lent_are_copied() {
        let value = serde_json::json!({"name": "Ada", "nickname": null, "tags": []});
        let example = Example::deserialize(value).unwrap();
        assert!(!example.name.is_borrowed());
        assert_eq!(example.name.into_owned(), "Ada");
    }
}
