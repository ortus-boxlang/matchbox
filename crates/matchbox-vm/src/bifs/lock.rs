//! The `lock` component.
//!
//! BoxLang's `Lock` component keeps one process-wide table of read/write locks, keyed by the lock `name` (lower
//! case) or, for `scope="..."`, by `scope_lock_` followed by the scope's own lock name (`BaseScope.getLockName()`,
//! see [`BxVM::scope_lock_name`]). Two locks with the same key exclude each other as a reader/writer pair does:
//! any number of `readonly` locks together, an `exclusive` lock alone. A fiber or thread that already holds a key
//! may take it again (the locks are reentrant).
//!
//! The compiler turns `lock ... { body }` into
//!
//! ```text
//! token = __bxLockBegin( attributes );
//! while ( !__bxLockTry( token ) ) { }          // each failed try lets the other fibers run
//! try { if ( __bxLockHeld( token ) ) { body } } finally { __bxLockEnd( token ); }
//! ```
//!
//! so a waiting fiber yields to the scheduler instead of blocking the VM, and `return`, `break` and `continue`
//! in the body leave the lock as they leave any block.
//!
//! The VM runs fibers one at a time, so the table is only contended when a lock holder yields (`sleep()`, a
//! future's `get()`) or when other threads run their own VMs (the web server). The table is shared by every VM of
//! the process, as BoxLang's is.
use crate::types::{BxVM, BxValue};
use std::{
    collections::HashMap,
    sync::{Mutex, MutexGuard},
};
use web_time::{SystemTime, UNIX_EPOCH};

/// Who holds a lock: the thread and the fiber of the VM that took it.
type Owner = String;

/// The holders of one lock key.
#[derive(Default)]
struct Holders {
    /// The exclusive holder and how many times it took the lock.
    writer: Option<(Owner, u32)>,
    /// The `readonly` holders and how many times each took the lock.
    readers: HashMap<Owner, u32>,
}

/// Every lock key that is held right now.
static LOCKS: Mutex<Option<HashMap<String, Holders>>> = Mutex::new(None);

/// The lock table, locked.
fn table() -> MutexGuard<'static, Option<HashMap<String, Holders>>> {
    LOCKS.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The milliseconds since the epoch, for lock deadlines.
fn now_ms() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|elapsed| elapsed.as_millis() as f64).unwrap_or(0.0)
}

/// The owner of a lock taken now: this thread and the fiber that runs.
fn owner(vm: &dyn BxVM) -> Owner {
    format!("{:?}/{}", std::thread::current().id(), vm.current_fiber_handle().unwrap_or(0))
}

/// Takes `key` for `owner` when the lock rules allow it, and says whether it did.
///
/// A `readonly` lock is granted unless another owner holds it exclusively. An `exclusive` lock is granted when
/// nobody else holds the key, and also when `owner` holds it exclusively already. An owner holding the key
/// `readonly` cannot raise it to `exclusive` (as `ReentrantReadWriteLock`), it waits until its timeout.
fn try_acquire(key: &str, owner: &str, exclusive: bool) -> bool {
    let mut guard = table();
    let holders = guard.get_or_insert_with(HashMap::new).entry(key.to_string()).or_default();
    if exclusive {
        match &mut holders.writer {
            Some((holder, depth)) if holder == owner => {
                *depth += 1;
                true
            }
            None if holders.readers.is_empty() => {
                holders.writer = Some((owner.to_string(), 1));
                true
            }
            _ => false,
        }
    } else {
        match &holders.writer {
            Some((holder, _)) if holder != owner => false,
            _ => {
                *holders.readers.entry(owner.to_string()).or_insert(0) += 1;
                true
            }
        }
    }
}

/// Gives back one hold of `key` that `owner` took, and drops the key when nobody holds it.
fn release(key: &str, owner: &str, exclusive: bool) {
    let mut guard = table();
    let Some(locks) = guard.as_mut() else { return };
    if let Some(holders) = locks.get_mut(key) {
        if exclusive {
            if let Some((_, depth)) = &mut holders.writer {
                *depth -= 1;
                if *depth == 0 {
                    holders.writer = None;
                }
            }
        } else if let Some(depth) = holders.readers.get_mut(owner) {
            *depth -= 1;
            if *depth == 0 {
                holders.readers.remove(owner);
            }
        }
        if holders.writer.is_none() && holders.readers.is_empty() {
            locks.remove(key);
        }
    }
}

/// Raises `message` as an exception of `exception_type` and returns it for `Err`.
fn raise(vm: &mut dyn BxVM, exception_type: &str, message: String) -> String {
    let _ = vm.raise_typed_exception(exception_type, &message, "");
    message
}

/// An attribute of the lock as text; `None` when it is missing.
fn attribute(vm: &dyn BxVM, attributes: usize, key: &str) -> Option<String> {
    let value = vm.struct_get(attributes, key);
    (!value.is_null()).then(|| vm.to_string(value))
}

/// Sets the token field `key` to a number.
fn set_number(vm: &mut dyn BxVM, token: usize, key: &str, value: f64) {
    vm.struct_set(token, key, BxValue::new_number(value));
}

/// Sets the token field `key` to text.
fn set_text(vm: &mut dyn BxVM, token: usize, key: &str, value: &str) {
    let text = BxValue::new_ptr(vm.string_new(value.to_string()));
    vm.struct_set(token, key, text);
}

/// `__bxLockBegin( attributes )`: checks the attributes of a `lock` and returns the token the other lock
/// functions take. The token holds the lock `key`, its `type`, the `deadline`, and what to do on a timeout.
///
/// - `name` or `scope`: one is required; `name` wins. The key is the lower-case name, or `scope_lock_` and the
///   lock name of the scope.
/// - `type`: `exclusive` (the default) or `readonly`.
/// - `timeout`: seconds to wait, a whole number of at least 0; 0 waits without end.
/// - `throwOnTimeout`: true (the default) raises a `lock` exception on a timeout; false skips the body.
///
/// # Errors
///
/// A `BoxValidationException` for a bad `name`, `type` or `timeout`, an `Application` exception when neither
/// `name` nor `scope` is given or the scope does not exist, as BoxLang raises them.
pub fn lock_begin(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let attributes = args.first().and_then(|value| value.as_gc_id()).ok_or("lock expects its attributes")?;
    let exclusive = match attribute(vm, attributes, "type").map(|text| text.to_ascii_lowercase()) {
        None => true,
        Some(text) if text == "exclusive" => true,
        Some(text) if text == "readonly" => false,
        Some(_) => {
            let message = "Input [type] for component [Lock] must be one of the following values: readonly, exclusive".to_string();
            return Err(raise(vm, "BoxValidationException", message));
        }
    };
    let timeout = match attribute(vm, attributes, "timeout") {
        None => 0.0,
        Some(text) => match text.trim().parse::<f64>() {
            Ok(seconds) if seconds >= 0.0 => seconds.trunc(),
            _ => {
                let message = "Input [timeout] for component [Lock] cannot be less than [0].".to_string();
                return Err(raise(vm, "BoxValidationException", message));
            }
        },
    };
    let throw_on_timeout = attribute(vm, attributes, "throwOnTimeout")
        .map(|text| !matches!(text.to_ascii_lowercase().as_str(), "false" | "no" | "0"))
        .unwrap_or(true);
    let key = match (attribute(vm, attributes, "name"), attribute(vm, attributes, "scope")) {
        (Some(name), _) if name.is_empty() => {
            let message = "Input [name] for component [Lock] cannot be shorter than [1] character(s).".to_string();
            return Err(raise(vm, "BoxValidationException", message));
        }
        (Some(name), _) => name.to_lowercase(),
        (None, Some(scope)) => {
            let lock_name = vm.named_scope(&scope).and_then(|id| vm.scope_lock_name(id));
            match lock_name {
                Some(lock_name) => format!("scope_lock_{lock_name}"),
                None => {
                    let message = format!("The requested scope name [{scope}] was not located in any context");
                    return Err(raise(vm, "Application", message));
                }
            }
        }
        (None, None) => {
            let message = "Lock requires either a 'name' or 'scope' attribute to be provided.".to_string();
            return Err(raise(vm, "Application", message));
        }
    };
    let token = vm.struct_new();
    set_text(vm, token, "key", &key);
    let holder = owner(vm);
    set_text(vm, token, "owner", &holder);
    set_number(vm, token, "exclusive", f64::from(exclusive as u8));
    set_number(vm, token, "timeout", timeout);
    set_number(vm, token, "deadline", if timeout > 0.0 { now_ms() + timeout * 1000.0 } else { 0.0 });
    set_number(vm, token, "throwontimeout", f64::from(throw_on_timeout as u8));
    // 0: waiting, 1: holding the lock, 2: gave up (the body is skipped).
    set_number(vm, token, "state", 0.0);
    Ok(BxValue::new_ptr(token))
}

/// `__bxLockTry( token )`: tries to take the lock of a [`lock_begin`] token. True when the wait is over: the
/// lock is held, or the timeout passed with `throwOnTimeout="false"` (see [`lock_held`]). False after yielding
/// to the other fibers, so the caller tries again.
///
/// # Errors
///
/// A `lock` exception `Timeout of [N] seconds reached while waiting to acquire lock [key]` when the timeout
/// passes and `throwOnTimeout` is true.
pub fn lock_try(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let token = args.first().and_then(|value| value.as_gc_id()).ok_or("lock expects its token")?;
    let key = vm.to_string(vm.struct_get(token, "key"));
    let owner = vm.to_string(vm.struct_get(token, "owner"));
    let exclusive = vm.struct_get(token, "exclusive").as_number() != 0.0;
    if try_acquire(&key, &owner, exclusive) {
        set_number(vm, token, "state", 1.0);
        return Ok(BxValue::new_bool(true));
    }
    let deadline = vm.struct_get(token, "deadline").as_number();
    if deadline > 0.0 && now_ms() >= deadline {
        if vm.struct_get(token, "throwontimeout").as_number() != 0.0 {
            let seconds = vm.struct_get(token, "timeout").as_number();
            let message = format!("Timeout of [{seconds}] seconds reached while waiting to acquire lock [{key}]");
            return Err(raise(vm, "lock", message));
        }
        set_number(vm, token, "state", 2.0);
        return Ok(BxValue::new_bool(true));
    }
    // Let the other fibers run, and give a thread that holds the lock a moment.
    vm.sleep(1);
    std::thread::yield_now();
    Ok(BxValue::new_bool(false))
}

/// `__bxLockHeld( token )`: whether the token holds its lock, so the body runs.
pub fn lock_held(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let token = args.first().and_then(|value| value.as_gc_id()).ok_or("lock expects its token")?;
    Ok(BxValue::new_bool(vm.struct_get(token, "state").as_number() == 1.0))
}

/// `__bxScopeNew( name )`: a new empty struct that is the scope `name` (`application`, `session`, ...), so `lock scope=`
/// and `getLockName()` know it. A program wrapped by an `Application.bx` (CLI and native binaries) gets its
/// `application` scope from this, the way the server's request scopes are made.
///
/// # Errors
///
/// When `name` is not a scope name.
pub fn scope_new(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let name = args.first().map(|value| vm.to_string(*value)).unwrap_or_default();
    if crate::types::ScopeKind::from_name(&name).is_none() {
        return Err(format!("[{name}] is not a scope name"));
    }
    let id = vm.struct_new();
    vm.struct_set_scope(id, &name);
    Ok(BxValue::new_ptr(id))
}

/// `__bxLockEnd( token )`: gives the lock back once; does nothing for a token that never held it.
pub fn lock_end(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let token = args.first().and_then(|value| value.as_gc_id()).ok_or("lock expects its token")?;
    if vm.struct_get(token, "state").as_number() == 1.0 {
        let key = vm.to_string(vm.struct_get(token, "key"));
        let owner = vm.to_string(vm.struct_get(token, "owner"));
        release(&key, &owner, vm.struct_get(token, "exclusive").as_number() != 0.0);
        set_number(vm, token, "state", 3.0);
    }
    Ok(BxValue::new_null())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readers_share_and_a_writer_is_alone() {
        assert!(try_acquire("t1-key", "a", false));
        assert!(try_acquire("t1-key", "b", false));
        assert!(!try_acquire("t1-key", "c", true));
        release("t1-key", "a", false);
        assert!(!try_acquire("t1-key", "c", true));
        release("t1-key", "b", false);
        assert!(try_acquire("t1-key", "c", true));
        assert!(!try_acquire("t1-key", "a", false));
        assert!(!try_acquire("t1-key", "a", true));
        release("t1-key", "c", true);
        assert!(try_acquire("t1-key", "a", true));
        release("t1-key", "a", true);
    }

    #[test]
    fn an_owner_takes_its_own_lock_again() {
        assert!(try_acquire("t2-key", "a", true));
        assert!(try_acquire("t2-key", "a", true));
        assert!(try_acquire("t2-key", "a", false));
        release("t2-key", "a", false);
        release("t2-key", "a", true);
        assert!(!try_acquire("t2-key", "b", true));
        release("t2-key", "a", true);
        assert!(try_acquire("t2-key", "b", true));
        release("t2-key", "b", true);
    }

    #[test]
    fn a_reader_cannot_become_the_writer() {
        assert!(try_acquire("t3-key", "a", false));
        assert!(!try_acquire("t3-key", "a", true));
        release("t3-key", "a", false);
        assert!(try_acquire("t3-key", "a", true));
        release("t3-key", "a", true);
    }

    #[test]
    fn a_released_key_leaves_the_table() {
        assert!(try_acquire("t4-key", "a", true));
        release("t4-key", "a", true);
        assert!(!table().as_ref().is_some_and(|locks| locks.contains_key("t4-key")));
    }
}
