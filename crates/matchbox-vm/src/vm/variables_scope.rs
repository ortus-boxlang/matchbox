//! Struct-style access to a `variables` scope, so the struct built-ins and member functions work on it.
//!
//! A `variables` scope is a [`VariablesScopeProxy`](super::VariablesScopeProxy): a class instance keeps its
//! variables in a map of its own, while the script-level scope is backed by the VM globals. The functions here read
//! and change either store through one interface; [`VM`]'s `struct_*` operations call them when the receiver is a scope.
use super::{VM, gc::GcObject};
use crate::types::BxValue;
use std::{cell::RefCell, collections::HashMap, rc::Rc};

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

    /// The names held by a `variables` scope. The script scope lists its globals, leaving out classes and
    /// interfaces, which BoxLang does not keep in `variables`.
    pub(super) fn variables_scope_keys(&self, (variables, script): &ScopeStore) -> Vec<String> {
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
    fn variables_scope_touch(&mut self, id: usize) {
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
    pub(super) fn variables_scope_put(&mut self, id: usize, store: &ScopeStore, key: &str, value: BxValue) {
        let key = key.to_lowercase();
        if store.1 {
            self.insert_global(key, value);
            return;
        }
        self.variables_scope_touch(id);
        store.0.borrow_mut().insert(key, value);
    }

    /// Removes `key` from the `variables` scope `id`; false when it is not there.
    pub(super) fn variables_scope_remove(&mut self, id: usize, store: &ScopeStore, key: &str) -> bool {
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
        self.variables_scope_touch(id);
        store.0.borrow_mut().remove(&key).is_some()
    }
}
