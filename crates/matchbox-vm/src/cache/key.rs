//! Case-insensitive cache keys.

use std::hash::{Hash, Hasher};

/// A cache key. Equality and hashing ignore case, the original spelling is kept for display.
#[derive(Debug, Clone)]
pub struct CacheKey {
    /// The key as the caller spelled it.
    name: String,
    /// Lower-cased form used for equality and hashing, like BoxLang's `Key.nameNoCase`.
    folded: String,
}

impl CacheKey {
    /// Builds a key from any string.
    ///
    /// # Examples
    ///
    /// ```
    /// use matchbox_vm::cache::CacheKey;
    /// assert_eq!(CacheKey::new("Foo"), CacheKey::new("fOO"));
    /// assert_eq!(CacheKey::new("Foo").name(), "Foo");
    /// ```
    pub fn new(name: impl Into<String>) -> Self {
        let name = name.into();
        let folded = name.to_lowercase();
        Self { name, folded }
    }

    /// The key with the casing it was created with.
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl PartialEq for CacheKey {
    fn eq(&self, other: &Self) -> bool {
        self.folded == other.folded
    }
}

impl Eq for CacheKey {}

impl Hash for CacheKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.folded.hash(state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn map_keeps_first_inserted_spelling() {
        let mut map = HashMap::new();
        map.insert(CacheKey::new("Foo"), 1);
        map.insert(CacheKey::new("FOO"), 2);
        assert_eq!(map.len(), 1);
        let (key, value) = map.iter().next().unwrap();
        assert_eq!((key.name(), *value), ("Foo", 2));
    }
}
