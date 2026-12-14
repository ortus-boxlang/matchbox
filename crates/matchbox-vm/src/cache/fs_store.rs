//! `FileSystemStore`: one file per entry in a directory, BoxLang's store for caches that outlive a run.

use super::entry::CacheEntry;
use super::filter::KeyFilter;
use super::key::CacheKey;
use super::persist::Persist;
use super::store::{ObjectStore, StoreSettings};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

/// Extension of an entry file.
const FILE_EXTENSION: &str = ".cache";
/// Suffix of a file being written, renamed to its final name when complete.
const TEMP_SUFFIX: &str = ".tmp";
/// A temp file older than this was left behind by a crash and is removed at startup.
const ORPHANED_TEMP_FILE_AGE: Duration = Duration::from_secs(5 * 60);
/// Characters that cannot appear in a file name, written as `%XX`. `%` itself is one, so decoding is exact.
const ILLEGAL_FILE_NAME_CHARS: &str = "<>:\"/\\|?*%";

/// Makes names for temp files that no other writer of this process uses.
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// What is written to an entry file. The value and metadata are encoded by [`Persist`].
#[derive(Serialize, Deserialize)]
struct EntryRecord {
    /// Name of the cache that wrote the entry.
    cache_name: String,
    /// The key as the entry spells it.
    key: String,
    /// Seconds until the entry expires, 0 is eternal.
    timeout: i64,
    /// Seconds of idleness until the entry expires.
    last_access_timeout: i64,
    /// When the entry was written or its lifetime last restarted.
    created: DateTime<Utc>,
    /// When the entry was last read.
    last_accessed: DateTime<Utc>,
    /// Reads that counted as hits.
    hits: u64,
    /// The encoded value.
    value: Vec<u8>,
    /// The encoded metadata.
    metadata: Vec<u8>,
}

/// Keeps every entry in its own file, named after the lower-cased key.
///
/// Reading an entry reads its file again, so a value is always a fresh copy. Keys come back in
/// lower case because the file name is all the store keeps of them. A read never writes: the hit
/// counter and the access times are counted on the copy that was read and are lost with it, as in
/// BoxLang. Writing an entry adds the file's absolute `path` to the entry's metadata.
#[derive(Debug)]
pub struct FileSystemStore<V> {
    /// The absolute directory that holds the entry files.
    directory: PathBuf,
    /// Eviction and read behavior.
    settings: StoreSettings,
    /// The value type, which is only ever encoded and decoded.
    value: PhantomData<fn() -> V>,
}

impl<V: Clone + Persist> FileSystemStore<V> {
    /// Opens the store, creating the directory and removing temp files a crash left behind.
    ///
    /// # Errors
    ///
    /// Fails when `directory` is missing or cannot be created.
    pub fn new(settings: StoreSettings, directory: Option<&str>) -> Result<Self, String> {
        let directory = directory.ok_or("The FileSystemStore needs a directory property.")?;
        let directory = std::path::absolute(directory).map_err(|e| e.to_string())?;
        fs::create_dir_all(&directory).map_err(|e| format!("Cannot create the cache directory [{}]: {e}", directory.display()))?;
        let store = Self { directory, settings, value: PhantomData };
        store.purge_orphaned_temp_files();
        Ok(store)
    }

    /// Removes temp files older than [`ORPHANED_TEMP_FILE_AGE`]. Failures are ignored.
    fn purge_orphaned_temp_files(&self) {
        let Ok(items) = fs::read_dir(&self.directory) else { return };
        for item in items.flatten() {
            let path = item.path();
            let old = item
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|t| SystemTime::now().duration_since(t).is_ok_and(|age| age > ORPHANED_TEMP_FILE_AGE));
            if path.to_string_lossy().ends_with(TEMP_SUFFIX) && old {
                let _ = fs::remove_file(path);
            }
        }
    }

    /// The file of a key, which is named after the lower-cased key.
    fn path_of(&self, key: &str) -> PathBuf {
        self.directory.join(format!("{}{FILE_EXTENSION}", encode_key(&key.to_lowercase())))
    }

    /// The entry files in the directory, in no particular order.
    fn entry_files(&self) -> Vec<PathBuf> {
        let Ok(items) = fs::read_dir(&self.directory) else { return Vec::new() };
        items
            .flatten()
            .map(|i| i.path())
            .filter(|p| p.is_file() && p.file_name().is_some_and(|n| n.to_string_lossy().ends_with(FILE_EXTENSION)))
            .collect()
    }

    /// The key a file belongs to.
    fn key_of(path: &Path) -> String {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        decode_key(name.strip_suffix(FILE_EXTENSION).unwrap_or(&name))
    }

    /// Reads an entry file. A missing, empty or damaged file reads as no entry.
    fn read(&self, path: &Path) -> Option<CacheEntry<V>> {
        let record: EntryRecord = postcard::from_bytes(&fs::read(path).ok()?).ok()?;
        Some(CacheEntry {
            cache_name: record.cache_name,
            key: record.key,
            value: V::decode(&record.value).ok()?,
            metadata: V::decode(&record.metadata).ok()?,
            timeout: record.timeout,
            last_access_timeout: record.last_access_timeout,
            created: record.created,
            last_accessed: record.last_accessed,
            hits: record.hits,
        })
    }

    /// Writes an entry file by writing a temp file and renaming it, so a reader never sees half of one.
    fn write(&self, path: &Path, entry: &CacheEntry<V>) -> Result<(), String> {
        let record = EntryRecord {
            cache_name: entry.cache_name.clone(),
            key: entry.key.clone(),
            timeout: entry.timeout,
            last_access_timeout: entry.last_access_timeout,
            created: entry.created,
            last_accessed: entry.last_accessed,
            hits: entry.hits,
            value: entry.value.encode()?,
            metadata: entry.metadata.encode()?,
        };
        let bytes = postcard::to_allocvec(&record).map_err(|e| e.to_string())?;
        let temp = path.with_file_name(format!(
            "{}.{}.{}{TEMP_SUFFIX}",
            path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::write(&temp, bytes).map_err(|e| format!("Cannot write the cache file [{}]: {e}", temp.display()))?;
        fs::rename(&temp, path).map_err(|e| {
            let _ = fs::remove_file(&temp);
            format!("Cannot write the cache file [{}]: {e}", path.display())
        })
    }
}

/// Writes a key into a file name: illegal characters become `%XX`.
fn encode_key(key: &str) -> String {
    let mut out = String::with_capacity(key.len());
    for c in key.chars() {
        if (c as u32) < 0x20 || ILLEGAL_FILE_NAME_CHARS.contains(c) {
            out.push_str(&format!("%{:02X}", c as u32 & 0xFF));
        } else {
            out.push(c);
        }
    }
    out
}

/// Reads a key back from a file name written by [`encode_key`]. A `%` not followed by two hex digits stays as it is.
fn decode_key(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    let mut out = String::with_capacity(name.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '%'
            && i + 2 < chars.len() + 0
            && let (Some(hi), Some(lo)) = (chars[i + 1].to_digit(16), chars[i + 2].to_digit(16))
        {
            out.push(char::from_u32(hi << 4 | lo).unwrap_or('%'));
            i += 3;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

impl<V: Clone + Persist> ObjectStore<V> for FileSystemStore<V> {
    fn name(&self) -> &'static str {
        "FileSystemStore"
    }

    fn keeps_copies(&self) -> bool {
        true
    }

    fn get(&mut self, key: &CacheKey, now: DateTime<Utc>) -> Option<CacheEntry<V>> {
        let mut entry = self.read(&self.path_of(key.name()))?;
        entry.touch(now);
        if self.settings.reset_timeout_on_access {
            entry.reset_created(now);
        }
        // The counts stay on this copy and are never written back, as in BoxLang's FileSystemStore:
        // a read must not rewrite a file another process may be clearing or replacing.
        Some(entry)
    }

    fn get_quiet(&self, key: &CacheKey) -> Option<CacheEntry<V>> {
        self.read(&self.path_of(key.name()))
    }

    fn set(&mut self, key: CacheKey, entry: &mut CacheEntry<V>) -> Result<(), String> {
        let path = self.path_of(key.name());
        // BoxLang puts the file into the metadata of the entry it writes.
        entry.metadata = entry.metadata.clone().with_path(&path.to_string_lossy());
        self.write(&path, entry)
    }

    fn clear(&mut self, key: &CacheKey) -> Result<bool, String> {
        let path = self.path_of(key.name());
        if !path.exists() {
            return Ok(false);
        }
        fs::remove_file(&path).map_err(|e| format!("Cannot remove the cache file [{}]: {e}", path.display()))?;
        Ok(true)
    }

    /// Without a filter this empties the whole directory, whatever is in it, like BoxLang. With a
    /// filter it removes the matching entry files and always answers `true`.
    fn clear_all(&mut self, filter: Option<&KeyFilter>) -> Result<bool, String> {
        match filter {
            None => {
                let items = fs::read_dir(&self.directory).map_err(|e| e.to_string())?;
                for item in items.flatten() {
                    let path = item.path();
                    let removed = if path.is_dir() { fs::remove_dir_all(&path) } else { fs::remove_file(&path) };
                    removed.map_err(|e| format!("Cannot remove [{}]: {e}", path.display()))?;
                }
            }
            Some(f) => {
                for path in self.entry_files() {
                    if f.test(&CacheKey::new(Self::key_of(&path))) {
                        fs::remove_file(&path).map_err(|e| format!("Cannot remove the cache file [{}]: {e}", path.display()))?;
                    }
                }
            }
        }
        Ok(true)
    }

    fn keys(&self, filter: Option<&KeyFilter>) -> Vec<CacheKey> {
        self.entry_files()
            .iter()
            .map(|p| CacheKey::new(Self::key_of(p)))
            .filter(|k| filter.is_none_or(|f| f.test(k)))
            .collect()
    }

    fn lookup(&self, key: &CacheKey) -> bool {
        self.path_of(key.name()).exists()
    }

    fn size(&self) -> usize {
        self.entry_files().len()
    }

    fn entries(&self) -> Vec<CacheEntry<V>> {
        self.entry_files().iter().filter_map(|p| self.read(p)).collect()
    }

    fn evict(&mut self) -> Result<usize, String> {
        let entries = self.entries();
        let victims = self.settings.victims(&entries)?;
        for key in &victims {
            let path = self.path_of(key);
            fs::remove_file(&path).map_err(|e| format!("Cannot remove the cache file [{}]: {e}", path.display()))?;
        }
        Ok(victims.len())
    }

    fn shutdown(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::{EvictionPolicy, PortableValue};
    use chrono::TimeZone;

    fn t(s: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(1_000_000 + s, 0).unwrap()
    }

    /// A store in a fresh temp directory that is removed when the guard drops.
    struct Fixture {
        dir: PathBuf,
        store: FileSystemStore<i32>,
    }

    impl Fixture {
        fn new(policy: EvictionPolicy, evict_count: i32) -> Self {
            let dir = std::env::temp_dir().join(format!("matchbox-fs-store-{}-{}", std::process::id(), TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)));
            let settings = StoreSettings { evict_count, policy: Ok(policy), reset_timeout_on_access: false };
            let store = FileSystemStore::new(settings, dir.to_str()).unwrap();
            Self { dir, store }
        }

        fn put(&mut self, key: &str, value: i32, at: i64, timeout: i64) {
            let mut entry = CacheEntry::new("c", key, value, 0, timeout, 0, t(at)).unwrap();
            self.store.set(CacheKey::new(key), &mut entry).unwrap();
        }

        fn files(&self) -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(&self.dir).unwrap().flatten().map(|i| i.file_name().to_string_lossy().into_owned()).collect();
            names.sort();
            names
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    /// File names and keys as BoxLang writes them (oracle case 21).
    #[test]
    fn file_names_and_keys() {
        let mut f = Fixture::new(EvictionPolicy::Lru, 1);
        f.put("Key One", 1, 0, 3600);
        f.put("weird/key:name?", 2, 0, 3600);
        assert_eq!(f.files(), ["key one.cache", "weird%2Fkey%3Aname%3F.cache"]);
        let mut keys: Vec<String> = f.store.keys(None).iter().map(|k| k.name().to_string()).collect();
        keys.sort();
        assert_eq!(keys, ["key one", "weird/key:name?"]);
        assert_eq!(f.store.get_quiet(&CacheKey::new("KEY ONE")).unwrap().key, "Key One");
        assert!(f.store.lookup(&CacheKey::new("key ONE")));
        assert_eq!(decode_key(&encode_key("a%b/c")), "a%b/c");
        assert_eq!(decode_key("100%"), "100%");
    }

    /// A read counts on its own copy and writes nothing: the file keeps its bytes and its counters
    /// (oracle case 21, recorded from BoxLang 1.20, where the hits stay 0).
    #[test]
    fn a_get_counts_on_its_copy_and_writes_nothing() {
        let mut f = Fixture::new(EvictionPolicy::Lru, 1);
        f.put("k", 5, 0, 3600);
        let key = CacheKey::new("k");
        let before = fs::read(f.dir.join("k.cache")).unwrap();
        assert_eq!(f.store.get_quiet(&key).unwrap().hits, 0);
        f.store.get(&key, t(10));
        let e = f.store.get(&key, t(20)).unwrap();
        assert_eq!((e.hits, e.last_accessed, e.value), (1, t(20), 5), "the copy that was read is counted");
        assert_eq!(fs::read(f.dir.join("k.cache")).unwrap(), before, "the file is byte for byte the same");
        let stored = f.store.get_quiet(&key).unwrap();
        assert_eq!((stored.hits, stored.last_accessed), (0, t(0)));
    }

    /// BoxLang adds the file to the metadata of what it writes (case 21 and the probe on 1.20).
    #[test]
    fn a_write_puts_the_file_in_the_metadata() {
        let dir = std::env::temp_dir().join(format!("matchbox-fs-meta-{}", std::process::id()));
        let settings = StoreSettings { evict_count: 1, policy: Ok(EvictionPolicy::Lru), reset_timeout_on_access: false };
        let mut store = FileSystemStore::<PortableValue>::new(settings, dir.to_str()).unwrap();
        let empty = || PortableValue::Struct { ordered: false, case_sensitive: false, entries: Vec::new() };
        let mut entry = CacheEntry::new("c", "K", PortableValue::Int(1), empty(), 3600, 0, t(0)).unwrap();
        store.set(CacheKey::new("K"), &mut entry).unwrap();
        let file = dir.join("k.cache").to_string_lossy().into_owned();
        let PortableValue::Struct { entries, .. } = &entry.metadata else { panic!("metadata is a struct") };
        assert_eq!(entries, &[("path".to_string(), PortableValue::Str(file.clone()))], "the caller's entry has it too");
        let stored = store.get_quiet(&CacheKey::new("k")).unwrap();
        assert_eq!(stored.metadata, entry.metadata, "and so does the file");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn clear_and_clear_all() {
        let mut f = Fixture::new(EvictionPolicy::Lru, 1);
        for k in ["user_1", "user_2", "order_1"] {
            f.put(k, 1, 0, 3600);
        }
        let filter = KeyFilter::wildcard("user_*", true).unwrap();
        assert!(f.store.clear_all(Some(&filter)).unwrap());
        assert!(f.store.clear_all(Some(&filter)).unwrap(), "a filtered clearAll always answers true");
        assert_eq!(f.store.size(), 1);
        assert!(f.store.clear(&CacheKey::new("ORDER_1")).unwrap());
        assert!(!f.store.clear(&CacheKey::new("order_1")).unwrap());
        // clearAll empties the directory, other files and folders included
        f.put("a", 1, 0, 3600);
        fs::write(f.dir.join("notes.txt"), "x").unwrap();
        fs::create_dir(f.dir.join("sub")).unwrap();
        assert!(f.store.clear_all(None).unwrap());
        assert!(f.files().is_empty());
    }

    #[test]
    fn a_damaged_file_is_a_miss_and_a_write_heals_it() {
        let mut f = Fixture::new(EvictionPolicy::Lru, 1);
        f.put("k", 1, 0, 3600);
        fs::write(f.dir.join("k.cache"), [1, 2, 3, 4, 5]).unwrap();
        let key = CacheKey::new("k");
        assert!(f.store.get_quiet(&key).is_none());
        assert!(f.store.get(&key, t(1)).is_none());
        assert!(f.store.lookup(&key), "the file is still there");
        fs::write(f.dir.join("k.cache"), []).unwrap();
        assert!(f.store.get_quiet(&key).is_none());
        f.put("k", 2, 0, 3600);
        assert_eq!(f.store.get_quiet(&key).unwrap().value, 2);
    }

    #[test]
    fn eviction_removes_the_oldest_first_and_keeps_eternal_entries() {
        let mut f = Fixture::new(EvictionPolicy::Fifo, 2);
        f.put("keep", 1, 0, 0);
        f.put("a", 1, 1, 3600);
        f.put("b", 1, 2, 3600);
        f.put("c", 1, 3, 3600);
        assert_eq!(f.store.evict().unwrap(), 2);
        assert_eq!(f.files(), ["c.cache", "keep.cache"]);
    }

    #[test]
    fn the_directory_is_required_and_created() {
        let settings = StoreSettings { evict_count: 1, policy: Ok(EvictionPolicy::Lru), reset_timeout_on_access: false };
        assert_eq!(
            FileSystemStore::<i32>::new(settings.clone(), None).err().unwrap(),
            "The FileSystemStore needs a directory property."
        );
        let dir = std::env::temp_dir().join(format!("matchbox-fs-new-{}", std::process::id())).join("deep").join("er");
        FileSystemStore::<i32>::new(settings, dir.to_str()).unwrap();
        assert!(dir.is_dir());
        let _ = fs::remove_dir_all(dir.parent().unwrap().parent().unwrap());
    }
}
