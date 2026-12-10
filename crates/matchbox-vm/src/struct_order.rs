//! The order in which BoxLang lists the keys of a struct.
//!
//! A BoxLang struct keeps its entries in a Java `ConcurrentHashMap` keyed by the lower case name, so a struct made with
//! `{ b: 2, a: 1 }` lists `a` before `b` and `{ name: 1, age: 2, boss: 3, id: 4 }` lists `boss, id, name, age`. The order
//! follows from the hash of the key and the size of the table, not from the order the keys were added, and it changes
//! when the table grows. An `ordered` struct keeps insertion order instead and does not use this module.
//!
//! [`java_order`] reproduces that order by running the same table: 64 buckets to start with, a bucket holding its keys in
//! insertion order, and a table that doubles when it holds three quarters of its buckets in keys, splitting every bucket
//! the way `ConcurrentHashMap.transfer` does.

/// Java's `String.hashCode` of `text`: `31 * h + c` over its UTF-16 code units, wrapping at 32 bits.
fn java_string_hash(text: &str) -> i32 {
    text.encode_utf16().fold(0i32, |hash, unit| hash.wrapping_mul(31).wrapping_add(unit as i32))
}

/// The hash `ConcurrentHashMap` uses to pick a bucket for a key whose `hashCode` is `hash`: the high bits folded
/// into the low ones, with the sign bit cleared.
fn spread(hash: i32) -> u32 {
    let hash = hash as u32;
    (hash ^ (hash >> 16)) & 0x7fff_ffff
}

/// The positions of `keys` in the order BoxLang lists them, given the keys in the order they were added.
///
/// Keys are compared by their lower case form, as BoxLang does, and are expected to be distinct. The result holds each
/// position of `keys` once: the first element is the position of the key listed first.
///
/// # Examples
///
/// ```
/// use matchbox_vm::struct_order::java_order;
///
/// // `{ b: 2, a: 1, c: 3 }` lists a, b, c.
/// assert_eq!(java_order(&["b", "a", "c"]), [1, 0, 2]);
/// // `{ name: 1, age: 2, boss: 3, id: 4 }` lists boss, id, name, age.
/// assert_eq!(java_order(&["name", "age", "boss", "id"]), [2, 3, 0, 1]);
/// // Case does not matter.
/// assert_eq!(java_order(&["Zeta", "ALPHA", "mid"]), [2, 1, 0]);
/// assert!(java_order(&[]).is_empty());
/// ```
pub fn java_order(keys: &[&str]) -> Vec<usize> {
    /// A key in a bucket: its spread hash and its position in `keys`.
    #[derive(Clone, Copy)]
    struct Entry {
        hash: u32,
        position: usize,
    }
    // `new ConcurrentHashMap(32)` sizes its table to 64 buckets, and grows it when a put brings it to 48 keys.
    let mut table: Vec<Vec<Entry>> = vec![Vec::new(); 64];
    let mut threshold = 48;
    for (position, key) in keys.iter().enumerate() {
        let hash = spread(java_string_hash(&key.to_lowercase()));
        let bucket = hash as usize & (table.len() - 1);
        table[bucket].push(Entry { hash, position });
        while position + 1 >= threshold {
            let size = table.len();
            let mut grown: Vec<Vec<Entry>> = vec![Vec::new(); size * 2];
            for (index, bucket) in table.iter().enumerate() {
                if bucket.is_empty() {
                    continue;
                }
                // The tail of the bucket that all falls on one side stays in order; the entries before it are moved
                // to the front of their side one at a time, which reverses them.
                let side = |entry: &Entry| entry.hash as usize & size;
                let mut run_side = side(&bucket[0]);
                let mut last_run = 0;
                for (at, entry) in bucket.iter().enumerate().skip(1) {
                    if side(entry) != run_side {
                        run_side = side(entry);
                        last_run = at;
                    }
                }
                let (mut low, mut high): (Vec<Entry>, Vec<Entry>) = if run_side == 0 { (bucket[last_run..].to_vec(), Vec::new()) } else { (Vec::new(), bucket[last_run..].to_vec()) };
                for entry in &bucket[..last_run] {
                    if side(entry) == 0 {
                        low.insert(0, *entry);
                    } else {
                        high.insert(0, *entry);
                    }
                }
                grown[index] = low;
                grown[index + size] = high;
            }
            table = grown;
            threshold = table.len() / 4 * 3;
        }
    }
    table.iter().flatten().map(|entry| entry.position).collect()
}
