//! Checked script assignment for host-backed struct scopes; host population remains side-effect-free.
use super::{
    VM,
    gc::{GcObject, RootedValue},
};
use std::rc::Rc;
use crate::types::{BxVM, BxValue, NativeCallback};
/// A BoxLang closure observing changes to one struct, optionally limited to a single key.
#[derive(Clone)]
pub(super) struct ChangeListener {
    key: Option<String>,
    callback: BxValue,
    // Roots keep the closure alive for as long as the listener is registered.
    _callback_root: Rc<RootedValue>,
}

/// Listeners for one struct. The `_target_root` keeps the struct itself alive so its heap id is never reused.
#[derive(Clone)]
pub(super) struct ChangeListeners {
    listeners: Vec<ChangeListener>,
    _target_root: Rc<RootedValue>,
}

impl VM {
    /// Whether assignments to this struct must take the checked slow path.
    #[inline]
    pub(super) fn struct_observed(&self, id: usize) -> bool {
        self.struct_assignment_hooks.contains_key(&id)
            || (!self.change_listeners.is_empty()
                && self.change_listeners.contains_key(&id)
                // Listeners on an instance watch its `variables` scope, not its members.
                && matches!(self.heap.get_opt(id), Some(GcObject::Struct(_) | GcObject::Array(_))))
    }

    /// Whether a mutation of this array must notify listeners.
    #[inline]
    pub(super) fn array_observed(&self, id: usize) -> bool {
        !self.change_listeners.is_empty() && self.change_listeners.contains_key(&id)
    }

    /// Script `array[ index ] = value` on an observed array. `index` is 1-based.
    pub(super) fn assign_array_index(&mut self, id: usize, index: BxValue, value: BxValue) -> Result<(), String> {
        if !index.is_number() && !index.is_int() {
            return Err("Array index must be a number".to_string());
        }
        let position = index.as_number();
        if position < 1.0 {
            return Err("Array index must be 1-based".to_string());
        }
        self.array_set(id, position as usize - 1, value)
    }

    pub(super) fn add_change_listener(
        &mut self,
        id: usize,
        key: Option<String>,
        callback: BxValue,
    ) -> Result<(), String> {
        if !matches!(self.heap.get_opt(id), Some(GcObject::Struct(_) | GcObject::Array(_) | GcObject::Instance(_))) {
            return Err("Change listeners require a struct, an array or a class variables scope".into());
        }
        if !callback.as_gc_id().is_some_and(|callback_id| {
            matches!(
                self.heap.get_opt(callback_id),
                Some(GcObject::CompiledFunction(_) | GcObject::NativeFunction(_) | GcObject::NativeCallback(_))
            )
        }) {
            return Err("A change listener must be a function".into());
        }
        let callback_root = self.heap.retain_value(callback)?;
        let listener = ChangeListener {
            key: key.map(|key| key.to_ascii_lowercase()),
            callback,
            _callback_root: callback_root,
        };
        if let Some(existing) = self.change_listeners.get_mut(&id) {
            // One listener per key, as in BoxLang: registering again for the same key replaces it.
            existing.listeners.retain(|registered| registered.key != listener.key);
            existing.listeners.push(listener);
        } else {
            let target_root = self.heap.retain_value(BxValue::new_ptr(id))?;
            self.change_listeners.insert(
                id,
                ChangeListeners { listeners: vec![listener], _target_root: target_root },
            );
        }
        Ok(())
    }

    /// Runs the listeners matching `key`. Each receives ( key, newValue, oldValue, struct ) and the
    /// last returned value is what gets stored, as in BoxLang.
    /// `removeChangeListener( key )`: drop the listener registered for that key.
    pub(super) fn drop_change_listener(&mut self, id: usize, key: &str) {
        let lowered = key.to_ascii_lowercase();
        let now_empty = self.change_listeners.get_mut(&id).is_some_and(|registered| {
            registered.listeners.retain(|listener| listener.key.as_deref() != Some(lowered.as_str()));
            registered.listeners.is_empty()
        });
        if now_empty {
            self.change_listeners.remove(&id);
        }
    }

    pub(super) fn notify_change_listeners(
        &mut self,
        id: usize,
        key: &str,
        new_value: BxValue,
        old_value: BxValue,
    ) -> Result<BxValue, String> {
        let Some(registered) = self.change_listeners.get(&id) else {
            return Ok(new_value);
        };
        let lowered = key.to_ascii_lowercase();
        // A listener registered for this exact key wins; the catch-all listener is only the fallback.
        let matching: Vec<BxValue> = registered
            .listeners
            .iter()
            .find(|listener| listener.key.as_deref() == Some(lowered.as_str()))
            .or_else(|| registered.listeners.iter().find(|listener| listener.key.is_none()))
            .map(|listener| listener.callback)
            .into_iter()
            .collect();
        let mut value = new_value;
        for callback in matching {
            let name = BxValue::new_ptr(self.string_new(key.into()));
            let _name = self.heap.retain_value(name)?;
            let _value = self.heap.retain_value(value)?;
            let _old = self.heap.retain_value(old_value)?;
            let target = BxValue::new_ptr(id);
            value = self
                .call_function_value_named(callback, vec![name, value, old_value, target], None)
                .map_err(|error| error.to_string())?;
        }
        Ok(value)
    }

    /// Delete a key, telling listeners that it goes from its old value to null.
    pub fn remove_struct_key(&mut self, id: usize, key: &str) -> Result<bool, String> {
        if self.struct_key_is_final(id, key) {
            return Err(format!("Cannot delete final key [{key}] in scope [{}]", self.struct_scope_name(id)));
        }
        if self.change_listeners.contains_key(&id) && self.struct_key_exists(id, key) {
            let old = self.struct_get(id, key);
            self.notify_change_listeners(id, key, BxValue::new_null(), old)?;
        }
        Ok(self.struct_delete(id, key))
    }

    pub fn watch_struct_assignments(
        &mut self,
        id: usize,
        callback: NativeCallback,
    ) -> Result<(), String> {
        if !matches!(self.heap.get_opt(id), Some(GcObject::Struct(_))) {
            return Err("Assignment hooks require a struct".into());
        }
        let root = self.heap.retain_value(BxValue::new_ptr(id))?;
        self.struct_assignment_hooks.insert(id, (root, callback));
        Ok(())
    }
    /// Returns true for receivers whose bytecode stores must not use a shape-only fast path.
    pub(super) fn requires_checked_assignment(&self, id: usize) -> bool {
        self.struct_assignment_hooks.contains_key(&id)
            || matches!(self.heap.get_opt(id), Some(GcObject::Struct(scope)) if scope.final_keys.is_some())
    }

    /// Assigns a script-visible value, returning an error on a final key or failed observer.
    pub fn assign_struct(&mut self, id: usize, key: &str, value: BxValue) -> Result<(), String> {
        if self.struct_key_is_final(id, key) {
            let scope = self.struct_scope_name(id);
            // The read-only keys of the server scope fail with BoxLang's own message.
            if scope.eq_ignore_ascii_case("server") {
                return Err(format!("Cannot modify key {key} in server scope"));
            }
            return Err(format!("Cannot reassign final key [{key}] in scope [{scope}]"));
        }
        let value = if let Some((_, callback)) = self.struct_assignment_hooks.get(&id).cloned() {
            let _value = self.heap.retain_value(value)?;
            let name = BxValue::new_ptr(self.string_new(key.into()));
            let _name = self.heap.retain_value(name)?;
            self.invoke_callback(&callback, &[name, value])?
        } else {
            value
        };
        let value = if self.change_listeners.contains_key(&id) {
            let old = self.struct_get(id, key);
            self.notify_change_listeners(id, key, value, old)?
        } else {
            value
        };
        self.struct_set(id, key, value);
        Ok(())
    }
}
