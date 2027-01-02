//! The `$bx` convention: `value.$bx` is the BoxLang metadata object of a value.
//!
//! BoxLang exposes `meta`, `$class`, `getTarget()`, `registerChangeListener( [key], listener )` and
//! `removeChangeListener( key )` on structs, arrays, classes and scopes. MatchBox mirrors that surface so
//! the same script runs on both runtimes. What a class declares comes from its
//! [`ClassMetadata`](crate::types::class_metadata::ClassMetadata); the source path, which MatchBox does not keep,
//! is present with an empty value.
use super::{VM, gc::GcObject};
use crate::types::class_metadata::Annotations;
use crate::types::{BxClass, BxNativeObject, BxVM, BxValue, Constant, FunctionInfo, FunctionKind, Tracer};
use std::ffi::c_void;
use std::rc::Rc;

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
            Some(GcObject::Instance(instance)) => {
                let class = Rc::clone(&instance.class);
                let class = class.borrow();
                Ok(self.build_class_meta(&class))
            }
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

    /// Class metadata with BoxLang's field names, the parents' included under `extends`. MatchBox does not keep
    /// the source path, so `path` is empty, and it has no inner classes.
    fn build_class_meta(&mut self, class: &BxClass) -> BxValue {
        let meta = self.struct_new();
        let declared = class.metadata().cloned().unwrap_or_default();
        let simple = class.name.rsplit('.').next().unwrap_or(&class.name);
        for (key, value) in [
            ("name", class.name.as_str()), ("nameAsKey", class.name.as_str()), ("simpleName", simple),
            ("fullname", class.name.as_str()), ("type", "Class"), ("path", ""), ("enclosingClass", ""),
        ] {
            let value = BxValue::new_ptr(self.string_new(value.to_string()));
            self.struct_set(meta, key, value);
        }
        let silent = declared.annotations.iter().any(|(name, value)| name.eq_ignore_ascii_case("output") && match value {
            Constant::Boolean(flag) => !flag,
            Constant::String(text) => text.to_string().eq_ignore_ascii_case("false"),
            _ => false,
        });
        self.struct_set(meta, "output", BxValue::new_bool(!silent));
        let documentation = crate::bifs::documentation_struct(self, &declared.documentation);
        self.struct_set(meta, "documentation", documentation);
        let annotations = self.annotations_struct(&declared.annotations);
        self.struct_set(meta, "annotations", annotations);
        let inner = BxValue::new_ptr(self.struct_new());
        self.struct_set(meta, "innerClasses", inner);

        let implements = self.struct_new();
        for interface in &class.implements {
            let interface_meta = BxValue::new_ptr(self.struct_new());
            self.struct_set(implements, interface, interface_meta);
        }
        self.struct_set(meta, "implements", BxValue::new_ptr(implements));
        let extends = self.parent_class_meta(class);
        self.struct_set(meta, "extends", extends);

        let functions = self.array_new();
        for method in &declared.methods {
            let Some(signature) = class.method_signatures().iter().find(|signature| signature.name.eq_ignore_ascii_case(&method.name)) else {
                continue;
            };
            let modifiers = class.methods.iter().find(|(name, _)| name.eq_ignore_ascii_case(&method.name)).map(|(_, function)| &function.modifiers);
            let info = FunctionInfo {
                name: method.name.clone(),
                kind: FunctionKind::Udf,
                access: modifiers.and_then(|modifiers| modifiers.access.clone()),
                is_static: modifiers.is_some_and(|modifiers| modifiers.is_static),
                signature: signature.clone(),
            };
            let function = crate::bifs::function_metadata(self, info, Some(method));
            self.array_push(functions, function);
        }
        self.struct_set(meta, "functions", BxValue::new_ptr(functions));

        let properties = self.array_new();
        for property in &declared.properties {
            let entry = self.struct_new();
            for key in ["name", "nameAsKey"] {
                let name = BxValue::new_ptr(self.string_new(property.name.clone()));
                self.struct_set(entry, key, name);
            }
            for (key, annotation) in [("type", "type"), ("defaultValue", "default")] {
                let value = property.annotation(annotation).map_or(BxValue::new_null(), |value| self.annotation_value(value));
                self.struct_set(entry, key, value);
            }
            let documentation = crate::bifs::documentation_struct(self, &property.documentation);
            self.struct_set(entry, "documentation", documentation);
            let annotations = self.annotations_struct(&property.annotations);
            self.struct_set(entry, "annotations", annotations);
            self.array_push(properties, BxValue::new_ptr(entry));
        }
        self.struct_set(meta, "properties", BxValue::new_ptr(properties));
        BxValue::new_ptr(meta)
    }

    /// The metadata of the class that `class` extends: an empty struct without a parent, and only the parent's
    /// name when that class is not loaded.
    fn parent_class_meta(&mut self, class: &BxClass) -> BxValue {
        let empty = self.struct_new();
        let Some(name) = &class.extends else { return BxValue::new_ptr(empty) };
        let parent = self.get_global(name).and_then(|value| value.as_gc_id()).and_then(|id| match self.heap.get_opt(id) {
            Some(GcObject::Class(parent)) => Some(Rc::clone(parent)),
            _ => None,
        });
        if let Some(parent) = parent {
            return self.build_class_meta(&parent.borrow());
        }
        let name = BxValue::new_ptr(self.string_new(name.clone()));
        self.struct_set(empty, "name", name);
        BxValue::new_ptr(empty)
    }

    /// Annotations as a struct of name to value.
    fn annotations_struct(&mut self, annotations: &Annotations) -> BxValue {
        let result = self.struct_new();
        for (name, value) in annotations {
            let value = self.annotation_value(value);
            self.struct_set(result, name, value);
        }
        BxValue::new_ptr(result)
    }

    /// A literal annotation value as a BoxLang value; null for anything that is not a literal.
    fn annotation_value(&mut self, value: &Constant) -> BxValue {
        match value {
            Constant::String(text) => BxValue::new_ptr(self.string_new(text.to_string())),
            Constant::Number(number) => BxValue::new_whole(*number),
            Constant::Boolean(flag) => BxValue::new_bool(*flag),
            _ => BxValue::new_null(),
        }
    }
}
