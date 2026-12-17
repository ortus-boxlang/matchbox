//! The one base every scope goes through.
//!
//! BoxLang scopes are structs, so a scope answers the struct member functions (`keyExists`, `count`, `each`,
//! `filter` and the rest). [`VM::scope_member_bif`] is the single member table; the member dispatch calls it for
//! heap structs (`local`, `arguments`, `request`, `server`, the web scopes) and for scopes the VM backs with
//! something else. Only the `variables` scope is backed otherwise: a [`VariablesScopeProxy`](super::VariablesScopeProxy)
//! over a class instance's variables map, or over the VM globals for the script. The key operations here
//! (`scope_keys`, `scope_put`, `scope_remove`) read and change either store, and the VM's `struct_*` operations call
//! them when the receiver is such a scope. `this` is a class instance, not a scope of this kind, as in BoxLang.
use super::{VM, gc::GcObject};
use crate::types::{BxStruct, BxVM};
use crate::types::BxValue;
use foldhash::HashMap;
use std::{cell::RefCell, rc::Rc};

/// The store behind a `variables` scope, and whether it is the script scope (backed by the VM globals).
pub(super) type ScopeStore = (Rc<RefCell<HashMap<String, BxValue>>>, bool);

/// Globals that are scopes of the VM rather than variables of the script.
const SYSTEM_SCOPES: [&str; 2] = ["server", "request"];

impl VM {
    /// The script variable `key` (lower case), or `None`. The VM globals also hold the native built-in functions, the
    /// system scopes and the VM's own bookkeeping, which BoxLang does not keep in `variables`, so they are not
    /// variables. The prelude functions (built-ins written in BoxLang) are compiled into the program like the
    /// script's own functions and cannot be told apart, so a scope listing includes the ones the program uses.
    pub(super) fn script_variable(&self, key: &str) -> Option<BxValue> {
        if self.global_bifs.contains(key) || SYSTEM_SCOPES.contains(&key) || key.starts_with("__mb_") {
            return None;
        }
        self.get_global(key)
    }

    /// A new, empty struct that is the scope `kind`, so it answers the scope members and names itself in the final-key
    /// messages (BoxLang's `new LocalScope()`, `new ArgumentsScope()` and the like).
    pub(super) fn scope_new(&mut self, kind: crate::types::ScopeKind) -> usize {
        let id = self.struct_new();
        if let GcObject::Struct(structure) = self.heap.get_mut(id) {
            structure.scope = Some(kind);
        }
        id
    }

    /// `BaseScope.getLockName()`: the scope's name followed by a number that is unique to the scope instance and
    /// stable for as long as it lives, so the same scope always names the same lock. `None` when `id` is not a scope.
    /// The script `variables` scope is one scope, whatever number of proxies reach it.
    pub(super) fn scope_lock_name(&self, id: usize) -> Option<String> {
        match self.heap.get_opt(id)? {
            GcObject::Struct(BxStruct { scope: Some(kind), .. }) => Some(format!("{}{id}", kind.name())),
            GcObject::NativeObject(_) => {
                let (variables, script) = self.scope_store_of(id)?;
                let instance = if script { 0 } else { Rc::as_ptr(&variables) as usize };
                Some(format!("variables{instance}"))
            }
            _ => None,
        }
    }

    /// The names held by a `variables` scope. The script scope lists its globals, leaving out classes and
    /// interfaces, which BoxLang does not keep in `variables`.
    pub(super) fn scope_keys(&self, (variables, script): &ScopeStore) -> Vec<String> {
        if !*script {
            return variables.borrow().keys().cloned().collect();
        }
        self.global_names
            .iter()
            .filter(|(_, index)| {
                !matches!(
                    self.global_values[**index].as_gc_id().map(|id| self.heap.get(id)),
                    Some(GcObject::Class(_) | GcObject::Interface(_))
                )
            })
            .map(|(&name, _)| self.interner.resolve(name))
            .filter(|name| self.script_variable(&name.to_lowercase()).is_some())
            .map(str::to_string)
            .collect()
    }

    /// Marks the class instance behind a non-script `variables` scope dirty: the proxy changes a map the instance
    /// shares, which the incremental collector would otherwise miss.
    fn scope_touch(&mut self, id: usize) {
        let owner = match self.heap.get(id) {
            GcObject::NativeObject(object) => object
                .borrow()
                .native_data("matchbox.variables_scope")
                .and_then(|pointer| unsafe { (*(pointer as *const super::VariablesScopeProxy)).owner }),
            _ => None,
        };
        if let Some(owner) = owner {
            let _ = self.heap.get_mut(owner);
        }
    }

    /// Stores `value` under `key` in the `variables` scope `id`.
    pub(super) fn scope_put(&mut self, id: usize, store: &ScopeStore, key: &str, value: BxValue) {
        let key = key.to_lowercase();
        if store.1 {
            self.insert_global(key, value);
            return;
        }
        self.scope_touch(id);
        store.0.borrow_mut().insert(key, value);
    }

    /// Removes `key` from the `variables` scope `id`; false when it is not there.
    pub(super) fn scope_remove(&mut self, id: usize, store: &ScopeStore, key: &str) -> bool {
        let key = key.to_lowercase();
        if store.1 {
            let Some(name) = self.interner.get_id(&key) else { return false };
            let removed = self.global_names.remove(&name).is_some();
            if removed {
                // Cached global slots would still read the removed value: invalidate them.
                self.global_namespace = super::next_global_namespace();
            }
            return removed;
        }
        self.scope_touch(id);
        store.0.borrow_mut().remove(&key).is_some()
    }

    /// The built-in behind a scope member call such as `keyExists`, `count` or `each`; `name` is lower case.
    /// Structs and every scope (`variables`, `local`, `arguments`, `request`, `server`, the web scopes) resolve their
    /// members here, because BoxLang scopes are structs. `this` is a class instance and has no such members.
    pub(super) fn scope_member_bif(name: &str) -> Option<String> {
        match name {
                    "len" | "count" => Some("len".to_string()),
                     "tostring" => Some("tostring".to_string()),
                    "exists" | "keyexists" => Some("structkeyexists".to_string()),
                     "find" => Some("structfind".to_string()),
                     "append" => Some("structappend".to_string()),
                     "isempty" => Some("structisempty".to_string()),
                     "each" => Some("structeach".to_string()),
                     "tojson" => Some("serializejson".to_string()),
                     "tomodifiable" => Some("tomodifiable".to_string()),
                     "tounmodifiable" => Some("tounmodifiable".to_string()),
                     "duplicate" => Some("duplicate".to_string()),
                    "iscasesensitive" => Some("structiscasesensitive".to_string()),
                    "isordered" => Some("structisordered".to_string()),
                    "equals" => Some("structequals".to_string()),
                    "getmetadata" => Some("structgetmetadata".to_string()),
                    "toquerystring" => Some("structtoquerystring".to_string()),
                    "tosorted" => Some("structtosorted".to_string()),
                    "keytranslate" => Some("structkeytranslate".to_string()),
                     "findkey" => Some("structfindkey".to_string()),
                     "keyset" => Some("structkeyset".to_string()),
                     "valueset" => Some("structvalueset".to_string()),
                    "clear" => Some("structclear".to_string()),
                    "copy" => Some("structcopy".to_string()),
                    "delete" => Some("structdelete".to_string()),
                    "every" => Some("structevery".to_string()),
                    "filter" => Some("structfilter".to_string()),
                    "findvalue" => Some("structfindvalue".to_string()),
                    "hash" => Some("hash".to_string()),
                    "insert" => Some("structinsert".to_string()),
                    "keyarray" => Some("structkeyarray".to_string()),
                    "keylist" => Some("structkeylist".to_string()),
                    "map" => Some("structmap".to_string()),
                    "none" => Some("structnone".to_string()),
                    "reduce" => Some("structreduce".to_string()),
                    "some" => Some("structsome".to_string()),
                    "sort" => Some("structsort".to_string()),
                    "update" => Some("structupdate".to_string()),
                    "valuearray" => Some("structvaluearray".to_string()),
                    // The methods of BoxLang's Struct class.
                    "get" | "getraw" => Some("__bxstructget".to_string()),
                    "getordefault" => Some("__bxstructgetordefault".to_string()),
                    "put" => Some("__bxstructput".to_string()),
                    "putifabsent" => Some("__bxstructputifabsent".to_string()),
                    "tryputifabsent" => Some("__bxstructtryputifabsent".to_string()),
                    "putall" | "addall" => Some("__bxstructputall".to_string()),
                    "remove" => Some("__bxstructremove".to_string()),
                    "containskey" => Some("structkeyexists".to_string()),
                    "containsvalue" => Some("__bxstructcontainsvalue".to_string()),
                    "size" => Some("structcount".to_string()),
                    "values" => Some("structvaluearray".to_string()),
                    "getkeys" | "getkeysasstrings" => Some("structkeyarray".to_string()),
                    "getlockname" => Some("__bxscopelockname".to_string()),
                    "gettype" => Some("__bxstructgettype".to_string()),
                    "getboxtypename" => Some("__bxstructtypename".to_string()),
                    "issoftreferenced" => Some("__bxstructissoftreferenced".to_string()),
                    "getasstring" => Some("__bxstructgetasstring".to_string()),
                    "getasnumber" => Some("__bxstructgetasnumber".to_string()),
                    "getasboolean" => Some("__bxstructgetasboolean".to_string()),
                    "getasarray" => Some("__bxstructgetasarray".to_string()),
                    "getasstruct" => Some("__bxstructgetasstruct".to_string()),
                    "getasquery" => Some("__bxstructgetasquery".to_string()),
                    "getasdatetime" => Some("__bxstructgetasdatetime".to_string()),
                    _ => None,
                }
    }
}
