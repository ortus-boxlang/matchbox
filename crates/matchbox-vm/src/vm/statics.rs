//! The per-class `static` scope: `static.x` inside a class, `Class::x` outside it.
//!
//! The compiler turns both into a call to `__mb_static( receiver )`. A class gets one scope struct,
//! created on first use, and its `static { }` blocks (compiled to `__static_init_NNN` methods) run
//! once, in order, right after the scope exists.
use super::VM;
use super::GcObject;
use crate::types::{BxVM, BxValue, NativeCallback};
use anyhow::{bail, Context, Result};
use std::rc::Rc;

const INIT_PREFIX: &str = "__static_init_";

impl VM {
    pub fn register_static_runtime(&mut self) -> Result<()> {
        self.register_callback(
            "__mb_static",
            NativeCallback {
                parameters: vec!["receiver".into()],
                callback: Rc::new(|vm, args| {
                    if args.len() != 1 {
                        return Err("static scope needs one receiver".into());
                    }
                    vm.static_scope(args[0])
                }),
            },
        )
        .map_err(anyhow::Error::msg)
    }

    /// The static scope of the class that `receiver` is (a class) or was built from (an instance).
    pub(super) fn class_static_scope(&mut self, receiver: BxValue) -> Result<BxValue> {
        let class = match receiver.as_gc_id().and_then(|id| self.heap.get_opt(id)) {
            Some(GcObject::Class(class)) => Rc::clone(class),
            Some(GcObject::Instance(instance)) => Rc::clone(&instance.class),
            _ => bail!("The static scope is only available inside a class or through Class::name"),
        };
        // Keyed by name: the compiler can emit a class constant at every use site, and they share one scope.
        let global = format!("__mb_statics_{}", class.borrow().name.to_lowercase());
        if let Some(scope) = self.get_global(&global) {
            return Ok(scope);
        }
        let scope = BxValue::new_ptr(self.struct_new());
        // The global roots the scope, and being registered first makes a block that reads it safe.
        self.insert_global(global, scope);
        let mut initializers: Vec<String> = class
            .borrow()
            .methods
            .iter()
            .filter(|(name, _)| name.starts_with(INIT_PREFIX))
            .map(|(name, _)| name.clone())
            .collect();
        initializers.sort();
        for name in initializers {
            self.call_method_value(receiver, &name, vec![])
                .with_context(|| "static initializer failed")?;
        }
        Ok(scope)
    }
}
