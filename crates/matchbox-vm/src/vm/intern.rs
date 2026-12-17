// Every struct key and global name goes through these maps: foldhash is several times faster than the default
// SipHash on short keys, and is still seeded at random.
use foldhash::HashMap;

pub type InternId = u32;

pub struct StringInterner {
    strings: Vec<String>,
    /// Each lowercase key, and each other spelling interned, to its id: a lookup by a spelling the program
    /// uses finds it without folding the case first.
    lookup: HashMap<String, InternId>,
    exact_lookup: HashMap<String, InternId>,
}

impl StringInterner {
    pub fn new() -> Self {
        StringInterner {
            strings: Vec::new(),
            lookup: HashMap::default(),
            exact_lookup: HashMap::default(),
        }
    }

    /// Intern a string: preserve the first casing seen for presentation,
    /// but use its lowercase form for deduplication (case-insensitivity).
    pub fn intern(&mut self, s: &str) -> InternId {
        // A direct hit is a lowercase key, or a spelling already seen here: neither can upgrade presentation.
        if let Some(&id) = self.lookup.get(s) {
            return id;
        }
        let lowered = s.to_lowercase();
        if let Some(&id) = self.lookup.get(&lowered) {
            if let Some(existing) = self.strings.get_mut(id as usize) {
                if existing == &lowered && s != lowered {
                    *existing = s.to_string();
                }
            }
            self.lookup.insert(s.to_string(), id);
            return id;
        }
        let id = self.strings.len() as InternId;
        self.strings.push(s.to_string());
        if s != lowered {
            self.lookup.insert(s.to_string(), id);
        }
        self.lookup.insert(lowered, id);
        id
    }

    /// Intern a key without case folding. Case-sensitive structs use this
    /// path so distinct spellings can occupy distinct shape fields. Exact IDs
    /// must stay separate from folded IDs whose presentation can be upgraded.
    pub fn intern_case_sensitive(&mut self, s: &str) -> InternId {
        if let Some(&id) = self.exact_lookup.get(s) {
            return id;
        }

        let id = self.strings.len() as InternId;
        self.strings.push(s.to_string());
        self.exact_lookup.insert(s.to_string(), id);
        id
    }

    /// Resolve an InternId back to its original casing string.
    pub fn resolve(&self, id: InternId) -> &str {
        &self.strings[id as usize]
    }

    /// Read-only lookup (no insert). Returns None if the string was never interned.
    pub fn get_id(&self, s: &str) -> Option<InternId> {
        self.lookup.get(s).copied().or_else(|| {
            // Already-folded ASCII misses cannot match a different lowercase key.
            if s.bytes().all(|byte| byte.is_ascii() && !byte.is_ascii_uppercase()) {
                return None;
            }
            self.lookup.get(&s.to_lowercase()).copied()
        })
    }

    pub fn get_exact_id(&self, s: &str) -> Option<InternId> {
        self.exact_lookup.get(s).copied()
    }
}

/// The intern id of each name constant a compiled program reads, filled the first time an instruction
/// reads it. Ids never change once given, so a program pays for hashing a name once instead of on
/// every run of the instruction that reads it. Each entry keeps its program alive, so the address
/// that keys it is never reused for another program while the entry exists.
#[derive(Default)]
pub struct NameIds {
    programs: HashMap<usize, (std::sync::Arc<crate::vm::chunk::ChunkProgram>, Vec<InternId>)>,
}

impl NameIds {
    const UNKNOWN: InternId = InternId::MAX;

    /// The id cached for constant `index` of `program`, if an earlier read stored one.
    #[inline]
    pub fn get(&self, program: &std::sync::Arc<crate::vm::chunk::ChunkProgram>, index: usize) -> Option<InternId> {
        let ids = &self.programs.get(&(std::sync::Arc::as_ptr(program) as usize))?.1;
        ids.get(index).copied().filter(|&id| id != Self::UNKNOWN)
    }

    /// Remembers that constant `index` of `program` interns to `id`.
    pub fn set(&mut self, program: &std::sync::Arc<crate::vm::chunk::ChunkProgram>, index: usize, id: InternId) {
        let entry = self
            .programs
            .entry(std::sync::Arc::as_ptr(program) as usize)
            .or_insert_with(|| (std::sync::Arc::clone(program), vec![Self::UNKNOWN; program.constants.len()]));
        if let Some(slot) = entry.1.get_mut(index) {
            *slot = id;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::StringInterner;

    #[test]
    fn name_ids_remember_each_constant_per_program() {
        use super::NameIds;
        use crate::vm::chunk::ChunkProgram;
        use std::sync::Arc;
        let mut first = ChunkProgram::default();
        first.constants = vec![crate::types::Constant::Null, crate::types::Constant::Null];
        let first = Arc::new(first);
        let second = Arc::new(ChunkProgram::default());
        let mut ids = NameIds::default();
        assert_eq!(ids.get(&first, 1), None);
        ids.set(&first, 1, 7);
        assert_eq!(ids.get(&first, 1), Some(7));
        assert_eq!(ids.get(&first, 0), None);
        assert_eq!(ids.get(&second, 1), None);
        // an index past the constants is ignored rather than stored
        ids.set(&first, 5, 9);
        assert_eq!(ids.get(&first, 5), None);
    }

    #[test]
    fn preserves_first_seen_spelling_while_matching_case_insensitively() {
        let mut interner = StringInterner::new();

        let id1 = interner.intern("acceptAllDevices");
        let id2 = interner.intern("acceptalldevices");

        assert_eq!(id1, id2);
        assert_eq!(interner.resolve(id1), "acceptAllDevices");
        assert_eq!(interner.get_id("ACCEPTALLDEVICES"), Some(id1));
    }

    #[test]
    fn upgrades_lowercase_spelling_when_mixed_case_arrives_later() {
        let mut interner = StringInterner::new();

        let id1 = interner.intern("acceptalldevices");
        let id2 = interner.intern("acceptAllDevices");

        assert_eq!(id1, id2);
        assert_eq!(interner.resolve(id1), "acceptAllDevices");
    }

    #[test]
    fn case_sensitive_interning_keeps_distinct_spellings() {
        let mut interner = StringInterner::new();

        let upper = interner.intern_case_sensitive("Name");
        let lower = interner.intern_case_sensitive("name");

        assert_ne!(upper, lower);
        assert_eq!(interner.resolve(upper), "Name");
        assert_eq!(interner.resolve(lower), "name");
        assert_eq!(interner.get_exact_id("Name"), Some(upper));
        assert_eq!(interner.get_exact_id("name"), Some(lower));
    }
}
