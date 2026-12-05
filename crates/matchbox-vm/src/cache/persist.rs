//! Writing cache values down for stores that keep entries outside memory.

use super::portable::PortableValue;

/// A value a cache can write to bytes and read back. Stores that keep entries on disk need it.
pub trait Persist: Sized {
    /// Turns the value into bytes.
    ///
    /// # Errors
    ///
    /// Fails when the value cannot be written down, for example a live object.
    fn encode(&self) -> Result<Vec<u8>, String>;

    /// Reads a value back from bytes written by [`Persist::encode`].
    ///
    /// # Errors
    ///
    /// Fails when the bytes are damaged.
    fn decode(bytes: &[u8]) -> Result<Self, String>;
}

impl Persist for PortableValue {
    fn encode(&self) -> Result<Vec<u8>, String> {
        postcard::to_allocvec(self).map_err(|e| e.to_string())
    }

    fn decode(bytes: &[u8]) -> Result<Self, String> {
        postcard::from_bytes(bytes).map_err(|e| e.to_string())
    }
}

/// Test values: a number written as text.
#[cfg(test)]
impl Persist for i32 {
    fn encode(&self) -> Result<Vec<u8>, String> {
        Ok(self.to_string().into_bytes())
    }

    fn decode(bytes: &[u8]) -> Result<Self, String> {
        std::str::from_utf8(bytes).map_err(|e| e.to_string())?.parse().map_err(|e: std::num::ParseIntError| e.to_string())
    }
}
