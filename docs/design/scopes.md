# Scopes

BoxLang scopes are structs. In `ortus.boxlang.runtime.scopes`, `IScope extends IStruct`, `BaseScope extends Struct implements IScope`, and every named scope (`VariablesScope`, `LocalScope`, `ArgumentsScope`, `RequestScope`, `ServerScope`, `ThisScope`, `ApplicationScope`, `SessionScope`, `ThreadScope`, `StaticScope`, `AttributesScope`) extends `BaseScope`; `ClassVariablesScope` extends `VariablesScope`. The specializations only add a name and a few rules. All the behavior (struct members, key access, final keys) lives in the base. MatchBox follows the same shape.

## Mapping

| BoxLang (Java) | MatchBox (Rust) | Where |
| :--- | :--- | :--- |
| `IScope`, the scope contract (`getName()`) | `ScopeKind` and `ScopeKind::name()`: one value per named scope | `matchbox_vm::types` |
| `BaseScope extends Struct` | a heap struct (`GcObject::Struct`) whose `BxStruct.scope` is `Some( kind )`. The struct operations are the scope operations | `types`, `vm/mod.rs` |
| `BaseScope.assignFinal()`, `finalKeys`, the "Cannot reassign final key [k] in scope [name]" messages | `BxStruct.final_keys` and `BxVM::struct_scope_name()` for the name in the message | `vm/struct_scope.rs` |
| `LocalScope`, `ArgumentsScope`, `RequestScope`, `ServerScope`, `ThreadScope`, `ApplicationScope`, `SessionScope`, `StaticScope`, `AttributesScope`; the web scopes `url`, `form`, `cgi`, `cookie` | a tagged heap struct. `local` and `arguments` are made with `VM::scope_new( kind )`, `request`, `server`, `static` and `bxthread` are tagged by the VM, the web scopes and the session by their host through `BxVM::struct_set_scope()` | `vm/mod.rs`, `matchbox-server` |
| `VariablesScope` / `ClassVariablesScope` | the `variables` proxy (`VariablesScopeProxy`), because MatchBox keeps a class's variables in a map of the instance and the script's variables in the VM globals. `vm/scope.rs` gives it the struct operations (`scope_keys`, `scope_put`, `scope_remove`) so the `struct_*` operations treat it like any struct | `vm/scope.rs` |
| `BaseScope.getLockName()` | `VM::scope_lock_name` and the `__bxscopelockname` member | `vm/scope.rs`, `bifs/system.rs` |
| `Struct` member functions (`keyExists`, `count`, `each`, ...) reached through `FunctionService.getMemberMethod( name, STRUCT )` | `VM::scope_member_bif`, the one member table for structs and scopes | `vm/scope.rs` |
| `ClassVariablesScope.dereferenceAndInvoke()`: a stored function first, then a struct member, then `onMissingMethod` | the NativeObject branch of `execute_call` | `vm/mod.rs` |
| `ThisScope` | the class instance. BoxLang dispatches `this.name()` as a method call on the class, so `this.keyExists( "a" )` fails there with "Method 'keyExists' not found"; MatchBox does the same | |

## Lock names

`BaseScope.getLockName()` is `scopeName + hash`, made on demand, so the same scope instance always names the same lock. `scope.getLockName()` does the same: `VM::scope_lock_name` gives the scope's name followed by the heap id of the scope's struct (`local12`), which is stable for the life of the scope. A `variables` scope reached through a proxy takes the address of the class's variables map; the script's one `variables` scope is `variables0`. A struct that is not a scope has no such member and fails with the BoxLang message `Error getting method [getLockName] for class [ortus.boxlang.runtime.types.Struct]`. The `lock` component uses it: `lock scope="request"` takes the lock named `scope_lock_` followed by the request scope's lock name, as BoxLang's `Lock` does (`getScopeNearby( scope ).getLockName()`). See the next section.

## The lock component

`lock name="..." | scope="..." type="exclusive|readonly" timeout="seconds" throwOnTimeout="true|false" { body }` follows BoxLang's `Lock`: a table of read/write locks for the whole process, keyed by the lower-case `name`, or by `scope_lock_` plus the lock name of the scope (`VM::named_scope` finds the scope by name the way the running code would; the names are those of `ScopeKind`). Any number of `readonly` locks on a key, or one `exclusive`; a fiber or thread may take a key it holds again; a `readonly` holder cannot raise itself to `exclusive` (it waits, as `ReentrantReadWriteLock` does). `timeout="0"` waits without end. A timeout raises a `lock` exception, `Timeout of [N] seconds reached while waiting to acquire lock [key]`, or skips the body with `throwOnTimeout="false"`.

The compiler writes the component as `__bxLockBegin( attributes )`, a `while ( !__bxLockTry( token ) )` loop, and a `try { if ( __bxLockHeld( token ) ) { body } } finally { __bxLockEnd( token ) }` (`bifs/lock.rs`). A fiber that has to wait yields to the other fibers on each failed try (a 1 ms sleep), so a holder that `sleep()`s lets the waiter run and be refused; `return`, `break`, `continue` and a thrown error in the body give the lock back. The table is shared by every VM of the process, so web requests on different threads exclude each other by name; a scope lock name holds the heap id of the scope, which differs from VM to VM, so `lock scope="application"` in two request VMs does not collide (use `name` for that).

The `application` scope in the CLI: BoxLang's script context loads an `Application.bx` found in the script's folder, so `lock scope="application"` works there and throws `Application: The requested scope name [application] was not located in any context` only when there is none. MatchBox does the same: a program compiled next to an `Application.bx` that holds a class is wrapped (`src/app_descriptor.rs`), and the wrapper makes `application` with `__bxScopeNew( "application" )`, a tagged scope like the server's, so `lock scope="application"` and `application.getLockName()` work from source and in a `--target native` binary (the wrapper is compiled in, so the binary needs no `Application.bx` at run time). Without an `Application.bx` there is no `application` and the lock throws the exception above. `tests/language_oracle/folders/lock_application_with` and `lock_application_without` hold both cases, recorded from BoxLang 1.20 and run from source and as a native binary. `this` is not a scope that `lock scope="this"` finds.

## The `variables` scope stays a proxy

Every other scope is a heap struct with a `ScopeKind`. `variables` is not, and the reason is storage, not behavior. A class's variables live in a Rust map shared with the instance (the `this` and `variables` of one object are two views of one object), and the script's variables are the VM's global slots, which the compiler and the JIT address by index and cache by a namespace number. A heap struct for either would be a second copy of that data, or would force every global access and every class member access through a struct, which is a rewrite of the global and class storage and a slowdown on the hot path. The proxy (`VariablesScopeProxy`) is instead given the same operations as the struct scopes (`scope_keys`, `scope_put`, `scope_remove`, `scope_get`), is answered by the same member table, reports `isStruct()` true, supports `variables[ "a" ]`, and has the scope name `variables` and a lock name. What a proxy cannot do is carry a `BxStruct.scope` tag, so code that asks `struct_scope_name( id )` of the proxy gets the default; the final-key messages never reach it, because `variables` keys are not final in MatchBox.

## Not ported

- `getBoxMeta()` on a scope is the existing `$bx` support for structs and `variables`.
- In the BoxLang CLI the `application` scope exists only next to an `Application.bx`; there it has a `getLockName()`, and `scope_lock_` plus that name is what `lock scope="application"` takes (the `lock_application_with` folder case checks that a named lock of that name waits for the scope lock).
- The script-level `variables` scope lists the prelude functions the program uses, as the VM keeps them with the script's functions.

## Checked against BoxLang 1.20

`tests/language_oracle/cases/22_scope_members.bxs` (variables, local, arguments, request, server), `25_scope_lock_names.bxs` (`getLockName` on variables, local, arguments, request, server), `26_thread_scope.bxs` (bxthread), `tests/variables_scope_call.rs` (a class's `variables`, and `this`), and `web_scopes_answer_the_struct_member_functions` in `matchbox-server` (url, form, cookie, cgi, request) and `application_and_session_scopes_answer_the_struct_member_functions` (application, session; the CLI runs of the same calls print the same values).
