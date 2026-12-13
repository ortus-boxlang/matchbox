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

    /// Returns the metadata with a `path` key that holds `path`, replacing one the caller gave.
    ///
    /// BoxLang's `FileSystemStore` does this to the metadata of every entry it writes, so the file
    /// of an entry shows in `getCachedObjectMetadata().metadata.path`. A value that is not a
    /// struct comes back unchanged.
    fn with_path(self, path: &str) -> Self;
}

impl Persist for PortableValue {
    fn encode(&self) -> Result<Vec<u8>, String> {
        postcard::to_allocvec(self).map_err(|e| e.to_string())
    }

    fn decode(bytes: &[u8]) -> Result<Self, String> {
        postcard::from_bytes(bytes).map_err(|e| e.to_string())
    }

    fn with_path(self, path: &str) -> Self {
        match self {
            PortableValue::Struct { ordered, case_sensitive, mut entries } => {
                let same = |key: &str| if case_sensitive { key == "path" } else { key.eq_ignore_ascii_case("path") };
                match entries.iter_mut().find(|(key, _)| same(key)) {
                    Some((_, value)) => *value = PortableValue::Str(path.to_string()),
                    None => entries.push(("path".to_string(), PortableValue::Str(path.to_string()))),
                }
                PortableValue::Struct { ordered, case_sensitive, entries }
            }
            other => other,
        }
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

    fn with_path(self, _: &str) -> Self {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A struct of text values in the order given.
    fn record(entries: &[(&str, &str)]) -> PortableValue {
        let entries = entries.iter().map(|(k, v)| (k.to_string(), PortableValue::Str(v.to_string()))).collect();
        PortableValue::Struct { ordered: false, case_sensitive: false, entries }
    }

    #[test]
    fn with_path_adds_or_replaces_the_path_key_of_a_struct() {
        assert_eq!(record(&[("a", "1")]).with_path("/x/k.cache"), record(&[("a", "1"), ("path", "/x/k.cache")]));
        assert_eq!(record(&[("Path", "mine"), ("a", "1")]).with_path("/x/k.cache"), record(&[("Path", "/x/k.cache"), ("a", "1")]));
        assert_eq!(PortableValue::Int(5).with_path("/x/k.cache"), PortableValue::Int(5));
    }
}
