//! The `$bx` convention: `value.$bx` is the BoxLang metadata object of a value.
//!
//! BoxLang exposes `meta`, `$class`, `getTarget()`, `registerChangeListener( [key], listener )` and
//! `removeChangeListener( key )` on structs, arrays, classes and scopes. MatchBox mirrors that surface so
//! the same script runs on both runtimes. Where MatchBox does not keep the data BoxLang does (class
//! properties, annotations, documentation, source paths) the field is present with an empty value.
use super::{VM, gc::GcObject};
use crate::types::{BxNativeObject, BxVM, BxValue, Tracer};
use std::ffi::c_void;

pub(super) const BX_META_KIND: &str = "matchbox.bx_meta";

/// What `value.$bx` evaluates to.
#[derive(Debug)]
pub(super) struct BxMeta {
    /// The value this object describes (the value `getTarget()` returns).
    target: BxValue,
    /// The heap object change listeners attach to, when the target supports them.
    listenable: Option<usize>,
}

impl BxMeta {
    pub(super) fn new(target: BxValue, listenable: Option<usize>) -> Self {
        Self { target, listenable }
    }

    fn listener_target(&self) -> Result<usize, String> {
        self.listenable
            .ok_or_else(|| "Target does not support change listeners.".to_string())
    }
}

impl BxNativeObject for BxMeta {
    fn native_data(&self, kind: &str) -> Option<*mut c_void> {
        (kind == BX_META_KIND).then_some(self as *const Self as *mut c_void)
    }

    fn has_method(&self, name: &str) -> bool {
        matches!(
            name.to_ascii_lowercase().as_str(),
            "registerchangelistener" | "removechangelistener" | "gettarget" | "getmeta"
        )
    }

    fn get_property(&self, _name: &str) -> BxValue {
        BxValue::new_null()
    }

    fn set_property(&mut self, _name: &str, _value: BxValue) {}

    fn call_method(&mut self, vm: &mut dyn BxVM, _id: usize, name: &str, args: &[BxValue]) -> Result<BxValue, String> {
        match name.to_ascii_lowercase().as_str() {
            // Properties are read through the call path because building them allocates.
            "meta" | "getmeta" => vm.bx_meta_struct(self.target),
            "$class" | "getclass" => vm.bx_meta_class(self.target),
            "gettarget" => Ok(self.target),
            "registerchangelistener" => {
                let (key, listener) = match args.len() {
                    1 => (None, args[0]),
                    2 => (Some(vm.to_string(args[0])), args[1]),
                    _ => return Err("registerChangeListener() expects ( [key], listener )".to_string()),
                };
                vm.register_change_listener(self.listener_target()?, key, listener)?;
                Ok(self.target)
            }
            "removechangelistener" => {
                let [key] = args else {
                    return Err("removeChangeListener() expects ( key )".to_string());
                };
                vm.remove_change_listener(self.listener_target()?, &vm.to_string(*key))?;
                Ok(self.target)
            }
            _ => Err(format!("Method {name} not found on $bx.")),
        }
    }

    fn trace(&self, tracer: &mut dyn Tracer) {
        tracer.mark(&self.target);
    }
}

/// What `$bx.$class` evaluates to: stands in for the `java.lang.Class` BoxLang returns, so
/// `value.$bx.$class.getName()` works on both runtimes.
#[derive(Debug)]
pub(super) struct ClassName(pub(super) String);

impl BxNativeObject for ClassName {
    fn has_method(&self, name: &str) -> bool {
        matches!(name.to_ascii_lowercase().as_str(), "getname" | "getsimplename" | "tostring")
    }

    fn get_property(&self, _name: &str) -> BxValue {
        BxValue::new_null()
    }

    fn set_property(&mut self, _name: &str, _value: BxValue) {}

    fn call_method(&mut self, vm: &mut dyn BxVM, _id: usize, name: &str, _args: &[BxValue]) -> Result<BxValue, String> {
        let text = match name.to_ascii_lowercase().as_str() {
            "getname" => self.0.clone(),
            "getsimplename" => self.0.rsplit('.').next().unwrap_or(&self.0).to_string(),
            "tostring" => format!("class {}", self.0),
            _ => return Err(format!("Method {name} not found on class {}.", self.0)),
        };
        Ok(BxValue::new_ptr(vm.string_new(text)))
    }
}

impl VM {
    /// `$bx.$class`
    pub(super) fn bx_meta_class_object(&mut self, target: BxValue) -> BxValue {
        let name = self.bx_meta_class_name(target);
        let object = ClassName(name);
        BxValue::new_ptr(self.heap.alloc(GcObject::NativeObject(std::rc::Rc::new(std::cell::RefCell::new(object)))))
    }

    /// Whether `name` is the metadata property.
    #[inline]
    pub(super) fn is_bx_meta_name(name: &str) -> bool {
        name.eq_ignore_ascii_case("$bx")
    }

    /// The `$bx` object for a struct, array, class instance or class `variables` scope, if `target` is one.
    pub(super) fn bx_meta_object(&mut self, target: BxValue) -> Option<BxValue> {
        let id = target.as_gc_id()?;
        let listenable = match self.heap.get_opt(id)? {
            GcObject::Struct(_) | GcObject::Array(_) => Some(id),
            // `variables` of a class instance is listenable; the instance itself is not (no `this` support).
            GcObject::NativeObject(_) => self.variables_scope_owner(id),
            GcObject::Instance(_) => None,
            _ => return None,
        };
        let meta = BxMeta::new(target, listenable);
        Some(BxValue::new_ptr(self.heap.alloc(GcObject::NativeObject(std::rc::Rc::new(std::cell::RefCell::new(meta))))))
    }

    /// The instance a class `variables` scope belongs to (`None` for the script scope and other native objects).
    fn variables_scope_owner(&self, id: usize) -> Option<usize> {
        let GcObject::NativeObject(object) = self.heap.get_opt(id)? else {
            return None;
        };
        let pointer = object.borrow().native_data("matchbox.variables_scope")?;
        // SAFETY: only `VariablesScopeProxy` answers this kind, with a pointer to itself.
        unsafe { (*(pointer as *const super::VariablesScopeProxy)).owner }
    }

    /// `$bx.meta`
    pub(super) fn build_bx_meta_struct(&mut self, target: BxValue) -> Result<BxValue, String> {
        let id = target.as_gc_id().ok_or("$bx.meta needs a heap value")?;
        match self.heap.get_opt(id) {
            Some(GcObject::Struct(s)) => {
                let (case_sensitive, ordered) = (s.case_sensitive, s.ordered);
                let meta = self.struct_new();
                let type_name = match (ordered, case_sensitive) {
                    (true, true) => "LINKED_CASE_SENSITIVE",
                    (true, false) => "LINKED",
                    (false, true) => "CASE_SENSITIVE",
                    (false, false) => "DEFAULT",
                };
                let type_value = BxValue::new_ptr(self.string_new(type_name.to_string()));
                self.struct_set(meta, "type", type_value);
                self.struct_set(meta, "unmodifiable", BxValue::new_bool(false));
                self.struct_set(meta, "casesensitive", BxValue::new_bool(case_sensitive));
                self.struct_set(meta, "soft", BxValue::new_bool(false));
                self.struct_set(meta, "ordered", BxValue::new_bool(ordered));
                Ok(BxValue::new_ptr(meta))
            }
            Some(GcObject::Instance(_)) => self.build_class_meta(id),
            _ => {
                // Arrays and anything else: BoxLang's generic metadata, just the class.
                let meta = self.struct_new();
                let class_value = self.bx_meta_class_object(target);
                self.struct_set(meta, "class", class_value);
                Ok(BxValue::new_ptr(meta))
            }
        }
    }

    /// `$bx.$class`: the BoxLang type name, so scripts can compare it across runtimes.
    pub(super) fn bx_meta_class_name(&self, target: BxValue) -> String {
        match target.as_gc_id().and_then(|id| self.heap.get_opt(id)) {
            Some(GcObject::Struct(_)) => "ortus.boxlang.runtime.types.Struct".to_string(),
            Some(GcObject::Array(_)) => "ortus.boxlang.runtime.types.Array".to_string(),
            Some(GcObject::Instance(inst)) => inst.class.borrow().name.clone(),
            Some(GcObject::NativeObject(_)) => "ortus.boxlang.runtime.scopes.VariablesScope".to_string(),
            _ => "java.lang.Object".to_string(),
        }
    }

    /// Class metadata with BoxLang's field names. Properties, annotations, documentation and the source
    /// path are not retained by MatchBox, so they are empty.
    fn build_class_meta(&mut self, id: usize) -> Result<BxValue, String> {
        let (name, extends, implements, methods) = {
            let Some(GcObject::Instance(inst)) = self.heap.get_opt(id) else {
                return Err("$bx.meta needs a class instance".to_string());
            };
            let class = inst.class.borrow();
            (
                class.name.clone(),
                class.extends.clone(),
                class.implements.clone(),
                class
                    .methods
                    .iter()
                    .map(|(method, function)| {
                        (
                            method.clone(),
                            function.params.clone(),
                            function.min_arity as usize,
                            function.modifiers.access.clone(),
                            function.modifiers.is_static,
                        )
                    })
                    .collect::<Vec<_>>(),
            )
        };
        let simple = name.rsplit('.').next().unwrap_or(&name).to_string();

        let functions = self.array_new();
        for (method, params, required, access, is_static) in methods {
            let function = self.struct_new();
            let parameters = self.array_new();
            for (position, param) in params.iter().enumerate() {
                let parameter = self.struct_new();
                let param_name = BxValue::new_ptr(self.string_new(param.clone()));
                self.struct_set(parameter, "name", param_name);
                self.struct_set(parameter, "required", BxValue::new_bool(position < required));
                let any = BxValue::new_ptr(self.string_new("any".to_string()));
                self.struct_set(parameter, "type", any);
                let annotations = BxValue::new_ptr(self.struct_new());
                self.struct_set(parameter, "annotations", annotations);
                let documentation = BxValue::new_ptr(self.struct_new());
                self.struct_set(parameter, "documentation", documentation);
                self.array_push(parameters, BxValue::new_ptr(parameter));
            }
            let method_name = BxValue::new_ptr(self.string_new(method));
            self.struct_set(function, "name", method_name);
            let return_type = BxValue::new_ptr(self.string_new("any".to_string()));
            self.struct_set(function, "returnType", return_type);
            let access = BxValue::new_ptr(self.string_new(access.unwrap_or_else(|| "public".to_string()).to_lowercase()));
            self.struct_set(function, "access", access);
            self.struct_set(function, "parameters", BxValue::new_ptr(parameters));
            let annotations = BxValue::new_ptr(self.struct_new());
            self.struct_set(function, "annotations", annotations);
            let documentation = BxValue::new_ptr(self.struct_new());
            self.struct_set(function, "documentation", documentation);
            self.struct_set(function, "closure", BxValue::new_bool(false));
            self.struct_set(function, "lambda", BxValue::new_bool(false));
            self.struct_set(function, "static", BxValue::new_bool(is_static));
            self.array_push(functions, BxValue::new_ptr(function));
        }

        let implements_struct = self.struct_new();
        for interface in implements {
            let interface_meta = BxValue::new_ptr(self.struct_new());
            self.struct_set(implements_struct, &interface, interface_meta);
        }
        let extends_struct = self.struct_new();
        if let Some(parent) = extends {
            let parent_name = BxValue::new_ptr(self.string_new(parent));
            self.struct_set(extends_struct, "name", parent_name);
        }

        let meta = self.struct_new();
        let name_value = BxValue::new_ptr(self.string_new(name.clone()));
        self.struct_set(meta, "name", name_value);
        let simple_value = BxValue::new_ptr(self.string_new(simple));
        self.struct_set(meta, "simpleName", simple_value);
        let full_value = BxValue::new_ptr(self.string_new(name));
        self.struct_set(meta, "fullname", full_value);
        let type_value = BxValue::new_ptr(self.string_new("Class".to_string()));
        self.struct_set(meta, "type", type_value);
        self.struct_set(meta, "output", BxValue::new_bool(false));
        let documentation = BxValue::new_ptr(self.struct_new());
        self.struct_set(meta, "documentation", documentation);
        let annotations = BxValue::new_ptr(self.struct_new());
        self.struct_set(meta, "annotations", annotations);
        self.struct_set(meta, "extends", BxValue::new_ptr(extends_struct));
        self.struct_set(meta, "implements", BxValue::new_ptr(implements_struct));
        self.struct_set(meta, "functions", BxValue::new_ptr(functions));
        let properties = self.array_new();
        self.struct_set(meta, "properties", BxValue::new_ptr(properties));
        let path = BxValue::new_ptr(self.string_new(String::new()));
        self.struct_set(meta, "path", path);
        let enclosing = BxValue::new_ptr(self.string_new(String::new()));
        self.struct_set(meta, "enclosingClass", enclosing);
        let inner = BxValue::new_ptr(self.struct_new());
        self.struct_set(meta, "innerClasses", inner);
        Ok(BxValue::new_ptr(meta))
    }
}
