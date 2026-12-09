//! Bruce IDs, the allocated identifiers of bruce-db, as bruce-db's `docs/bruce-id.md` specifies them.
//!
//! The type lives here for now, so that record types generated from a GraphQL schema can hold IDs, and is to move to a
//! bruce-id crate of its own later. It reads an ID in any of the specification's text forms, the Canonical, Short and
//! Base64 forms, and writes the Canonical form wherever an ID is serialized, so that one ID always has one spelling in
//! a record. The Base64 and Short forms are written only on request.
//!
//! Only the Types the specification defines, 0 to 7, are known; an ID of any other Type is refused, as Section 3.4
//! requires. Validation beyond syntax, the ranges of Section 9.1 step 2 and the ownership of Section 9.2, is not done
//! here.

use std::fmt;
use std::str::FromStr;

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The Alphabet of the Canonical and Short forms, in order of value (Section 3.1).
const CANONICAL_ALPHABET: &[u8; 32] = b"0123456789ABCDFGHJKLMNPQRSTVWXYZ";

/// The alphabet of the Base64 form, in order of value, which is also ASCII order, so that the form sorts (Section 3.2).
const BASE64_ALPHABET: &[u8; 64] = b"-0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ_abcdefghijklmnopqrstuvwxyz";

/// The number of bits in a Base ID or a Suffix.
const BASE_BITS: usize = 130;

/// The width of the buffer in which a parser assembles a Field: enough for the largest, a 512-bit digest.
const FIELD_BYTES: usize = 64;

/// The longest Canonical form of a known Type, that of a 512-bit digest.
const MAX_CANONICAL: usize = 104;

/// The length of a Type 0 ID in the Canonical form, to which a Short form is padded.
const TYPE0_CANONICAL: usize = 27;

/// A Base ID: the 130-bit value which identifies an entity (Section 2).
///
/// It is kept as the top two bits and the low 128 bits, so that it is `Copy`, can be made in a `const`, and orders as
/// its value does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BaseId {
    high: u8,
    low: u128,
}

impl BaseId {
    /// The Null ID, all zero bits, which means "no ID" and is never issued.
    pub const NULL: BaseId = BaseId { high: 0, low: 0 };

    /// Makes a Base ID from its top two bits and its low 128 bits, or `None` if `high` has more than two bits.
    pub const fn new(high: u8, low: u128) -> Option<BaseId> {
        if high > 3 {
            None
        } else {
            Some(BaseId { high, low })
        }
    }

    /// Makes a Base ID whose top two bits are zero, which is every Base ID below 2^128.
    pub const fn from_u128(low: u128) -> BaseId {
        BaseId { high: 0, low }
    }

    /// The top two bits of the value.
    pub const fn high(&self) -> u8 {
        self.high
    }

    /// The low 128 bits of the value.
    pub const fn low(&self) -> u128 {
        self.low
    }

    /// Whether this is the Null ID.
    pub const fn is_null(&self) -> bool {
        self.high == 0 && self.low == 0
    }

    /// The value as a right-aligned Field buffer, for writing.
    fn to_field(self) -> [u8; FIELD_BYTES] {
        let mut buffer = [0u8; FIELD_BYTES];
        buffer[FIELD_BYTES - 17] = self.high;
        buffer[FIELD_BYTES - 16..].copy_from_slice(&self.low.to_be_bytes());
        buffer
    }

    /// Reads the value from a right-aligned Field buffer which a parser filled.
    const fn from_field(buffer: &[u8; FIELD_BYTES]) -> BaseId {
        BaseId {
            high: buffer[FIELD_BYTES - 17],
            low: read_u128(buffer, FIELD_BYTES - 16),
        }
    }
}

/// A Bruce ID of one of the Types the specification defines (Section 4.2).
///
/// The variants are in Type order and their fields most significant first, so the derived ordering is the order of
/// the Canonical and Base64 forms (Section 3.3): by Type, then Base ID, then Suffix or time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BruceId {
    /// Type 0, a Base ID alone.
    Base(BaseId),
    /// Type 1, a Base ID with a Suffix which the holder of the Base ID allocates.
    Suffixed { base: BaseId, suffix: BaseId },
    /// Type 2, a Base ID timestamped to the second: signed seconds since 1970-01-01T00:00:00Z.
    Seconds { base: BaseId, seconds: i64 },
    /// Type 3, a Base ID timestamped to the nanosecond, the nanoseconds counted forward from the seconds.
    Nanoseconds {
        base: BaseId,
        seconds: i64,
        nanoseconds: u32,
    },
    /// Type 4, a SHA-256 digest.
    Sha256([u8; 32]),
    /// Type 5, a SHA-512 digest.
    Sha512([u8; 64]),
    /// Type 6, a SHA3-256 digest.
    Sha3_256([u8; 32]),
    /// Type 7, a SHA3-512 digest.
    Sha3_512([u8; 64]),
}

/// Why a string is not a Bruce ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseError {
    /// The string is empty, or nothing but hyphens.
    Empty,
    /// A character is outside the form's alphabet, or the string begins with a lower-case `e`, `i`, `o` or `u`.
    InvalidCharacter,
    /// The Type header is not the shortest one which holds the Type.
    NonMinimalHeader,
    /// The Type is reserved, or otherwise not one this implementation knows.
    UnknownType,
    /// The string is not the length its Type demands.
    WrongLength,
    /// A pad bit of a Field is set.
    NonZeroPad,
    /// A nanosecond count is 1,000,000,000 or more.
    NanosecondsOutOfRange,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ParseError::Empty => "the ID is empty",
            ParseError::InvalidCharacter => "the ID holds a character outside its form's alphabet",
            ParseError::NonMinimalHeader => "the ID's Type header is not minimal",
            ParseError::UnknownType => "the ID's Type is reserved or unknown",
            ParseError::WrongLength => "the ID is not the length its Type demands",
            ParseError::NonZeroPad => "a pad bit of the ID is set",
            ParseError::NanosecondsOutOfRange => "the ID's nanoseconds are 1,000,000,000 or more",
        })
    }
}

impl std::error::Error for ParseError {}

/// Returns early from a `const fn` with the error of a `Result`, as `?` does outside one.
macro_rules! attempt {
    ($result:expr) => {
        match $result {
            Ok(value) => value,
            Err(error) => return Err(error),
        }
    };
}

/// The value of a character of the Canonical Alphabet, or -1 for any other character.
const fn canonical_value(c: u8) -> i32 {
    let mut i = 0;
    while i < CANONICAL_ALPHABET.len() {
        if CANONICAL_ALPHABET[i] == c {
            return i as i32;
        }
        i += 1;
    }
    -1
}

/// The value of a character of the Base64 alphabet, or -1 for any other character.
const fn base64_value(c: u8) -> i32 {
    match c {
        b'-' => 0,
        b'0'..=b'9' => (c - b'0') as i32 + 1,
        b'A'..=b'Z' => (c - b'A') as i32 + 11,
        b'_' => 37,
        b'a'..=b'z' => (c - b'a') as i32 + 38,
        _ => -1,
    }
}

/// The number of characters a Field of `bits` bits takes at `per_char` bits to a character (Section 4.3).
const fn field_chars(bits: usize, per_char: usize) -> usize {
    bits.div_ceil(per_char)
}

/// Reads a Field of `bits` bits from `chars` characters of `text` starting at `start`, `per_char` bits to a character,
/// into a buffer with the value's least significant bit at the end. A set pad bit, or a character outside the
/// alphabet, is an error.
const fn read_field(text: &[u8], start: usize, bits: usize, per_char: usize) -> Result<[u8; FIELD_BYTES], ParseError> {
    let chars = field_chars(bits, per_char);
    let total = chars * per_char;
    let mut buffer = [0u8; FIELD_BYTES];
    let mut i = 0;
    while i < chars {
        let c = text[start + i];
        let value = if per_char == 5 {
            canonical_value(c)
        } else {
            base64_value(c)
        };
        if value < 0 {
            return Err(ParseError::InvalidCharacter);
        }
        let mut b = 0;
        while b < per_char {
            if (value >> (per_char - 1 - b)) & 1 == 1 {
                let bit = total - 1 - (i * per_char + b);
                if bit >= bits {
                    return Err(ParseError::NonZeroPad);
                }
                buffer[FIELD_BYTES - 1 - bit / 8] |= 1 << (bit % 8);
            }
            b += 1;
        }
        i += 1;
    }
    Ok(buffer)
}

/// Reads 16 bytes of a buffer, most significant first.
const fn read_u128(buffer: &[u8; FIELD_BYTES], start: usize) -> u128 {
    let mut value = 0u128;
    let mut i = 0;
    while i < 16 {
        value = (value << 8) | buffer[start + i] as u128;
        i += 1;
    }
    value
}

/// Reads the low eight bytes of a buffer, most significant first.
const fn read_u64(buffer: &[u8; FIELD_BYTES]) -> u64 {
    let mut value = 0u64;
    let mut i = FIELD_BYTES - 8;
    while i < FIELD_BYTES {
        value = (value << 8) | buffer[i] as u64;
        i += 1;
    }
    value
}

/// Copies the low `N` bytes of a buffer, the digest of a Hash ID.
const fn read_digest<const N: usize>(buffer: &[u8; FIELD_BYTES]) -> [u8; N] {
    let mut digest = [0u8; N];
    let mut i = 0;
    while i < N {
        digest[i] = buffer[FIELD_BYTES - N + i];
        i += 1;
    }
    digest
}

/// The length of an ID of each known Type, in the Canonical and the Base64 forms, the header included (Section 4.2).
const fn form_length(id_type: u8, base64: bool) -> usize {
    let per_char = if base64 { 6 } else { 5 };
    // A Canonical header of a known Type is one character; a Base64 one is `E`, or `I` and one more.
    let header = if base64 && id_type != 0 { 2 } else { 1 };
    let fields = match id_type {
        0 => field_chars(BASE_BITS, per_char),
        1 => 2 * field_chars(BASE_BITS, per_char),
        2 => field_chars(BASE_BITS, per_char) + field_chars(64, per_char),
        3 => field_chars(BASE_BITS, per_char) + field_chars(64, per_char) + field_chars(30, per_char),
        4 | 6 => field_chars(256, per_char),
        _ => field_chars(512, per_char),
    };
    header + fields
}

/// Reads the Fields of an ID of a known Type, which follow its header.
const fn read_fields(text: &[u8], header: usize, id_type: u8, base64: bool) -> Result<BruceId, ParseError> {
    let per_char = if base64 { 6 } else { 5 };
    if text.len() != form_length(id_type, base64) {
        return Err(ParseError::WrongLength);
    }
    let base_chars = field_chars(BASE_BITS, per_char);
    match id_type {
        0..=3 => {
            let base = BaseId::from_field(&attempt!(read_field(text, header, BASE_BITS, per_char)));
            let next = header + base_chars;
            match id_type {
                0 => Ok(BruceId::Base(base)),
                1 => {
                    let suffix = BaseId::from_field(&attempt!(read_field(text, next, BASE_BITS, per_char)));
                    Ok(BruceId::Suffixed { base, suffix })
                }
                _ => {
                    let seconds = (read_u64(&attempt!(read_field(text, next, 64, per_char))) ^ (1 << 63)) as i64;
                    if id_type == 2 {
                        return Ok(BruceId::Seconds { base, seconds });
                    }
                    let next = next + field_chars(64, per_char);
                    let nanoseconds = read_u64(&attempt!(read_field(text, next, 30, per_char)));
                    if nanoseconds >= 1_000_000_000 {
                        return Err(ParseError::NanosecondsOutOfRange);
                    }
                    Ok(BruceId::Nanoseconds {
                        base,
                        seconds,
                        nanoseconds: nanoseconds as u32,
                    })
                }
            }
        }
        4 => Ok(BruceId::Sha256(read_digest(&attempt!(read_field(
            text, header, 256, per_char
        ))))),
        5 => Ok(BruceId::Sha512(read_digest(&attempt!(read_field(
            text, header, 512, per_char
        ))))),
        6 => Ok(BruceId::Sha3_256(read_digest(&attempt!(read_field(
            text, header, 256, per_char
        ))))),
        _ => Ok(BruceId::Sha3_512(read_digest(&attempt!(read_field(
            text, header, 512, per_char
        ))))),
    }
}

/// Parses the Base64 form (Section 3.4), whose first character is `E`, `I`, `O` or `U`.
const fn parse_base64(text: &[u8]) -> Result<BruceId, ParseError> {
    // Step 1: every character is in the alphabet, before the header or the length is looked at.
    let mut i = 0;
    while i < text.len() {
        if base64_value(text[i]) < 0 {
            return Err(ParseError::InvalidCharacter);
        }
        i += 1;
    }
    match text[0] {
        b'E' => read_fields(text, 1, 0, true),
        b'I' => {
            if text.len() < 2 {
                return Err(ParseError::WrongLength);
            }
            let value = base64_value(text[1]);
            if value < 0 {
                return Err(ParseError::InvalidCharacter);
            }
            // `I` holds the Type plus one, for Types 1 to 62: `I0` would be Type 0, which is only ever `E`.
            if value < 2 {
                return Err(ParseError::NonMinimalHeader);
            }
            let id_type = value - 1;
            if id_type > 7 {
                return Err(ParseError::UnknownType);
            }
            read_fields(text, 2, id_type as u8, true)
        }
        // `O` and `U` headers hold Types from 63 up, none of which is defined.
        _ => Err(ParseError::UnknownType),
    }
}

/// Parses the Canonical or the Short form (Section 3.4): hyphens removed, case folded, a Short form padded.
const fn parse_canonical(text: &[u8]) -> Result<BruceId, ParseError> {
    let mut folded = [b'0'; MAX_CANONICAL];
    let mut length = 0;
    let mut i = 0;
    while i < text.len() {
        let c = text[i];
        if c != b'-' {
            // Step 3: every character, folded to upper case, is in the Alphabet.
            if canonical_value(c.to_ascii_uppercase()) < 0 {
                return Err(ParseError::InvalidCharacter);
            }
            if length == MAX_CANONICAL {
                return Err(ParseError::WrongLength);
            }
            folded[length] = c.to_ascii_uppercase();
            length += 1;
        }
        i += 1;
    }
    if length == 0 {
        return Err(ParseError::Empty);
    }
    if length < TYPE0_CANONICAL {
        // A Short form: shift it right, so that the `0`s already in the buffer pad it on the left to 27 characters.
        let shift = TYPE0_CANONICAL - length;
        let mut j = length;
        while j > 0 {
            j -= 1;
            folded[j + shift] = folded[j];
            folded[j] = b'0';
        }
        length = TYPE0_CANONICAL;
    }
    let (text, _) = folded.split_at(length);
    let header = canonical_value(text[0]);
    if header < 0 {
        return Err(ParseError::InvalidCharacter);
    }
    if header >= 16 {
        // An extended header holds a Type of 16 or more, none of which is defined.
        return Err(ParseError::UnknownType);
    }
    if header > 7 {
        return Err(ParseError::UnknownType);
    }
    read_fields(text, 1, header as u8, false)
}

/// Writes a Field of `bits` bits from a right-aligned buffer, `per_char` bits to a character, its pad bits on the left.
fn write_field(out: &mut String, buffer: &[u8; FIELD_BYTES], bits: usize, per_char: usize) {
    let chars = field_chars(bits, per_char);
    let total = chars * per_char;
    for i in 0..chars {
        let mut value = 0usize;
        for b in 0..per_char {
            let bit = total - 1 - (i * per_char + b);
            let set = bit < bits && (buffer[FIELD_BYTES - 1 - bit / 8] >> (bit % 8)) & 1 == 1;
            value = (value << 1) | set as usize;
        }
        out.push(if per_char == 5 {
            CANONICAL_ALPHABET[value]
        } else {
            BASE64_ALPHABET[value]
        } as char);
    }
}

/// A right-aligned Field buffer holding a 64-bit value.
fn u64_field(value: u64) -> [u8; FIELD_BYTES] {
    let mut buffer = [0u8; FIELD_BYTES];
    buffer[FIELD_BYTES - 8..].copy_from_slice(&value.to_be_bytes());
    buffer
}

/// A right-aligned Field buffer holding a digest.
fn digest_field(digest: &[u8]) -> [u8; FIELD_BYTES] {
    let mut buffer = [0u8; FIELD_BYTES];
    buffer[FIELD_BYTES - digest.len()..].copy_from_slice(digest);
    buffer
}

impl BruceId {
    /// Parses an ID in any of its text forms (Section 3.4).
    pub const fn parse_str(text: &str) -> Result<BruceId, ParseError> {
        let text = text.as_bytes();
        if text.is_empty() {
            return Err(ParseError::Empty);
        }
        match text[0] {
            b'E' | b'I' | b'O' | b'U' => parse_base64(text),
            b'e' | b'i' | b'o' | b'u' => Err(ParseError::InvalidCharacter),
            _ => parse_canonical(text),
        }
    }

    /// Parses an ID written in source code, such as one named in a schema, panicking if it is not one.
    ///
    /// In a `const` the panic is a compile error, so an ID mistyped in a schema stops the build rather than a run:
    ///
    /// ```compile_fail
    /// use bruce_graphql::bruce_id::BruceId;
    /// // `O` is not in the Alphabet.
    /// const MISTYPED: BruceId = BruceId::from_literal("Z-000-000-00O");
    /// ```
    pub const fn from_literal(text: &str) -> BruceId {
        match BruceId::parse_str(text) {
            Ok(id) => id,
            Err(_) => panic!("not a valid Bruce ID"),
        }
    }

    /// The ID's Type (Section 4.2).
    pub const fn id_type(&self) -> u8 {
        match self {
            BruceId::Base(_) => 0,
            BruceId::Suffixed { .. } => 1,
            BruceId::Seconds { .. } => 2,
            BruceId::Nanoseconds { .. } => 3,
            BruceId::Sha256(_) => 4,
            BruceId::Sha512(_) => 5,
            BruceId::Sha3_256(_) => 6,
            BruceId::Sha3_512(_) => 7,
        }
    }

    /// The Base ID of an ID of Type 0 to 3, or `None` for a Hash ID, which has none (Section 9.2).
    pub const fn base_id(&self) -> Option<BaseId> {
        match self {
            BruceId::Base(base)
            | BruceId::Suffixed { base, .. }
            | BruceId::Seconds { base, .. }
            | BruceId::Nanoseconds { base, .. } => Some(*base),
            _ => None,
        }
    }

    /// Writes the Fields after the header, `per_char` bits to a character.
    fn write_fields(&self, out: &mut String, per_char: usize) {
        match self {
            BruceId::Base(base) => write_field(out, &base.to_field(), BASE_BITS, per_char),
            BruceId::Suffixed { base, suffix } => {
                write_field(out, &base.to_field(), BASE_BITS, per_char);
                write_field(out, &suffix.to_field(), BASE_BITS, per_char);
            }
            BruceId::Seconds { base, seconds } => {
                write_field(out, &base.to_field(), BASE_BITS, per_char);
                write_field(out, &u64_field(*seconds as u64 ^ (1 << 63)), 64, per_char);
            }
            BruceId::Nanoseconds {
                base,
                seconds,
                nanoseconds,
            } => {
                write_field(out, &base.to_field(), BASE_BITS, per_char);
                write_field(out, &u64_field(*seconds as u64 ^ (1 << 63)), 64, per_char);
                write_field(out, &u64_field(*nanoseconds as u64), 30, per_char);
            }
            BruceId::Sha256(digest) | BruceId::Sha3_256(digest) => {
                write_field(out, &digest_field(digest), 256, per_char)
            }
            BruceId::Sha512(digest) | BruceId::Sha3_512(digest) => {
                write_field(out, &digest_field(digest), 512, per_char)
            }
        }
    }

    /// The Canonical form: fixed-width, upper case, no hyphens; the form every record holds (Section 3.2).
    pub fn canonical(&self) -> String {
        let mut out = String::with_capacity(form_length(self.id_type(), false));
        out.push(CANONICAL_ALPHABET[self.id_type() as usize] as char);
        self.write_fields(&mut out, 5);
        out
    }

    /// The Base64 form: fixed-width, about a sixth shorter, case-sensitive (Section 3.2).
    pub fn base64(&self) -> String {
        let mut out = String::with_capacity(form_length(self.id_type(), true));
        match self.id_type() {
            0 => out.push('E'),
            id_type => {
                out.push('I');
                out.push(BASE64_ALPHABET[id_type as usize + 1] as char);
            }
        }
        self.write_fields(&mut out, 6);
        out
    }

    /// The Short form, for people, of a Type 0 ID, or `None` for any other Type, which has none (Section 3.2).
    pub fn short(&self) -> Option<String> {
        let BruceId::Base(_) = self else {
            return None;
        };
        let canonical = self.canonical();
        let significant = canonical.trim_start_matches('0');
        let significant = if significant.is_empty() { "0" } else { significant };
        let mut out = String::with_capacity(significant.len() * 4 / 3 + 1);
        for (i, c) in significant.chars().enumerate() {
            if i > 0 && (significant.len() - i) % 3 == 0 {
                out.push('-');
            }
            out.push(c);
        }
        Some(out)
    }
}

impl fmt::Display for BruceId {
    /// Writes the Short form of a Type 0 ID, for people, and the Canonical form of any other, which has no Short form.
    ///
    /// This is for logs, messages and user interfaces; serialization always writes the Canonical form.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.short() {
            Some(short) => f.write_str(&short),
            None => f.write_str(&self.canonical()),
        }
    }
}

impl FromStr for BruceId {
    type Err = ParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        BruceId::parse_str(text)
    }
}

/// Checks a Bruce ID written in any form, giving its Canonical form, which is how it is written in JSON; for
/// `Builder::with_literal`, so that an enum's values can be Bruce IDs, e.g. `OWNERS_ABSOLUTE @bruce_id(id: "Z-000-000-001")`.
pub fn canonical_literal(text: &str) -> Result<String, String> {
    BruceId::parse_str(text)
        .map(|id| id.canonical())
        .map_err(|error| format!("{:?} is not a Bruce ID: {}", text, error))
}

impl Serialize for BruceId {
    /// Serializes the Canonical form, so that an ID has one spelling in every record.
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.canonical())
    }
}

impl<'de> Deserialize<'de> for BruceId {
    /// Reads any of the text forms.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct IdVisitor;

        impl Visitor<'_> for IdVisitor {
            type Value = BruceId;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a Bruce ID")
            }

            fn visit_str<E: de::Error>(self, text: &str) -> Result<BruceId, E> {
                BruceId::parse_str(text).map_err(|error| E::custom(format!("{text:?} is not a Bruce ID: {error}")))
            }
        }

        deserializer.deserialize_str(IdVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Base ID of the specification's test vectors, `Z-J70-000-058`, in the Test Block.
    const VECTOR_BASE: BaseId = BaseId::from_u128(0x3f138000000a8);

    /// Appendix A's IDs, with their Canonical and Base64 forms.
    fn vectors() -> Vec<(BruceId, &'static str, &'static str)> {
        vec![
            (
                BruceId::Base(VECTOR_BASE),
                "00000000000000000ZJ70000058",
                "E-------------2wIV---1c",
            ),
            (
                BruceId::Suffixed {
                    base: VECTOR_BASE,
                    suffix: BaseId::from_u128(1),
                },
                "10000000000000000ZJ7000005800000000000000000000000001",
                "I1-------------2wIV---1c---------------------0",
            ),
            (
                BruceId::Seconds {
                    base: VECTOR_BASE,
                    seconds: 1796303885,
                },
                "20000000000000000ZJ700000588000001NJ2V0D",
                "I2-------------2wIV---1c7----0f3LkC",
            ),
            (
                BruceId::Nanoseconds {
                    base: VECTOR_BASE,
                    seconds: 1796303885,
                    nanoseconds: 123456789,
                },
                "30000000000000000ZJ700000588000001NJ2V0D3NQL8N",
                "I3-------------2wIV---1c7----0f3LkC6LwoK",
            ),
            (
                BruceId::Seconds {
                    base: VECTOR_BASE,
                    seconds: 0,
                },
                "20000000000000000ZJ700000588000000000000",
                "I2-------------2wIV---1c7----------",
            ),
            (
                BruceId::Nanoseconds {
                    base: VECTOR_BASE,
                    seconds: -1,
                    nanoseconds: 500000000,
                },
                "30000000000000000ZJ700000587ZZZZZZZZZZZZFWTS80",
                "I3-------------2wIV---1c6zzzzzzzzzzSnLJ-",
            ),
            (
                BruceId::Seconds {
                    base: VECTOR_BASE,
                    seconds: -62135596800,
                },
                "20000000000000000ZJ700000587ZZZZY646W280",
                "I2-------------2wIV---1c6zzzz57QVZ-",
            ),
            (
                BruceId::Base(BaseId::NULL),
                "000000000000000000000000000",
                "E----------------------",
            ),
        ]
    }

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
            .collect()
    }

    fn digest<const N: usize>(text: &str) -> [u8; N] {
        hex(text).try_into().unwrap()
    }

    #[test]
    fn appendix_a_vectors_are_written_and_read() {
        for (id, canonical, base64) in vectors() {
            assert_eq!(id.canonical(), canonical);
            assert_eq!(id.base64(), base64);
            assert_eq!(BruceId::parse_str(canonical), Ok(id), "{canonical}");
            assert_eq!(BruceId::parse_str(base64), Ok(id), "{base64}");
        }
    }

    #[test]
    fn private_id_is_read_and_written() {
        let id = BruceId::parse_str("0ZMXZ23N2C00000000000000001").unwrap();
        assert_eq!(id.base64(), "EEovwFuXN-------------0");
        assert_eq!(id.short().unwrap(), "ZM-XZ2-3N2-C00-000-000-000-000-001");
        assert_eq!(BruceId::parse_str("EEovwFuXN-------------0"), Ok(id));
    }

    #[test]
    fn short_forms_are_written_and_read() {
        for (canonical, short) in [
            ("00000000000000000ZJ70000058", "Z-J70-000-058"),
            ("000000000000000000000000123", "123"),
            ("000000000000000000012345678", "12-345-678"),
            ("000000000000000000000000000", "0"),
        ] {
            let id = BruceId::parse_str(canonical).unwrap();
            assert_eq!(id.short().unwrap(), short);
            assert_eq!(BruceId::parse_str(short), Ok(id));
            assert_eq!(BruceId::parse_str(&short.replace('-', "")), Ok(id));
            assert_eq!(BruceId::parse_str(&short.to_lowercase()), Ok(id));
        }
        let seconds = BruceId::Seconds {
            base: VECTOR_BASE,
            seconds: 0,
        };
        assert_eq!(seconds.short(), None);
    }

    #[test]
    fn display_shows_the_short_form_of_type_0_and_the_canonical_form_of_others() {
        assert_eq!(BruceId::Base(VECTOR_BASE).to_string(), "Z-J70-000-058");
        assert_eq!(BruceId::Base(BaseId::NULL).to_string(), "0");
        let seconds = BruceId::Seconds {
            base: VECTOR_BASE,
            seconds: 1796303885,
        };
        assert_eq!(seconds.to_string(), "20000000000000000ZJ700000588000001NJ2V0D");
    }

    #[test]
    fn hash_ids_of_abc_are_written_and_read() {
        let sha256 = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let sha512 = "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f";
        let sha3_256 = "3a985da74fe225b2045c172d6bd390bd855f086e3e9d525b46bfe24511431532";
        let sha3_512 = "b751850b1a57168a5693cd924b6b096e08f621827444f70d884f5d0240d2712e10e116e9192af3c91a7ec57647e3934057340b4cf408d5a56592f8274eec53f0";
        let cases = [
            (
                BruceId::Sha256(digest(sha256)),
                "41FLR2TZRY0FGX90M2H6YBPQ248XH0DHT75HQGAFB847ZC7S005DD",
                "I4Ads4fyE-RzeFJ4-r_qi7XDk-q5Y_WSubAFFzq6m-0Lh",
            ),
            (
                BruceId::Sha512(digest(sha512)),
                "53FTYDD1KDHQNFPC85SMLBJ084RJ5SQT9T4TKZN21AGFXSKBAQ9SM8CKL4N2FLY1N0VBMG13MGZFQGA59N226S1WX072N6P99YKMS94Z",
                "I52SfnLWZq4uigl0Roai733l3iQuIcadUe79bivaHpMIaX5HaHcbIw5cCfcw7uEyuvp4IJFYO2nc2XePmJy_I9HU",
            ),
            (
                BruceId::Sha3_256(digest(sha3_256)),
                "60FMRBPLMZRJ5P825R5SDDG9S1GC5BW46WGMXA9DMDGZ28M8M659K",
                "I62eNMPSEsXLm04kMALjIZAq4MkWiEdpHLoPzsZJGFlJm",
            ),
            (
                BruceId::Sha3_512(digest(sha3_512)),
                "72VN318B39BJD2KPKG6S4KVB15Q0JXJ1H9T49XRDJ17NT0K0T9RKW4712VMJKAQLS4D7XJBP8ZJS6H2Q6H5MSX08TPKPB4QR4X7FRMZH",
                "I71rJNJA5_RLX_PInO8APk_i1ENWVbG3xkq7Ipo1FC8lAW2W4iZO9jE85bv4SZUYZo0MC-hBx-YKdLLHy1SDv4Ek",
            ),
        ];
        for (id, canonical, base64) in cases {
            assert_eq!(id.canonical(), canonical);
            assert_eq!(id.base64(), base64);
            assert_eq!(BruceId::parse_str(canonical), Ok(id));
            assert_eq!(BruceId::parse_str(base64), Ok(id));
        }
    }

    #[test]
    fn malformed_ids_are_refused() {
        let cases = [
            ("", ParseError::Empty),
            ("---", ParseError::Empty),
            // RFC 4648's order names Type 14, which is reserved; the standard alphabet's `+` and `/` are refused.
            ("IELp4Fr-PAc_qQUFA3l2uIiOwA2Gjlhd6nLQQ_2HyABWt", ParseError::UnknownType),
            (
                "I4Lp4Fr+PAc/qQUFA3l2uIiOwA2Gjlhd6nLQQ/2HyABWt",
                ParseError::InvalidCharacter,
            ),
            ("E-------------2wIV---1c=", ParseError::InvalidCharacter),
            ("e-------------2wIV---1c", ParseError::InvalidCharacter),
            // `I0` would be Type 0, which is only ever `E`.
            ("I0-------------2wIV---1c", ParseError::NonMinimalHeader),
            ("O--", ParseError::UnknownType),
            // Short strings are Short forms of Type 0, so a reserved or extended header needs the full 27 characters.
            ("800000000000000000000000000", ParseError::UnknownType),
            ("HH0000000000000000000000000", ParseError::UnknownType),
            (" 123", ParseError::InvalidCharacter),
            ("12O", ParseError::InvalidCharacter),
            ("1I", ParseError::InvalidCharacter),
            // A set pad bit: the Base64 Base ID's top two bits.
            ("EF------------2wIV---1c", ParseError::NonZeroPad),
            // A set pad bit: the Canonical seconds' top bit.
            ("20000000000000000ZJ70000058Z000001NJ2V0D", ParseError::NonZeroPad),
            // Nanoseconds of 1,000,000,000 (0x3B9ACA00).
            (
                "30000000000000000ZJ700000588000001NJ2V0DXSNKH0",
                ParseError::NanosecondsOutOfRange,
            ),
            ("00000000000000000ZJ700000580", ParseError::WrongLength),
        ];
        for (text, error) in cases {
            assert_eq!(BruceId::parse_str(text), Err(error), "{text:?}");
        }
    }

    /// A small deterministic generator, so that the property tests need no extra crate.
    struct Random(u64);

    impl Random {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn base(&mut self) -> BaseId {
            BaseId::new(
                (self.next() % 4) as u8,
                ((self.next() as u128) << 64) | self.next() as u128,
            )
            .unwrap()
        }

        fn id(&mut self) -> BruceId {
            match self.next() % 8 {
                0 => BruceId::Base(self.base()),
                1 => BruceId::Suffixed {
                    base: self.base(),
                    suffix: self.base(),
                },
                2 => BruceId::Seconds {
                    base: self.base(),
                    seconds: self.next() as i64,
                },
                3 => BruceId::Nanoseconds {
                    base: self.base(),
                    seconds: self.next() as i64,
                    nanoseconds: (self.next() % 1_000_000_000) as u32,
                },
                4 => BruceId::Sha256(std::array::from_fn(|_| self.next() as u8)),
                5 => BruceId::Sha512(std::array::from_fn(|_| self.next() as u8)),
                6 => BruceId::Sha3_256(std::array::from_fn(|_| self.next() as u8)),
                _ => BruceId::Sha3_512(std::array::from_fn(|_| self.next() as u8)),
            }
        }
    }

    #[test]
    fn every_form_reads_back_and_the_fixed_forms_sort_as_the_values_do() {
        let mut random = Random(0x9e3779b97f4a7c15);
        let mut ids: Vec<BruceId> = (0..2000).map(|_| random.id()).collect();
        for id in &ids {
            assert_eq!(BruceId::parse_str(&id.canonical()), Ok(*id));
            assert_eq!(BruceId::parse_str(&id.canonical().to_lowercase()), Ok(*id));
            assert_eq!(BruceId::parse_str(&id.base64()), Ok(*id));
            if let Some(short) = id.short() {
                assert_eq!(BruceId::parse_str(&short), Ok(*id));
            }
        }
        ids.sort();
        let canonical: Vec<String> = ids.iter().map(BruceId::canonical).collect();
        let base64: Vec<String> = ids.iter().map(BruceId::base64).collect();
        assert!(canonical.windows(2).all(|pair| pair[0] <= pair[1]));
        assert!(base64.windows(2).all(|pair| pair[0] <= pair[1]));
    }

    #[test]
    fn a_literal_is_parsed_at_compile_time() {
        const REGISTRY: BruceId = BruceId::from_literal("1-000-000");
        assert_eq!(REGISTRY.short().unwrap(), "1-000-000");
    }

    #[test]
    fn json_holds_the_canonical_form_and_reads_any() {
        let id = BruceId::Base(VECTOR_BASE);
        assert_eq!(serde_json::to_string(&id).unwrap(), "\"00000000000000000ZJ70000058\"");
        assert_eq!(serde_json::from_str::<BruceId>("\"Z-J70-000-058\"").unwrap(), id);
        assert_eq!(
            serde_json::from_str::<BruceId>("\"E-------------2wIV---1c\"").unwrap(),
            id
        );
        assert!(serde_json::from_str::<BruceId>("\"Z-J70-000-05O\"").is_err());
    }

    #[test]
    fn a_literal_in_any_form_gives_its_canonical_form() {
        let canonical = "00000000000000000Z000000001";
        assert_eq!(canonical_literal("Z-000-000-001").unwrap(), canonical);
        assert_eq!(canonical_literal("z000000001").unwrap(), canonical);
        assert_eq!(canonical_literal(canonical).unwrap(), canonical);
        let base64 = BruceId::from_literal(canonical).base64();
        assert_eq!(canonical_literal(&base64).unwrap(), canonical);
        let error = canonical_literal("Z-000-000-00!").unwrap_err();
        assert!(error.starts_with("\"Z-000-000-00!\" is not a Bruce ID: "), "{error}");
    }
}
