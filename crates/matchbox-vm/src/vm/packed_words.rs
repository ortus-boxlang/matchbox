//! Serde encoding for the `u32` lists of a compiled program (its code and line table).
//!
//! The list is written as one byte string of LEB128 varints, the same bytes postcard would write for each
//! number, but read back in one tight loop instead of one serde call per number. A program has tens of
//! thousands of these numbers, so reading them this way takes a large share off decoding a native binary.
//!
//! Use it with `#[serde(with = "crate::vm::packed_words")]` on a `Vec<u32>` field.

use serde::de::{self, SeqAccess, Visitor};
use serde::{Deserializer, Serializer};
use std::fmt;

/// Writes `words` as one byte string of LEB128 varints.
///
/// # Errors
/// Fails only when the serializer does.
pub fn serialize<S: Serializer>(words: &[u32], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_bytes(&pack(words))
}

/// Reads a list written by [`serialize`].
///
/// # Errors
/// Fails when the bytes end inside a number or a number does not fit in 32 bits.
pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u32>, D::Error> {
    deserializer.deserialize_bytes(WordsVisitor)
}

/// Encodes `words` as LEB128 varints.
pub fn pack(words: &[u32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(words.len() * 2);
    for &word in words {
        let mut value = word;
        while value >= 0x80 {
            bytes.push((value as u8) | 0x80);
            value >>= 7;
        }
        bytes.push(value as u8);
    }
    bytes
}

/// Decodes LEB128 varints written by [`pack`].
///
/// # Errors
/// Returns a message when the bytes end inside a number or a number does not fit in 32 bits.
pub fn unpack(bytes: &[u8]) -> Result<Vec<u32>, &'static str> {
    // most words are one byte, so the byte count is a close upper bound
    let mut words = Vec::with_capacity(bytes.len());
    let mut value: u32 = 0;
    let mut shift = 0u32;
    for &byte in bytes {
        if shift == 28 && byte > 0x0f {
            return Err("packed word does not fit in 32 bits");
        }
        value |= u32::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            words.push(value);
            value = 0;
            shift = 0;
        } else {
            shift += 7;
        }
    }
    if shift != 0 {
        return Err("packed words end inside a number");
    }
    words.shrink_to_fit();
    Ok(words)
}

/// Accepts the byte string from binary formats and a list of byte values from self-describing ones.
struct WordsVisitor;

impl<'de> Visitor<'de> for WordsVisitor {
    type Value = Vec<u32>;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("packed LEB128 words")
    }

    fn visit_bytes<E: de::Error>(self, bytes: &[u8]) -> Result<Self::Value, E> {
        unpack(bytes).map_err(E::custom)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut bytes = Vec::with_capacity(seq.size_hint().unwrap_or(0));
        while let Some(byte) = seq.next_element::<u8>()? {
            bytes.push(byte);
        }
        unpack(&bytes).map_err(de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::{pack, unpack};

    #[test]
    fn round_trips_small_and_large_words() {
        let words = vec![0, 1, 127, 128, 300, 16_383, 16_384, 1 << 21, u32::MAX - 1, u32::MAX];
        assert_eq!(unpack(&pack(&words)).unwrap(), words);
    }

    #[test]
    fn writes_the_same_bytes_as_postcard_varints() {
        let words = [5u32, 200, 70_000];
        let mut expected = Vec::new();
        for word in words {
            expected.extend(postcard::to_allocvec(&word).unwrap());
        }
        assert_eq!(pack(&words), expected);
    }

    #[test]
    fn rejects_truncated_and_oversized_numbers() {
        assert!(unpack(&[0x80]).is_err());
        assert!(unpack(&[0xff, 0xff, 0xff, 0xff, 0x1f]).is_err());
    }

    #[test]
    fn round_trips_through_postcard_and_json() {
        #[derive(serde::Serialize, serde::Deserialize, PartialEq, Debug)]
        struct Holder {
            #[serde(with = "super")]
            words: Vec<u32>,
        }
        let holder = Holder { words: vec![1, 2, 300, 70_000] };
        let bytes = postcard::to_allocvec(&holder).unwrap();
        assert_eq!(postcard::from_bytes::<Holder>(&bytes).unwrap(), holder);
        let json = serde_json::to_string(&holder).unwrap();
        assert_eq!(serde_json::from_str::<Holder>(&json).unwrap(), holder);
    }
}
