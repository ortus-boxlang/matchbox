# Scopes

BoxLang scopes are structs. In `ortus.boxlang.runtime.scopes`, `IScope extends IStruct`, `BaseScope extends Struct implements IScope`, and every named scope (`VariablesScope`, `LocalScope`, `ArgumentsScope`, `RequestScope`, `ServerScope`, `ThisScope`, `ApplicationScope`, `SessionScope`, `ThreadScope`, `StaticScope`, `AttributesScope`) extends `BaseScope`; `ClassVariablesScope` extends `VariablesScope`. The specializations only add a name and a few rules. All the behavior (struct members, key access, final keys) lives in the base. MatchBox follows the same shape.

## Mapping

| BoxLang (Java) | MatchBox (Rust) | Where |
| :--- | :--- | :--- |
| `IScope`, the scope contract (`getName()`) | `ScopeKind` and `ScopeKind::name()`: one value per named scope | `matchbox_vm::types` |
| `BaseScope extends Struct` | a heap struct (`GcObject::Struct`) whose `BxStruct.scope` is `Some( kind )`. The struct operations are the scope operations | `types`, `vm/mod.rs` |
| `BaseScope.assignFinal()`, `finalKeys`, the "Cannot reassign final key [k] in scope [name]" messages | `BxStruct.final_keys` and `BxVM::struct_scope_name()` for the name in the message | `vm/struct_scope.rs` |
| `LocalScope`, `ArgumentsScope`, `RequestScope`, `ServerScope`, `ApplicationScope`, `SessionScope`, `StaticScope`, `AttributesScope`; the web scopes `url`, `form`, `cgi`, `cookie` | a tagged heap struct. `request`, `server`, `static` are tagged by the VM, the web scopes by their host through `BxVM::struct_set_scope()` | `vm/mod.rs`, `matchbox-server` |
| `VariablesScope` / `ClassVariablesScope` | the `variables` proxy (`VariablesScopeProxy`), because MatchBox keeps a class's variables in a map of the instance and the script's variables in the VM globals. `vm/scope.rs` gives it the struct operations (`scope_keys`, `scope_put`, `scope_remove`) so the `struct_*` operations treat it like any struct | `vm/scope.rs` |
| `Struct` member functions (`keyExists`, `count`, `each`, ...) reached through `FunctionService.getMemberMethod( name, STRUCT )` | `VM::scope_member_bif`, the one member table for structs and scopes | `vm/scope.rs` |
| `ClassVariablesScope.dereferenceAndInvoke()`: a stored function first, then a struct member, then `onMissingMethod` | the NativeObject branch of `execute_call` | `vm/mod.rs` |
| `ThisScope` | the class instance. BoxLang dispatches `this.name()` as a method call on the class, so `this.keyExists( "a" )` fails there with "Method 'keyExists' not found"; MatchBox does the same | |

## Not ported

- `getLockName()`: nothing in MatchBox locks on a scope object yet.
- `getBoxMeta()` on a scope is the existing `$bx` support for structs and `variables`.
- `ThreadScope`: the `thread` component does not create a `bxthread` scope yet.
- The script-level `variables` scope lists the prelude functions the program uses, as the VM keeps them with the script's functions.

## Checked against BoxLang 1.20

`tests/language_oracle/cases/22_scope_members.bxs` (variables, local, arguments, request, server), `tests/variables_scope_call.rs` (a class's `variables`, and `this`), and `web_scopes_answer_the_struct_member_functions` in `matchbox-server` (url, form, cookie, cgi, request).
