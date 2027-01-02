pub mod box_string;
pub mod class_metadata;
pub mod shared;
pub mod value;

pub use self::shared::Shared;

#[cfg(test)]
mod macros_test;

use std::fmt;
use foldhash::HashMap;
use std::rc::Rc;
use std::cell::RefCell;
use std::sync::mpsc::Sender;
#[cfg(all(target_arch = "wasm32", feature = "js"))]
use std::sync::atomic::{AtomicU64, Ordering};
use serde::{Serialize, Deserialize};

use self::box_string::BoxString;

#[derive(Copy, Clone, PartialEq, Serialize, Deserialize)]
pub struct BxValue(u64);

impl BxValue {
    // ------------------------------------------------------------------------
    // Constants & Masks (NaN-Boxing)
    // ------------------------------------------------------------------------
    pub const TAGGED_BASE: u64 = 0xFFF0000000000000;
    pub const TAG_SHIFT: u64 = 48;
    pub const PAYLOAD_MASK: u64 = 0x0000FFFFFFFFFFFF;

    pub const TAG_INT: u64  = 0x8;
    pub const TAG_BOOL: u64 = 0x9;
    pub const TAG_NULL: u64 = 0xA;
    pub const TAG_PTR: u64  = 0xB;

    #[inline(always)]
    fn tag(tag: u64, payload: u64) -> u64 {        Self::TAGGED_BASE | (tag << Self::TAG_SHIFT) | payload
    }

    // ------------------------------------------------------------------------
    // Constructors
    // ------------------------------------------------------------------------
    #[inline]
    pub fn to_bits(self) -> u64 {
        self.0
    }

    #[inline]
    pub fn new_number(f: f64) -> Self {
        let bits = f.to_bits();
        if bits >= 0xFFF8000000000000 {
            Self(0x7FF8000000000000)
        } else {
            Self(bits)
        }
    }

    #[inline]
    pub fn new_int(i: i32) -> Self {
        Self(Self::tag(Self::TAG_INT, (i as u32) as u64))
    }

    /// An integer result: an `int` when it fits in 32 bits, and a number otherwise, so arithmetic that
    /// outgrows an `int` carries on in floating point (exact up to 2^53) instead of overflowing.
    ///
    /// # Examples
    ///
    /// ```
    /// use matchbox_vm::types::BxValue;
    /// assert!(BxValue::new_integer(2147483647).is_int());
    /// let big = BxValue::new_integer(2147483648);
    /// assert!(!big.is_int() && big.as_number() == 2147483648.0);
    /// ```
    #[inline]
    pub fn new_integer(i: i64) -> Self {
        match i32::try_from(i) {
            Ok(small) => Self::new_int(small),
            Err(_) => Self::new_number(i as f64),
        }
    }

    /// The result of arithmetic on two integers computed in floating point: an `int` when it is whole and fits
    /// in 32 bits, and a number otherwise.
    ///
    /// # Examples
    ///
    /// ```
    /// use matchbox_vm::types::BxValue;
    /// assert!(BxValue::new_whole(6.0).is_int());
    /// assert!(!BxValue::new_whole(4294967296.0).is_int());
    /// assert!(!BxValue::new_whole(0.5).is_int());
    /// ```
    #[inline]
    pub fn new_whole(n: f64) -> Self {
        if n.fract() == 0.0 && n >= f64::from(i32::MIN) && n <= f64::from(i32::MAX) {
            Self::new_int(n as i32)
        } else {
            Self::new_number(n)
        }
    }

    #[inline]
    pub fn new_bool(b: bool) -> Self {
        Self(Self::tag(Self::TAG_BOOL, b as u64))
    }

    #[inline]
    pub fn new_null() -> Self {
        Self(Self::tag(Self::TAG_NULL, 0))
    }

    #[inline]
    pub fn new_ptr(id: usize) -> Self {
        debug_assert!(id as u64 <= Self::PAYLOAD_MASK);
        Self(Self::tag(Self::TAG_PTR, id as u64))
    }

    // ------------------------------------------------------------------------
    // Predicates
    // ------------------------------------------------------------------------
    #[inline] pub fn is_float(&self) -> bool { self.0 < 0xFFF8000000000000 }
    #[inline] pub fn is_number(&self) -> bool { self.is_float() || self.is_int() }
    #[inline] pub fn is_int(&self) -> bool { (self.0 & !Self::PAYLOAD_MASK) == Self::tag(Self::TAG_INT, 0) }
    #[inline] pub fn is_bool(&self) -> bool { (self.0 & !Self::PAYLOAD_MASK) == Self::tag(Self::TAG_BOOL, 0) }
    #[inline] pub fn is_null(&self) -> bool { (self.0 & !Self::PAYLOAD_MASK) == Self::tag(Self::TAG_NULL, 0) }
    #[inline] pub fn is_ptr(&self) -> bool { (self.0 & !Self::PAYLOAD_MASK) == Self::tag(Self::TAG_PTR, 0) }

    // ------------------------------------------------------------------------
    // Extractors
    // ------------------------------------------------------------------------
    #[inline] pub fn as_number(&self) -> f64 { 
        if self.is_float() {
            f64::from_bits(self.0)
        } else if self.is_int() {
            self.as_int() as f64
        } else {
            f64::NAN
        }
    }
    #[inline] pub fn as_int(&self) -> i32 { self.0 as i32 }
    #[inline] pub fn as_bool(&self) -> bool { (self.0 & Self::PAYLOAD_MASK) != 0 }
    #[inline] pub fn as_gc_id(&self) -> Option<usize> {
        if self.is_ptr() {
            Some((self.0 & Self::PAYLOAD_MASK) as usize)
        } else {
            None
        }
    }
}

// ------------------------------------------------------------------------
// Interfaces
// ------------------------------------------------------------------------

pub trait BxVM {
    /// The current host's runtime service facade, also injected into module descriptors.
    fn box_runtime(&mut self) -> Result<BxValue, String> { Err("Runtime services unavailable on this host".into()) }
    fn current_chunk(&self) -> Option<Rc<RefCell<crate::vm::chunk::Chunk>>>;
    /// The mappings `expandPath` resolves through: application, module and configuration mappings.
    fn path_mappings(&self) -> Vec<crate::paths::PathMapping> { Vec::new() }
    fn current_receiver(&self) -> Option<BxValue>;
    fn execution_context(&mut self) -> Result<BxValue, String> { Err("Execution context unavailable".into()) }
    fn has_method_by_value(&self, _receiver: BxValue, _name: &str) -> bool { false }
    fn current_function_called_name(&self) -> String {
        String::new()
    }
    fn interpret_chunk(&mut self, chunk: crate::vm::chunk::Chunk) -> Result<BxValue, String>;
    /// Runs an included template (a chunk from `Compiler::compile_template`) in the scopes of the code that
    /// includes it, and returns when the template ends.
    ///
    /// # Errors
    /// Fails when the template throws, or when the host cannot run templates.
    fn run_template(&mut self, _chunk: crate::vm::chunk::Chunk) -> Result<BxValue, String> {
        Err("Templates are unavailable in this host".into())
    }
    fn interpret_chunk_with_receiver(&mut self, chunk: crate::vm::chunk::Chunk, receiver: Option<BxValue>) -> Result<BxValue, String> {
        if receiver.is_some() { return Err("Class-context templates are unavailable in this host".into()); }
        self.interpret_chunk(chunk)
    }
    fn spawn(&mut self, func: Rc<BxCompiledFunction>, args: Vec<BxValue>, priority: u8, chunk: Rc<RefCell<crate::vm::chunk::Chunk>>) -> BxValue;
    fn spawn_by_value(&mut self, func: &BxValue, args: Vec<BxValue>, priority: u8, chunk: Rc<RefCell<crate::vm::chunk::Chunk>>) -> Result<BxValue, String>;
    fn call_function_by_value(&mut self, func: &BxValue, args: Vec<BxValue>, chunk: Rc<RefCell<crate::vm::chunk::Chunk>>) -> Result<BxValue, String>;
    fn call_function_by_value_named(&mut self, _func: BxValue, _args: Vec<BxValue>, _names: Option<Vec<String>>) -> Result<BxValue, String> {
        Err("Context callable dispatch unavailable".into())
    }
    fn call_method_by_value(
        &mut self,
        receiver: BxValue,
        name: &str,
        args: Vec<BxValue>,
        _chunk: Rc<RefCell<crate::vm::chunk::Chunk>>,
    ) -> Result<BxValue, String> {
        let _ = (receiver, name, args);
        Err("Value does not support method invocation".to_string())
    }
    fn yield_fiber(&mut self);
    fn sleep(&mut self, ms: u64);
    fn get_root_shape(&self) -> u32;
    fn get_shape_index(&self, shape_id: u32, field_name: &str) -> Option<u32>;
    fn get_len(&self, id: usize) -> usize;
    fn is_array_value(&self, val: BxValue) -> bool;
    /// BoxLang boolean conversion (numbers, "true"/"false", "yes"/"no", empty and null are falsy).
    fn is_truthy(&self, val: BxValue) -> bool {
        val.as_bool()
    }
    fn is_struct_value(&self, val: BxValue) -> bool;
    fn is_string_value(&self, val: BxValue) -> bool;
    fn is_bytes(&self, val: BxValue) -> bool;
    fn type_name_from_value(&self, val: BxValue) -> Option<String>;
    /// `super.name( args )`: call the parent of `defining_class`'s `name` with `receiver` as `this`.
    fn call_super_method(&mut self, _receiver: BxValue, _defining_class: &str, _name: &str, _args: Vec<BxValue>, _names: Option<Vec<String>>) -> Result<BxValue, String> {
        Err("super is unavailable".into())
    }
    fn find_global_class_by_name(&self, type_name: &str) -> Option<Rc<RefCell<BxClass>>>;
    fn find_global_interface_by_name(&self, type_name: &str) -> Option<Rc<RefCell<BxInterface>>>;
    fn class_matches_type_name(&self, class: &Rc<RefCell<BxClass>>, type_name: &str) -> bool;
    fn value_matches_type_name(&self, val: BxValue, type_name: &str) -> bool;
    fn cast_value_to_type(&mut self, val: BxValue, type_name: &str) -> Result<BxValue, String>;
    fn bytes_new(&mut self, data: Vec<u8>) -> usize;
    fn bytes_len(&self, id: usize) -> usize;
    fn bytes_get(&self, id: usize, idx: usize) -> Result<u8, String>;
    fn bytes_set(&mut self, id: usize, idx: usize, value: u8) -> Result<(), String>;
    fn to_bytes(&self, val: BxValue) -> Result<Vec<u8>, String>;
    fn array_len(&self, id: usize) -> usize;
    fn array_push(&mut self, id: usize, val: BxValue);
    /// Append, running change listeners first. Use this where a script appends to a user array.
    fn array_push_checked(&mut self, id: usize, val: BxValue) -> Result<(), String> { self.array_push(id, val); Ok(()) }
    fn array_pop(&mut self, id: usize) -> Result<BxValue, String>;
    fn array_get(&self, id: usize, idx: usize) -> BxValue;
    fn array_set(&mut self, id: usize, idx: usize, val: BxValue) -> Result<(), String>;
    fn array_delete_at(&mut self, id: usize, idx: usize) -> Result<BxValue, String>;
    fn array_insert_at(&mut self, id: usize, idx: usize, val: BxValue) -> Result<(), String>;
    fn array_clear(&mut self, id: usize) -> Result<(), String>;
    fn array_new(&mut self) -> usize;
    fn range_values(&self, _id: usize) -> Option<Vec<BxValue>> {
        None
    }
    fn struct_len(&self, id: usize) -> usize;
    fn struct_new(&mut self) -> usize;
    /// Makes reading a key the struct does not have give an empty string, as BoxLang's `cgi` scope does.
    fn struct_set_empty_missing(&mut self, _id: usize) {}
    /// A struct that lists its keys in insertion order, as BoxLang's linked structs do (`structNew( "ordered" )`, the
    /// result of `jsonDeserialize()`, the row of a query).
    fn struct_new_ordered(&mut self) -> usize {
        self.struct_new_with_options(&["ordered".to_string()])
    }
    /// What a user defined function, closure or lambda declares: its name, access, parameters and annotations.
    /// `None` for any other value, and for a built-in function.
    fn function_info(&self, _value: BxValue) -> Option<FunctionInfo> { None }
    /// The metadata struct of a class instance, the same as its `$bx.meta`; `None` for any other value.
    fn instance_metadata(&mut self, _value: BxValue) -> Option<BxValue> { None }
    fn struct_new_with_options(&mut self, _options: &[String]) -> usize {
        self.struct_new()
    }
    fn struct_set(&mut self, id: usize, key: &str, val: BxValue);
    fn struct_assign(&mut self, id: usize, key: &str, val: BxValue) -> Result<(), String> { self.struct_set(id, key, val); Ok(()) }
    fn struct_get(&self, id: usize, key: &str) -> BxValue;
    /// Whether this scope binding is final. Ordinary structs have no final bindings.
    fn struct_key_is_final(&self, _id: usize, _key: &str) -> bool { false }
    /// The name of the scope this struct is (`"static"`, `"server"`, ...), as BoxLang prints it in scope messages;
    /// `"static"` for a struct that is not tagged, the only scope that has final keys.
    /// The lock name of the scope `id` (`BaseScope.getLockName()`), or `None` when it is not a scope.
    fn scope_lock_name(&self, _id: usize) -> Option<String> { None }
    /// The scope the running code reaches by the name `name` (`request`, `server`, `variables`, ...), as the heap
    /// id of the scope; `None` when there is no such scope here (`getScopeNearby`).
    fn named_scope(&mut self, _name: &str) -> Option<usize> { None }
    fn struct_scope_name(&self, _id: usize) -> &'static str { ScopeKind::Static.name() }
    /// Marks the struct `id` as the scope named `name` (see [`ScopeKind::from_name`]); an unknown name is ignored.
    /// Hosts call it for the scopes they fill: `url`, `form`, `cgi`, `cookie`, `session`, `application`.
    fn struct_set_scope(&mut self, _id: usize, _name: &str) {}
    fn struct_delete(&mut self, id: usize, key: &str) -> bool;
    /// Deletes a script-visible key, or returns an error if the binding is final.
    fn struct_remove(&mut self, id: usize, key: &str) -> Result<bool, String> {
        if self.struct_key_is_final(id, key) { return Err(format!("Cannot delete final key [{key}] in scope [{}]", self.struct_scope_name(id))); }
        Ok(self.struct_delete(id, key))
    }
    /// Register a change listener on a struct. `key` limits it to one key.
    fn register_change_listener(&mut self, _id: usize, _key: Option<String>, _listener: BxValue) -> Result<(), String> {
        Err("Change listeners are not supported by this VM".to_string())
    }
    /// `arrayDeleteAt()`: like `array_delete_at`, and notifies change listeners as BoxLang does.
    fn array_delete_at_observed(&mut self, id: usize, idx: usize) -> Result<BxValue, String> {
        self.array_delete_at(id, idx)
    }
    /// Remove the change listener registered for `key`.
    fn remove_change_listener(&mut self, _id: usize, _key: &str) -> Result<(), String> {
        Err("Change listeners are not supported by this VM".to_string())
    }
    /// `value.$bx.meta`
    fn bx_meta_struct(&mut self, _target: BxValue) -> Result<BxValue, String> {
        Err("$bx metadata is not supported by this VM".to_string())
    }
    /// `value.$bx.$class`
    fn bx_meta_class(&mut self, _target: BxValue) -> Result<BxValue, String> {
        Err("$bx metadata is not supported by this VM".to_string())
    }
    fn struct_key_exists(&self, id: usize, key: &str) -> bool;
    fn struct_key_array(&self, id: usize) -> Vec<String>;
    fn struct_clear(&mut self, id: usize);
    fn struct_get_shape(&self, id: usize) -> u32;
    fn struct_is_case_sensitive(&self, _id: usize) -> bool {
        false
    }
    fn struct_is_ordered(&self, _id: usize) -> bool {
        false
    }
    fn future_new(&mut self) -> BxValue;
    fn future_resolve(&mut self, future: BxValue, value: BxValue) -> Result<(), String>;
    fn future_reject(&mut self, future: BxValue, error: BxValue) -> Result<(), String>;
    fn future_schedule_resolve(&mut self, future: BxValue, value: BxValue) -> Result<(), String>;
    fn future_schedule_reject(&mut self, future: BxValue, error: BxValue) -> Result<(), String>;
    fn native_future_new(&mut self) -> NativeFutureHandle;
    fn future_on_error(&mut self, id: usize, handler: BxValue);
    fn future_on_success(&mut self, _id: usize, _handler: BxValue) {}
    /// Creates a future settled by the scheduler once `inputs` finish: all of them in order
    /// (`any` false) or the first one (`any` true).
    fn future_combine(&mut self, _inputs: Vec<BxValue>, _any: bool) -> Result<BxValue, String> {
        Err("Combining futures is not supported by this VM".to_string())
    }
    /// Creates a future derived from `source`: with `on_error` false it maps the value with `handler` (`then`) and
    /// passes a failure on; with `on_error` true it maps a failure into a value and passes a value on.
    fn future_derive(&mut self, _source: BxValue, _handler: BxValue, _on_error: bool) -> Result<BxValue, String> {
        Err("Deriving futures is not supported by this VM".to_string())
    }
    fn future_status(&self, _future: BxValue) -> Option<FutureStatus> {
        None
    }
    fn future_value(&self, _future: BxValue) -> Option<BxValue> {
        None
    }
    fn future_wait(&mut self, _future: BxValue) -> Result<BxValue, String> {
        Err("Future waiting is not supported".to_string())
    }
    fn mark_future_as_thread(&mut self, _future: BxValue) {}
    fn is_in_thread(&self) -> bool {
        false
    }
    fn retain_value(&mut self, _value: BxValue) -> Result<Rc<crate::vm::gc::RootedValue>, String> {
        Err("Value retention is not supported by this host".into())
    }
    fn read_retained_value(&self, _root: &crate::vm::gc::RootedValue) -> Result<BxValue, String> {
        Err("Value retention is not supported by this host".into())
    }
    /// Turns a JavaScript Promise into a future that settles when the Promise does.
    /// Only the browser VM supports this.
    #[cfg(all(target_arch = "wasm32", feature = "js"))]
    fn js_promise_to_future(&mut self, _promise: wasm_bindgen::JsValue) -> Result<BxValue, String> {
        Err("JavaScript promises are not supported by this host".into())
    }
    fn native_object_new(&mut self, obj: Rc<RefCell<dyn BxNativeObject>>) -> usize;
    fn native_object_data(&self, _value: BxValue, _kind: &str) -> Option<*mut std::ffi::c_void> { None }
    fn is_native_abort(&self, _message: &str) -> bool { false }
    /// Makes the error a native function is about to return with `message` surface as a BoxLang exception of
    /// `exception_type` with `detail`, instead of the generic `Application`. The function must then return
    /// `Err( message )` unchanged.
    fn raise_typed_exception(&mut self, _exception_type: &str, _message: &str, _detail: &str) -> Result<(), String> {
        Err("Typed exceptions are unsupported by this host".into())
    }
    fn raise_abort(&mut self, _kind: &str, _cause: Option<String>) -> String { "Abort control flow is unsupported by this host".into() }
    fn register_callback(&mut self, _name: &str, _callback: NativeCallback) -> Result<(), String> {
        Err("Native callbacks are not supported by this host".into())
    }
    fn native_object_call_method(&mut self, id: usize, name: &str, args: &[BxValue]) -> Result<BxValue, String>;
    fn resolve_class_reference(&mut self, _name: &str) -> Result<BxValue, String> { Err("Class resolution unavailable".into()) }
    /// Creates an instance of a class value without calling `init()` (BoxLang does not call it on
    /// the Application class).
    fn construct_class_without_init(&mut self, _class: BxValue) -> Result<BxValue, String> { Err("Class construction unavailable".into()) }
    /// Sets a variable in the `variables` scope of an object, the way BoxLang injects `scheduler` into a scheduler class.
    fn set_instance_variable_value(&mut self, _receiver: BxValue, _name: &str, _value: BxValue) -> Result<(), String> { Err("Instance variables unavailable".into()) }
    fn construct_native_class(&mut self, class_name: &str, args: &[BxValue]) -> Result<BxValue, String>;
    fn construct_box_class(&mut self, _class: BxValue, _args: Vec<BxValue>, _names: Option<Vec<String>>) -> Result<BxValue, String> {
        Err("BoxLang class construction unavailable".into())
    }
    fn instance_class_name(&self, receiver: BxValue) -> Result<String, String>;
    /// The `this` scope of an instance: each data member with its name as written, in the order it was
    /// first assigned. Methods are not members. A value that is not an instance has none.
    fn instance_properties(&self, _receiver: BxValue) -> Vec<(String, BxValue)> { Vec::new() }
    fn instance_variables_json(&self, receiver: BxValue) -> Result<serde_json::Value, String>;
    fn datetime_new(&mut self, dt: chrono::DateTime<chrono::Utc>) -> usize;
    fn datetime_new_with_timezone(&mut self, dt: chrono::DateTime<chrono::Utc>, _timezone: &str) -> usize {
        self.datetime_new(dt)
    }
    fn datetime_timezone(&self, _value: BxValue) -> Option<String> {
        None
    }
    /// The instant a datetime value stands for, or `None` when `value` is not a datetime.
    fn datetime_instant(&self, _value: BxValue) -> Option<chrono::DateTime<chrono::Utc>> {
        None
    }
    fn string_new(&mut self, s: String) -> usize;
    fn to_string(&self, val: BxValue) -> String;
    fn to_box_string(&self, val: BxValue) -> BoxString;
    /// Orders two values the way the `<` and `>` operators do.
    fn compare_values(&self, a: BxValue, b: BxValue) -> std::cmp::Ordering;
    /// Whether two values are equal the way `==` decides it. With `case_sensitive`, two strings that
    /// are neither numbers nor boolean words must also match in case, as in BoxLang's `arrayFind()`.
    fn values_equal(&self, a: BxValue, b: BxValue, case_sensitive: bool) -> bool;
    fn insert_global(&mut self, name: String, val: BxValue);
    fn append_interception_points(&mut self, _names: Vec<String>) -> Result<(), String> { Err("Interception unavailable".into()) }
    fn interception_points(&self) -> Vec<String> { Vec::new() }
    fn execution_components(&self) -> Result<Vec<BxValue>, String> { Err("Component context unavailable".into()) }
    fn component_names(&self) -> Vec<String> { Vec::new() }
    fn invoke_component(&mut self, _name: &str, _attributes: BxValue, _body: BxValue) -> Result<BxValue, String> { Err("Components unavailable".into()) }
    fn register_interceptor(&mut self, _target: BxValue) -> Result<(), String> { Err("Interception unavailable".into()) }
    /// Registers a function to be called with the data of each of the given events.
    fn register_interceptor_function(&mut self, _target: BxValue, _states: Vec<String>) -> Result<(), String> { Err("Interception unavailable".into()) }
    fn unregister_interceptor(&mut self, _target: BxValue) -> Result<(), String> { Err("Interception unavailable".into()) }
    /// Registers `target` in `pool`: a class instance listens to the methods that are points of that pool, a
    /// function or closure to each of `states`.
    fn register_interceptor_in(&mut self, _pool: InterceptionPool, _target: BxValue, _states: Vec<String>) -> Result<(), String> { Err("Interception unavailable".into()) }
    /// Removes the first entry of a class instance from each of `states` of `pool`, or from all states when empty.
    fn unregister_interceptor_in(&mut self, _pool: InterceptionPool, _target: BxValue, _states: Vec<String>) -> Result<(), String> { Err("Interception unavailable".into()) }
    /// Makes each of `names` an interception point of `pool`.
    fn append_interception_points_in(&mut self, _pool: InterceptionPool, _names: Vec<String>) -> Result<(), String> { Err("Interception unavailable".into()) }
    /// Calls the listeners of `pool` for the state `name`.
    fn announce_in(&mut self, _pool: InterceptionPool, _name: &str, _data: BxValue) -> Result<(), String> { Err("Interception unavailable".into()) }
    /// True when something listens for `name` in `pool`.
    fn has_interceptors_in(&self, _pool: InterceptionPool, _name: &str) -> bool { false }
    fn new_interceptor(&mut self, _class: &str, _properties: BxValue, _name: &str, _record: Option<BxValue>) -> Result<BxValue, String> { Err("Interception unavailable".into()) }
    fn announce(&mut self, _name: &str, _data: BxValue) -> Result<(), String> { Err("Interception unavailable".into()) }
    /// True when `message` is the error of an exception that is already being raised, such as one thrown
    /// by a callback the native function called. Such an error must be returned as it is.
    fn has_pending_exception(&self, _message: &str) -> bool { false }
    /// A new exception value of `exception_type` with `message` and `detail`, not thrown.
    fn exception_new(&mut self, exception_type: &str, message: &str, detail: &str) -> BxValue {
        let id = self.struct_new();
        for (key, text) in [("type", exception_type), ("message", message), ("detail", detail)] {
            let value = BxValue::new_ptr(self.string_new(text.to_string()));
            self.struct_set(id, key, value);
        }
        BxValue::new_ptr(id)
    }
    /// The BoxLang exception a callback threw, when a native call just failed with `message` because of it.
    /// Taking it means the error is handled and will not be rethrown.
    fn take_pending_exception(&mut self, _message: &str) -> Option<BxValue> { None }
    /// Makes `exception` the value thrown when the current native call returns `Err( message )`.
    ///
    /// # Errors
    /// Fails when the value cannot be kept alive, or the host has no exception support.
    fn raise_exception_value(&mut self, _exception: BxValue, _message: &str) -> Result<(), String> {
        Err("Exceptions are unavailable on this host".into())
    }
    /// True when something listens for the event, so a caller can skip building its data.
    fn has_interceptors(&self, _name: &str) -> bool { false }
    /// Registers a function to call once, when the program ends while other fibers (such as the tasks of a
    /// running scheduler) are still going, so a host can shut those down. Hosts without fibers ignore it.
    fn set_main_end_hook(&mut self, _hook: fn(&mut dyn BxVM)) {}
    /// Makes the program end when its main fiber ends, dropping the fibers still running (threads, futures and
    /// scheduler tasks), as a native process exits when its main thread dies. Hosts that outlive the program,
    /// such as a web server, leave it off and keep the fibers going.
    fn set_exit_when_main_ends(&mut self, _exit: bool) {}
    /// A handle for the fiber that is running, to [`interrupt`](BxVM::interrupt_fiber) it later from another
    /// fiber. `None` where there are no fibers.
    fn current_fiber_handle(&self) -> Option<usize> { None }
    /// Interrupts the fiber with `handle`: when it waits (`sleep`) it wakes and raises an exception with
    /// `message`, so its `catch` and `finally` run; a fiber that does not wait is not stopped, as a Java
    /// thread that never blocks is not. Returns whether the fiber exists.
    fn interrupt_fiber(&mut self, _handle: usize, _message: &str) -> bool { false }

    /// Returns a copy of the function `func` whose body also sees each `(name, value)` of `scope` as a
    /// variable (the `attributes` and `thread` scopes of a thread). The function's own variables win.
    ///
    /// # Errors
    /// Returns an error when `func` is not a compiled function.
    fn bind_scope(&mut self, _func: &BxValue, _scope: Vec<(String, BxValue)>) -> Result<BxValue, String> {
        Err("Fibers are not supported by this host".to_string())
    }
    /// Runs the other fibers until `future` is settled or `timeout_ms` milliseconds passed. Returns whether
    /// the future settled.
    ///
    /// # Errors
    /// Returns an error when another fiber's run fails fatally.
    fn future_wait_timeout(&mut self, _future: BxValue, _timeout_ms: u64) -> Result<bool, String> {
        Ok(true)
    }
    /// Settles the pending `future` once `timeout_ms` milliseconds have passed, counted from this call: with
    /// `complete_with` the future completes with that value, without it the future fails with a
    /// `TimeoutException`. A future that is settled by then is left alone.
    ///
    /// # Errors
    /// Returns an error when `future` is not a future or the host has no timers.
    fn future_timer_add(&mut self, _future: BxValue, _timeout_ms: u64, _complete_with: Option<BxValue>) -> Result<(), String> {
        Err("Future timeouts are not supported by this host".to_string())
    }
    /// Stops the fiber with `handle` for good and fails its future with `message`. Returns false when the
    /// fiber is not found, already finished, or is the one that runs now.
    fn terminate_fiber(&mut self, _handle: usize, _message: &str) -> bool { false }

    fn get_global_value(&self, _name: &str) -> Option<BxValue> {
        None
    }
    fn has_global_function(&self, name: &str) -> bool {
        self.get_global_value(name).is_some_and(|value| self.value_matches_type_name(value, "function"))
    }
    fn global_function_names(&self) -> Vec<String> {
        Vec::new()
    }
    /// The registered global functions with their parameters, in the order of [`BxVM::global_function_names`].
    fn global_function_descriptors(&self) -> Vec<FunctionDescriptor> {
        Vec::new()
    }
    fn soap_client_get(&self, _url: &str) -> Option<BxValue> {
        None
    }
    fn soap_client_set(&mut self, _url: String, _client: BxValue) {}
    fn resolve_query_source_path(&self, path: &[String]) -> Option<BxValue>;
    fn native_object_query_result(&self, id: usize) -> Option<crate::query::QueryResult>;
    fn native_object_query_columns(&self, id: usize) -> Option<Vec<crate::query::QueryColumn>>;
    fn native_object_query_row_count(&self, id: usize) -> Option<usize>;
    fn native_object_query_cell(&self, id: usize, row_idx: usize, col_idx: usize) -> Option<crate::query::SqlValue>;
    fn resolve_variable_path(&self, _path: &str) -> Option<BxValue> {
        None
    }
    fn get_cli_args(&self) -> Vec<String>;
    fn write_output(&mut self, s: &str);
    fn begin_output_capture(&mut self);
    fn end_output_capture(&mut self) -> Option<String>;
    fn suspend_gc(&mut self);
    fn resume_gc(&mut self);
    fn push_root(&mut self, val: BxValue);
    fn pop_root(&mut self);

    fn get_interner(&mut self) -> &mut crate::vm::intern::StringInterner;
    #[cfg(all(target_arch = "wasm32", feature = "js"))]
    fn js_to_bx_wasm(&mut self, val: wasm_bindgen::JsValue) -> BxValue;
}

pub type BxNativeFunction = fn(&mut dyn BxVM, &[BxValue]) -> Result<BxValue, String>;

/// The interception pool a registration or announcement works on. BoxLang announces the runtime's own events in
/// the `Global` pool and keeps a separate `Request` pool for the running request.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum InterceptionPool {
    /// The pool the runtime announces its events in.
    Global,
    /// The pool of the running request.
    Request,
}

impl InterceptionPool {
    /// Reads a `poolname` argument: `global` or `request`, in any case.
    ///
    /// # Examples
    ///
    /// ```
    /// use matchbox_vm::types::InterceptionPool;
    /// assert_eq!(InterceptionPool::from_name("Request"), Some(InterceptionPool::Request));
    /// assert_eq!(InterceptionPool::from_name("other"), None);
    /// ```
    pub fn from_name(name: &str) -> Option<Self> {
        if name.eq_ignore_ascii_case("global") {
            Some(Self::Global)
        } else if name.eq_ignore_ascii_case("request") {
            Some(Self::Request)
        } else {
            None
        }
    }
}

/// A native BIF: its function and its BoxLang parameters, in declaration order.
///
/// The VM uses `params` to map a named-argument call onto positional
/// arguments. A BIF with no parameters listed receives named arguments in
/// call order.
#[derive(Debug, Clone, Copy)]
pub struct NativeBif {
    /// The Rust function that implements the BIF.
    pub func: BxNativeFunction,
    /// The BIF's parameters, as BoxLang declares them.
    pub params: &'static [NativeParam],
}

impl NativeBif {
    /// Wraps a function that declares no parameters.
    pub fn positional(func: BxNativeFunction) -> Self {
        Self { func, params: &[] }
    }
}

/// One parameter of a global function as `getFunctionList()` reports it.
#[derive(Debug, Clone, PartialEq)]
pub struct FunctionParameter {
    /// The parameter name, in lower case.
    pub name: String,
    /// Whether a call must pass it: for a native built-in, whether it has no default; for a function written in
    /// BoxLang, whether it is among the required parameters.
    pub required: bool,
    /// The default value a native built-in declares; [`ParamDefault::None`] for a function written in BoxLang.
    pub default: ParamDefault,
}

/// One global function (built-in function) as `getFunctionList()` reports it.
#[derive(Debug, Clone, PartialEq)]
pub struct FunctionDescriptor {
    /// The registered name, in lower case.
    pub name: String,
    /// The declared parameters; empty for a built-in that declares none.
    pub parameters: Vec<FunctionParameter>,
}

/// One parameter of a [`NativeBif`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NativeParam {
    /// The lowercase parameter name. Named arguments match it case-insensitively.
    pub name: &'static str,
    /// The value a named call passes when it skips this parameter.
    pub default: ParamDefault,
}

/// The default value of a [`NativeParam`], as BoxLang declares it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ParamDefault {
    /// No default: a skipped parameter is null.
    None,
    /// A boolean default.
    Bool(bool),
    /// A whole-number default.
    Int(i64),
    /// A decimal default.
    Num(f64),
    /// A string default.
    Str(&'static str),
}

/// A native callable with owned context (for independently loaded plugins).
#[derive(Clone)]
pub struct NativeCallback {
    pub parameters: Vec<String>,
    pub callback: Rc<dyn Fn(&mut dyn BxVM, &[BxValue]) -> Result<BxValue, String>>,
}
impl fmt::Debug for NativeCallback {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.debug_tuple("NativeCallback").field(&self.parameters).finish() }
}


#[derive(Debug, Clone)]
pub enum NativeFutureValue {
    Null,
    Bool(bool),
    Int(i32),
    Number(f64),
    String(String),
    Bytes(Vec<u8>),
    Error { message: String },
}

pub enum NativeFutureMessage {
    Resolve {
        future: BxValue,
        value: NativeFutureValue,
    },
    Reject {
        future: BxValue,
        error: NativeFutureValue,
    },
    #[cfg(all(target_arch = "wasm32", feature = "js"))]
    ResolveWasmThunk {
        future: BxValue,
        thunk_id: u64,
    },
    Abandon {
        future: BxValue,
    },
}

pub struct NativeFutureHandle {
    future: BxValue,
    sender: Sender<NativeFutureMessage>,
    completed: bool,
}

impl NativeFutureHandle {
    pub fn new(future: BxValue, sender: Sender<NativeFutureMessage>) -> Self {
        Self {
            future,
            sender,
            completed: false,
        }
    }

    pub fn future(&self) -> BxValue {
        self.future
    }

    pub fn resolve(mut self, value: NativeFutureValue) -> Result<(), String> {
        self.completed = true;
        self.sender
            .send(NativeFutureMessage::Resolve {
                future: self.future,
                value,
            })
            .map_err(|_| "VM completion channel is closed".to_string())
    }

    pub fn reject(mut self, error: NativeFutureValue) -> Result<(), String> {
        self.completed = true;
        self.sender
            .send(NativeFutureMessage::Reject {
                future: self.future,
                error,
            })
            .map_err(|_| "VM completion channel is closed".to_string())
    }

    #[cfg(all(target_arch = "wasm32", feature = "js"))]
    pub fn resolve_wasm_thunk(mut self, thunk_id: u64) -> Result<(), String> {
        self.completed = true;
        self.sender
            .send(NativeFutureMessage::ResolveWasmThunk {
                future: self.future,
                thunk_id,
            })
            .map_err(|_| "VM completion channel is closed".to_string())
    }
}

impl Drop for NativeFutureHandle {
    fn drop(&mut self) {
        if !self.completed {
            let _ = self.sender.send(NativeFutureMessage::Abandon {
                future: self.future,
            });
        }
    }
}

#[cfg(all(target_arch = "wasm32", feature = "js"))]
pub type WasmFutureThunk = Box<dyn FnOnce(&mut dyn BxVM) -> Result<BxValue, String>>;

#[cfg(all(target_arch = "wasm32", feature = "js"))]
thread_local! {
    static WASM_FUTURE_THUNKS: RefCell<HashMap<u64, WasmFutureThunk>> = RefCell::new(HashMap::default());
}

#[cfg(all(target_arch = "wasm32", feature = "js"))]
static NEXT_WASM_FUTURE_THUNK_ID: AtomicU64 = AtomicU64::new(1);

#[cfg(all(target_arch = "wasm32", feature = "js"))]
pub fn register_wasm_future_thunk(thunk: WasmFutureThunk) -> u64 {
    let id = NEXT_WASM_FUTURE_THUNK_ID.fetch_add(1, Ordering::Relaxed);
    WASM_FUTURE_THUNKS.with(|registry| {
        registry.borrow_mut().insert(id, thunk);
    });
    id
}

#[cfg(all(target_arch = "wasm32", feature = "js"))]
pub(crate) fn take_wasm_future_thunk(id: u64) -> Option<WasmFutureThunk> {
    WASM_FUTURE_THUNKS.with(|registry| registry.borrow_mut().remove(&id))
}

/// The error a [`BxNativeObject::call_method`] returns when the call cannot finish yet, such as a socket read with no data.
///
/// The VM does not raise it. It puts the receiver and the arguments back on the stack, lets the other fibers run for a
/// moment, and makes the same call again. The fiber that made the call waits, and no other fiber does.
pub const WOULD_BLOCK: &str = "\u{1}matchbox:would-block";

pub trait BxNativeObject: fmt::Debug {
    /// Internal language unwind payload; unlike ordinary exceptions it bypasses catch clauses.
    fn abort_signal(&self) -> Option<crate::vm::AbortSignal> { None }
    /// Internal VM class-reference adapter; not part of the plugin C ABI.
    fn class_reference_target(&self) -> Option<BxValue> { None }
    fn class_reference_instance(&self) -> Option<BxValue> { None }
    fn has_method(&self, name: &str) -> bool { self.delegated_callback(name).is_some() }
    fn delegated_callback(&self, _name: &str) -> Option<NativeCallback> { None }
    fn native_data(&self, _kind: &str) -> Option<*mut std::ffi::c_void> { None }
    /// Text used when the object is converted to a string, `None` for the default debug form.
    fn display_string(&self) -> Option<String> { None }
    /// The number the object stands for in arithmetic and comparisons (a duration is its days), `None` when it is not
    /// a number.
    fn numeric_value(&self) -> Option<f64> { None }
    fn get_property(&self, name: &str) -> BxValue;
    /// Internal opt-in: pure, allocation-free scalar reads; no callbacks, GC
    /// values, interior mutation or VM access. Unknown fields must decline.
    fn readonly_jit_property(&self, _name: &str) -> Option<BxValue> { None }
    fn is_readonly(&self) -> bool { false }
    /// Estimated new Rust-owned bytes charged when this wrapper is allocated.
    /// Shared-owner views charge zero; this is GC pressure, not live-heap accounting.
    fn external_allocation_bytes(&self) -> usize { 0 }
    fn set_property(&mut self, name: &str, value: BxValue);
    fn call_method(&mut self, vm: &mut dyn BxVM, id: usize, name: &str, args: &[BxValue]) -> Result<BxValue, String>;
    fn query_result(&self) -> Option<crate::query::QueryResult> {
        None
    }
    fn query_columns(&self) -> Option<Vec<crate::query::QueryColumn>> {
        self.query_result().map(|result| result.columns)
    }
    fn query_row_count(&self) -> Option<usize> {
        self.query_result().map(|result| result.rows.len())
    }
    fn query_cell(&self, row_idx: usize, col_idx: usize) -> Option<crate::query::SqlValue> {
        self.query_result()
            .and_then(|result| result.rows.get(row_idx).and_then(|row| row.get(col_idx)).cloned())
    }
    fn trace(&self, _tracer: &mut dyn Tracer) {}
}

pub trait Tracer {
    fn mark(&mut self, val: &BxValue);
}

impl PartialEq for dyn BxNativeObject {
    fn eq(&self, _other: &Self) -> bool {
        false 
    }
}

// Display will need the Heap context to display pointers
impl fmt::Display for BxValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_number() {
            write!(f, "{}", self.as_number())
        } else if self.is_int() {
            write!(f, "{}", self.as_int())
        } else if self.is_bool() {
            write!(f, "{}", self.as_bool())
        } else if self.is_null() {
            write!(f, "null")
        } else if self.is_ptr() {
            write!(f, "<ptr {}>", self.as_gc_id().unwrap())
        } else {
            write!(f, "<invalid value 0x{:X}>", self.0)
        }
    }
}

impl fmt::Debug for BxValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Constant {
    Number(f64),
    String(BoxString),
    Boolean(bool),
    Null,
    CompiledFunction(BxCompiledFunction),
    Class(Shared<BxClass>),
    Interface(Shared<BxInterface>),
    StringArray(Vec<String>),
    /// Non-executable metadata in the constructor constant pool (not a method table).
    MethodSignatures(Vec<MethodSignature>),
    /// What the class declares about itself, in the constructor constant pool, for `getMetadata()`.
    ClassMetadata(Box<class_metadata::ClassMetadata>),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MethodSignature {
    pub name: String,
    pub result: String,
    pub parameters: Vec<(String, String, bool)>,
    pub is_abstract: bool,
    pub public_instance: bool,
    /// The return type as written, `None` when the function declares none. `result` is its lower case form, or `any`.
    pub declared_result: Option<String>,
    /// The annotations before the function and after its parameter list, in source order.
    pub annotations: class_metadata::Annotations,
    /// The annotations of each parameter. Same length and order as `parameters`.
    pub parameter_annotations: Vec<class_metadata::Annotations>,
    /// The default of each parameter, as text, for a literal default; `None` for no default or any other expression.
    /// Same length and order as `parameters`.
    pub defaults: Vec<Option<String>>,
}

/// What a callable value declares about itself, for `getMetadata()`.
#[derive(Debug, Clone, PartialEq)]
pub struct FunctionInfo {
    /// The declared name; `Closure` or `Lambda` for an unnamed function.
    pub name: String,
    pub kind: FunctionKind,
    /// `public`, `private`, `package` or `remote`; `None` is public.
    pub access: Option<String>,
    pub is_static: bool,
    pub signature: MethodSignature,
}

impl MethodSignature {
    /// As on the JVM, an untyped contract accepts a more specific implementation.
    pub fn implements(&self, contract: &Self) -> bool {
        self.public_instance && !self.is_abstract && (contract.result == "any" || contract.result == self.result)
            && self.parameters.len() == contract.parameters.len()
            && self.parameters.iter().zip(&contract.parameters).all(|((name, ty, required), (n, t, r))| {
                name.eq_ignore_ascii_case(n) && (t.eq_ignore_ascii_case("any") || ty.eq_ignore_ascii_case(t)) && (!r || *required)
            })
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct FunctionModifiers {
    pub interception_point: bool,
    pub access: Option<String>,
    pub is_static: bool,
    pub is_abstract: bool,
    pub is_final: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum FunctionKind {
    #[default]
    Udf,
    /// A function declared inside another function's body. It is defined in the `variables` scope
    /// like any declared function, but reads and writes the locals of the function around it, as a
    /// closure does.
    Nested,
    Closure,
    Lambda,
    ComponentBody,
    /// Class initialization code stored as the last constant of its constructor, not a callable member.
    StaticInitializer,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ClassModifiers {
    pub is_abstract: bool,
    pub is_final: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BxCompiledFunction {
    pub name: String,
    pub kind: FunctionKind,
    pub arity: u32,     // Total parameters
    pub min_arity: u32, // Required parameters
    pub params: Vec<String>, // Parameter names
    /// Runtime registration context, never part of compiled bytecode or the plugin ABI.
    #[serde(skip)]
    pub bif: Option<(String, bool)>,
    /// True for a function of the built-in library that MatchBox writes in BoxLang (the prelude). It is announced
    /// as a BIF, and the calls it makes inside are not announced, as in BoxLang where a BIF is Java.
    pub builtin: bool,
    pub modifiers: FunctionModifiers,
    /// Captured `this` for class closures and bound method references.
    #[serde(skip)]
    pub captured_receiver: Option<BxValue>,
    /// Shared declaring local/arguments scopes, from nearest to outermost.
    #[serde(skip)]
    pub captured_scopes: Vec<BxValue>,
    /// The actual bytecode for this function.
    pub chunk: crate::vm::chunk::Chunk,
}

impl BxCompiledFunction {
    /// The object that `this` and `variables` belong to when `caller` is the value the function is called on.
    ///
    /// A closure always keeps the object it was created in (`None` for one created in a script), whoever calls
    /// it. Any other function belongs to its caller, or to the object it is bound to when it has no caller.
    pub fn receiver_for(&self, caller: Option<BxValue>) -> Option<BxValue> {
        match self.kind {
            FunctionKind::Closure => self.captured_receiver,
            _ => caller.or(self.captured_receiver),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BxClass {
    pub name: String,
    pub modifiers: ClassModifiers,
    pub extends: Option<String>,
    pub implements: Vec<String>,
    /// Interface methods which may be supplied by an ancestor resolved at construction.
    #[serde(default)]
    pub inherited_contracts: Vec<MethodSignature>,
    pub constructor: BxCompiledFunction,
    pub methods: Vec<(String, BxCompiledFunction)>,
}

impl BxClass {
    /// Typed declarations are retained even though abstract methods have no function body.
    pub fn method_signatures(&self) -> &[MethodSignature] {
        self.constructor.chunk.constants().iter().rev().find_map(|c| match c {
            Constant::MethodSignatures(methods) => Some(methods.as_slice()), _ => None,
        }).unwrap_or(&[])
    }

    /// What the source of the class declares, or `None` for a class that was not compiled from a source class.
    pub fn metadata(&self) -> Option<&class_metadata::ClassMetadata> {
        self.constructor.chunk.constants().iter().rev().find_map(|constant| match constant {
            Constant::ClassMetadata(metadata) => Some(&**metadata), _ => None,
        })
    }

    /// Names the compiled constructor; this identity does not change when a module maps the class.
    pub fn constructor_name(class_name: &str) -> String {
        format!("{class_name}.constructor")
    }

    /// Returns the optional class initializer. Keeping it in the class's constant pool leaves
    /// the serialized layout of existing classes unchanged and keeps it out of method lookup.
    pub fn static_initializer(&self) -> Option<&BxCompiledFunction> {
        match self.constructor.chunk.constants().last()? {
            Constant::CompiledFunction(function) if function.kind == FunctionKind::StaticInitializer => Some(function),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BxInterface {
    pub name: String,
    #[serde(default)]
    pub ancestors: Vec<String>,
    pub methods: Vec<(String, Option<BxCompiledFunction>)>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BxRange {
    pub start: i64,
    pub end: i64,
    pub from_exclusive: bool,
    pub to_exclusive: bool,
}

impl BxRange {
    pub fn from_bounds(start: i64, end: i64, from_exclusive: bool, to_exclusive: bool) -> Self {
        Self {
            start,
            end,
            from_exclusive,
            to_exclusive,
        }
    }

    pub fn iter_bounds(&self) -> (i64, i64) {
        if self.start <= self.end {
            let start = self.start + i64::from(self.from_exclusive);
            let end = self.end - i64::from(self.to_exclusive);
            (start, end)
        } else {
            let start = self.start - i64::from(self.from_exclusive);
            let end = self.end + i64::from(self.to_exclusive);
            (start, end)
        }
    }

    pub fn len(&self) -> usize {
        let (start, end) = self.iter_bounds();
        if self.start <= self.end {
            if start > end {
                0
            } else {
                (end - start + 1) as usize
            }
        } else if start < end {
            0
        } else {
            (start - end + 1) as usize
        }
    }

    pub fn contains_number(&self, value: f64) -> bool {
        if value.fract() != 0.0 {
            return false;
        }
        let value = value as i64;
        let (start, end) = self.iter_bounds();
        if self.start <= self.end {
            value >= start && value <= end
        } else {
            value <= start && value >= end
        }
    }
}

impl std::fmt::Display for BxRange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.from_exclusive && self.to_exclusive {
            write!(f, "{}.<.{}", self.start, self.end)
        } else if self.from_exclusive {
            write!(f, "{}.<{}", self.start, self.end)
        } else if self.to_exclusive {
            write!(f, "{}..<{}", self.start, self.end)
        } else {
            write!(f, "{}..{}", self.start, self.end)
        }
    }
}

/// The scopes BoxLang names, one per `ortus.boxlang.runtime.scopes` class (`ThisScope`, `LocalScope` and so on) plus
/// the web scopes the web runtimes fill. A [`BxStruct`] that is a scope carries its kind; see `vm/scope.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScopeKind {
    /// `variables` of a class or a script (`VariablesScope`, `ClassVariablesScope`).
    Variables,
    /// `local` (`LocalScope`).
    Local,
    /// `arguments` (`ArgumentsScope`).
    Arguments,
    /// `request` (`RequestScope`).
    Request,
    /// `server` (`ServerScope`).
    Server,
    /// `this` (`ThisScope`).
    This,
    /// `application` (`ApplicationScope`).
    Application,
    /// `session` (`SessionScope`).
    Session,
    /// `bxthread` (`ThreadScope`).
    Thread,
    /// `static` (`StaticScope`).
    Static,
    /// `attributes` (`AttributesScope`).
    Attributes,
    /// `url`, filled by the web runtimes.
    Url,
    /// `form`, filled by the web runtimes.
    Form,
    /// `cgi`, filled by the web runtimes.
    Cgi,
    /// `cookie`, filled by the web runtimes.
    Cookie,
}

impl ScopeKind {
    /// The scope's name as BoxLang prints it in messages (`Key.of( "bxthread" )` for the thread scope).
    pub fn name(self) -> &'static str {
        match self {
            ScopeKind::Variables => "variables",
            ScopeKind::Local => "local",
            ScopeKind::Arguments => "arguments",
            ScopeKind::Request => "request",
            ScopeKind::Server => "server",
            ScopeKind::This => "this",
            ScopeKind::Application => "application",
            ScopeKind::Session => "session",
            ScopeKind::Thread => "bxthread",
            ScopeKind::Static => "static",
            ScopeKind::Attributes => "attributes",
            ScopeKind::Url => "url",
            ScopeKind::Form => "form",
            ScopeKind::Cgi => "cgi",
            ScopeKind::Cookie => "cookie",
        }
    }

    /// The scope kind named `name` (case-insensitive), if there is one.
    pub fn from_name(name: &str) -> Option<ScopeKind> {
        [
            ScopeKind::Variables, ScopeKind::Local, ScopeKind::Arguments, ScopeKind::Request, ScopeKind::Server,
            ScopeKind::This, ScopeKind::Application, ScopeKind::Session, ScopeKind::Thread, ScopeKind::Static,
            ScopeKind::Attributes, ScopeKind::Url, ScopeKind::Form, ScopeKind::Cgi, ScopeKind::Cookie,
        ]
        .into_iter()
        .find(|kind| kind.name().eq_ignore_ascii_case(name))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BxStruct {
    /// Which scope this struct is, or `None` for an ordinary struct.
    #[serde(skip)]
    pub scope: Option<ScopeKind>,
    /// VM-interned names protected from rebinding. Only scopes declaring a final key allocate a set.
    #[serde(skip)]
    pub final_keys: Option<Box<foldhash::HashSet<u32>>>,
    pub shape_id: u32,
    pub properties: Vec<BxValue>,
    pub case_sensitive: bool,
    pub ordered: bool,
    /// A key the struct does not have reads as an empty string instead of failing, as in BoxLang's `cgi` scope.
    #[serde(default)]
    pub empty_missing: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BxInstance {
    pub class: Rc<RefCell<BxClass>>,
    pub shape_id: u32,
    pub properties: Vec<BxValue>,
    pub variables: Rc<RefCell<HashMap<String, BxValue>>>, 
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BxFuture {
    pub value: BxValue,
    pub status: FutureStatus,
    #[serde(skip)]
    pub error_handler: Option<BxValue>,
    #[serde(skip)]
    pub success_handler: Option<BxValue>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum FutureStatus {
    Pending,
    Completed,
    Failed(BxValue),
}
