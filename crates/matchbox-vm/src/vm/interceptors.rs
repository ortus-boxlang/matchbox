//! Synchronous, VM-local interceptor chains. Registries are ordinary traced VM values.
//!
//! BoxLang has two pools: the `global` one the runtime announces its events in, and the `request` one of the
//! running request. Each pool is a pair of registries kept in VM globals, so both are traced by the collector.
use super::{VM, chunk::Chunk, gc::GcObject};
use crate::types::{BxVM, BxValue, InterceptionPool};
use std::{cell::RefCell, rc::Rc};
const BUILTIN_POINTS: &[&str] = &[
    "preModuleLoad",
    "postModuleLoad",
    "preModuleUnload",
    "postModuleUnload",
    "preFunctionInvoke",
    "postFunctionInvoke",
    "onFunctionException",
    "onHTTPRequest",
    "onHTTPRawResponse",
    "onHTTPResponse",
    "onHTTPError",
];

/// The name of the VM global that holds the interception points of `pool`.
fn points_name(pool: InterceptionPool) -> &'static str {
    match pool {
        InterceptionPool::Global => "__mb_interception_points",
        InterceptionPool::Request => "__mb_request_interception_points",
    }
}

/// The slot of `pool` in the listener counts of the VM.
fn pool_index(pool: InterceptionPool) -> usize {
    match pool {
        InterceptionPool::Global => 0,
        InterceptionPool::Request => 1,
    }
}

/// The name of the VM global that holds the listeners of each state of `pool`.
fn states_name(pool: InterceptionPool) -> &'static str {
    match pool {
        InterceptionPool::Global => "__mb_interceptor_states",
        InterceptionPool::Request => "__mb_request_interceptor_states",
    }
}

impl VM {
    /// The registry struct stored in the VM global `name`, created empty on first use.
    fn interception_registry(&mut self, name: &str) -> usize {
        self.get_global(name)
            .unwrap_or_else(|| self.insert_empty_struct_global(name))
            .as_gc_id()
            .unwrap()
    }

    /// Makes each of `names` a known interception point of `pool`.
    pub(crate) fn append_interception_points_in(&mut self, pool: InterceptionPool, names: Vec<String>) {
        let points = self.interception_registry(points_name(pool));
        for name in names {
            self.struct_set(points, &name, BxValue::new_bool(true));
        }
    }

    /// Makes each of `names` a known point of the global pool.
    pub(crate) fn append_interception_points(&mut self, names: Vec<String>) {
        self.append_interception_points_in(InterceptionPool::Global, names);
    }

    /// The interception points known to `pool`. The global pool also knows the built in ones.
    pub(crate) fn interception_points_in(&self, pool: InterceptionPool) -> Vec<String> {
        let mut points: Vec<String> = match pool {
            InterceptionPool::Global => BUILTIN_POINTS.iter().map(|name| (*name).into()).collect(),
            InterceptionPool::Request => Vec::new(),
        };
        if let Some(id) = self.get_global(points_name(pool)).and_then(|value| value.as_gc_id()) {
            for name in self.struct_key_array(id) {
                if !points.iter().any(|point| point.eq_ignore_ascii_case(&name)) {
                    points.push(name);
                }
            }
        }
        points
    }

    /// The interception points of the global pool.
    pub(crate) fn interception_points(&self) -> Vec<String> {
        self.interception_points_in(InterceptionPool::Global)
    }

    /// True when at least one listener of `pool` is registered for the state `name`.
    pub(crate) fn has_interception_state_in(&self, pool: InterceptionPool, name: &str) -> bool {
        // Every BIF and function call asks this for its events: an empty pool answers without two lookups.
        if self.interception_observers[pool_index(pool)] == 0 {
            return false;
        }
        self.get_global(states_name(pool))
            .and_then(|value| value.as_gc_id())
            .and_then(|id| self.struct_get(id, name).as_gc_id())
            .is_some_and(|id| self.array_len(id) != 0)
    }

    /// True when at least one listener of the global pool is registered for the state `name`.
    pub(crate) fn has_interception_state(&self, name: &str) -> bool {
        self.has_interception_state_in(InterceptionPool::Global, name)
    }

    /// Announces the runtime event `name` in the global pool with a struct made of `fields`, unless nobody listens.
    pub(crate) fn announce_event(
        &mut self,
        name: &str,
        fields: &[(&str, BxValue)],
    ) -> Result<(), String> {
        if !self.has_interception_state(name) {
            return Ok(());
        }
        let data = self.struct_new();
        for (key, value) in fields {
            self.struct_set(data, key, *value);
        }
        self.announce(name, BxValue::new_ptr(data))
    }

    /// Adds `target` to the end of the listeners of the state `name` of `pool`.
    fn add_observer(&mut self, pool: InterceptionPool, name: &str, target: BxValue) {
        let states = self.interception_registry(states_name(pool));
        let observers = match self.struct_get(states, name).as_gc_id() {
            Some(id) => id,
            None => {
                let id = self.array_new();
                self.struct_set(states, name, BxValue::new_ptr(id));
                id
            }
        };
        self.array_push(observers, target);
        self.interception_observers[pool_index(pool)] += 1;
    }

    /// Registers a class instance in the global pool, see [`VM::register_interceptor_in`].
    pub(crate) fn register_interceptor(&mut self, target: BxValue) -> Result<(), String> {
        self.register_interceptor_in(InterceptionPool::Global, target)
    }

    /// Registers a class instance as a listener of every method that is an interception point of `pool`.
    ///
    /// A method is a listener when its name is a point of `pool` at this moment, or when it carries
    /// `@interceptionPoint`. Annotated names become points. JVM class metadata discovers declared methods, not
    /// inherited handlers, so inherited ones are skipped.
    ///
    /// # Errors
    ///
    /// Fails when `target` is not a class instance.
    pub(crate) fn register_interceptor_in(&mut self, pool: InterceptionPool, target: BxValue) -> Result<(), String> {
        if !self.value_matches_type_name(target, "class") {
            return Err("Interceptor must be a BoxLang class instance".into());
        }
        let points = self.interception_points_in(pool);
        let GcObject::Instance(instance) = self.heap.get(target.as_gc_id().unwrap()) else {
            unreachable!()
        };
        let names: Vec<_> = instance
            .class
            .borrow()
            .methods
            .iter()
            .filter(|(name, method)| {
                method.modifiers.interception_point
                    || points.iter().any(|point| point.eq_ignore_ascii_case(name))
            })
            .map(|(name, _)| name.clone())
            .collect();
        self.append_interception_points_in(pool, names.clone());
        for name in names {
            if self.instance_has_method(target, &name) {
                self.add_observer(pool, &name, target);
            }
        }
        Ok(())
    }

    /// Registers a function or closure to be called with the data of each of `states` in the global pool.
    ///
    /// # Errors
    ///
    /// Fails when `states` is empty, because a function has no method names to be found by.
    pub(crate) fn register_interceptor_function(&mut self, target: BxValue, states: Vec<String>) -> Result<(), String> {
        self.register_interceptor_function_in(InterceptionPool::Global, target, states)
    }

    /// Registers a function or closure to be called with the data of each of `states` in `pool`.
    ///
    /// # Errors
    ///
    /// Fails when `states` is empty, because a function has no method names to be found by.
    pub(crate) fn register_interceptor_function_in(
        &mut self,
        pool: InterceptionPool,
        target: BxValue,
        states: Vec<String>,
    ) -> Result<(), String> {
        if states.is_empty() {
            return Err("Closures/Lambdas need at least one state to listen to".into());
        }
        self.append_interception_points_in(pool, states.clone());
        for name in states {
            self.add_observer(pool, &name, target);
        }
        Ok(())
    }

    /// Removes `target` from the global pool, see [`VM::unregister_interceptor_in`].
    pub(crate) fn unregister_interceptor(&mut self, target: BxValue) -> Result<(), String> {
        self.unregister_interceptor_in(InterceptionPool::Global, target, &[])
    }

    /// Removes the first entry of `target` from each of `states` of `pool`, or from every state when `states`
    /// is empty. A target registered twice for a state stays registered once.
    ///
    /// # Errors
    ///
    /// Fails when a listener list cannot be changed.
    pub(crate) fn unregister_interceptor_in(
        &mut self,
        pool: InterceptionPool,
        target: BxValue,
        states: &[String],
    ) -> Result<(), String> {
        let registry = self.interception_registry(states_name(pool));
        let names = if states.is_empty() { self.struct_key_array(registry) } else { states.to_vec() };
        for name in names {
            let Some(observers) = self.struct_get(registry, &name).as_gc_id() else { continue };
            if let Some(index) = (0..self.array_len(observers)).find(|index| self.array_get(observers, *index) == target) {
                self.array_delete_at(observers, index)?;
                let count = &mut self.interception_observers[pool_index(pool)];
                *count = count.saturating_sub(1);
            }
        }
        Ok(())
    }

    /// Calls every listener of the global pool for the state `name`.
    pub(crate) fn announce(&mut self, name: &str, data: BxValue) -> Result<(), String> {
        self.announce_in(InterceptionPool::Global, name, data)
    }

    /// Calls every listener of `pool` for the state `name`, in order, until one returns `true`.
    ///
    /// A class listener is called through its method of that name with `( data, context )`. A function listener
    /// is called with `( data )`, and a failure is raised as an `Application` exception that wraps the original.
    ///
    /// # Errors
    ///
    /// Fails when `data` is not a struct or a listener throws.
    pub(crate) fn announce_in(&mut self, pool: InterceptionPool, name: &str, data: BxValue) -> Result<(), String> {
        if !self.is_struct_value(data) {
            return Err("Interception data must be a struct".into());
        }
        let states = self.interception_registry(states_name(pool));
        let Some(observers) = self.struct_get(states, name).as_gc_id() else {
            return Ok(());
        };
        // Like the JVM copy-on-write list, registrations during dispatch affect the next announcement.
        let observers: Vec<_> = (0..self.array_len(observers))
            .map(|index| self.array_get(observers, index))
            .collect();
        let observers: Vec<_> = observers
            .into_iter()
            .map(|value| self.heap.retain_value(value))
            .collect::<Result<Vec<_>, _>>()?;
        let _data = self.heap.retain_value(data)?;
        let context = self.execution_context()?;
        let _context = self.heap.retain_value(context)?;
        for target in observers {
            let target = self.heap.read_retained_value(&target)?;
            let chunk = Rc::new(RefCell::new(Chunk::default()));
            let result = if self.value_matches_type_name(target, "class") {
                self.call_method_by_value(target, name, vec![data, context], chunk)?
            } else {
                // BoxLang runs a function through its `IInterceptorLambda` and reports a failure as an
                // `Application` exception that wraps the original, which is kept as the detail.
                self.call_function_by_value(&target, vec![data], chunk).map_err(|error| {
                    let message = "Error invoking IInterceptorLambda";
                    let _ = BxVM::raise_typed_exception(self, "Application", message, &error);
                    message.to_string()
                })?
            };
            if result.is_bool() && result.as_bool() {
                break;
            }
        }
        Ok(())
    }
}
