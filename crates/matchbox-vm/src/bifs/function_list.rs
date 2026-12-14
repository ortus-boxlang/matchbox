//! `getFunctionList()`.
//!
//! BoxLang answers with one struct per global function (BIF): an ordered, case-insensitive struct keyed by the
//! function's name, each value `{ module, className, namespace, arguments, isGlobal }`, where `arguments` holds
//! `{ validators, annotations, type, required, documentation, defaultValue }` per declared argument. This module
//! builds the same answer from what the VM has: the native built-ins that are registered, and the built-ins
//! written in BoxLang (the prelude and the module BIFs).
//!
//! The spelling of a function's name, and the spelling, type and requiredness of each of its arguments, come from
//! `boxlang_functions.txt`, a table of the BoxLang 1.20 BIFs (made by `boxlang_functions.bxs`), for the functions
//! and arguments MatchBox has. Nothing is listed that MatchBox does not have: a function or argument that is
//! only in the table is not an entry. Differences that remain are in `docs/differences-from-boxlang.md`.
use crate::types::{BxVM, BxValue, FunctionParameter, ParamDefault};
use std::{collections::HashMap, sync::OnceLock};

/// A BoxLang argument: its spelling, type and whether it is required.
struct BoxLangArgument {
    name: &'static str,
    kind: &'static str,
    required: bool,
}

/// A BoxLang global function: its spelling and arguments.
struct BoxLangFunction {
    name: &'static str,
    arguments: Vec<BoxLangArgument>,
}

/// The BoxLang 1.20 function table, by lower-case name.
fn boxlang_functions() -> &'static HashMap<String, BoxLangFunction> {
    static TABLE: OnceLock<HashMap<String, BoxLangFunction>> = OnceLock::new();
    TABLE.get_or_init(|| {
        include_str!("boxlang_functions.txt")
            .lines()
            .filter_map(|line| {
                let (name, rest) = line.split_once('|')?;
                let arguments = rest
                    .split(';')
                    .filter(|argument| !argument.is_empty())
                    .filter_map(|argument| {
                        // A type may hold a colon (`function:Function`), so the name is up to the first one and
                        // the flag after the last one.
                        let (name, rest) = argument.split_once(':')?;
                        let (kind, required) = rest.rsplit_once(':')?;
                        Some(BoxLangArgument { name, kind, required: required == "1" })
                    })
                    .collect();
                Some((name.to_lowercase(), BoxLangFunction { name, arguments }))
            })
            .collect()
    })
}

/// A struct value holding `text`.
fn text(vm: &mut dyn BxVM, text: &str) -> BxValue {
    BxValue::new_ptr(vm.string_new(text.to_string()))
}

/// The `defaultValue` of an argument: what MatchBox declares, or null.
fn default_value(vm: &mut dyn BxVM, default: ParamDefault) -> BxValue {
    match default {
        ParamDefault::None => BxValue::new_null(),
        ParamDefault::Bool(value) => BxValue::new_bool(value),
        ParamDefault::Int(value) => BxValue::new_number(value as f64),
        ParamDefault::Num(value) => BxValue::new_number(value),
        ParamDefault::Str(value) => text(vm, value),
    }
}

/// The entry for one argument. `known` is BoxLang's argument of the same name, when there is one.
fn argument_entry(vm: &mut dyn BxVM, parameter: &FunctionParameter, known: Option<&BoxLangArgument>) -> usize {
    let ordered = ["ordered".to_string()];
    let entry = vm.struct_new_with_options(&ordered);
    let validators = vm.array_new();
    let annotations = vm.struct_new();
    let documentation = vm.struct_new();
    let kind = text(vm, known.map_or("any", |argument| argument.kind));
    let required = known.map_or(parameter.required, |argument| argument.required);
    let default = default_value(vm, parameter.default);
    vm.struct_set(entry, "validators", BxValue::new_ptr(validators));
    vm.struct_set(entry, "annotations", BxValue::new_ptr(annotations));
    vm.struct_set(entry, "type", kind);
    vm.struct_set(entry, "required", BxValue::new_bool(required));
    vm.struct_set(entry, "documentation", BxValue::new_ptr(documentation));
    vm.struct_set(entry, "defaultValue", default);
    entry
}

/// `getFunctionList()`: the registered global functions, as described in the module documentation.
///
/// Per function: `module` and `namespace` are `---` (BoxLang prints that for a core function), `className` is empty
/// (there is no Java class), `isGlobal` is true. The key is the function's BoxLang spelling (`ArrayAppend`) when
/// BoxLang has the function, else the name MatchBox registers it under. Each argument MatchBox declares is listed
/// in MatchBox's order, with BoxLang's spelling, `type` and `required` when BoxLang has an argument of that name
/// and `any` and "has no default" otherwise; `defaultValue` is MatchBox's own default.
///
/// The functions written in BoxLang are listed when the program mentions `getFunctionList`: the compiler then
/// keeps all of them and records their names (see `__mb_prelude_functions`). Helpers whose name starts with an
/// underscore (`__bx...`, `_arrayIsCallback`) are the VM's own and are never listed.
pub fn get_function_list(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    let ordered = ["ordered".to_string()];
    let list = vm.struct_new_with_options(&ordered);
    let table = boxlang_functions();
    for function in vm.global_function_descriptors().into_iter().filter(|function| !function.name.starts_with('_')) {
        let known = table.get(&function.name.to_lowercase());
        let arguments = vm.struct_new_with_options(&ordered);
        for parameter in &function.parameters {
            let counterpart = known.and_then(|known| {
                known.arguments.iter().find(|argument| argument.name.eq_ignore_ascii_case(&parameter.name))
            });
            let name = counterpart.map_or(parameter.name.as_str(), |argument| argument.name);
            let entry = argument_entry(vm, parameter, counterpart);
            vm.struct_set(arguments, name, BxValue::new_ptr(entry));
        }
        let entry = vm.struct_new_with_options(&ordered);
        for (key, value) in [("module", "---"), ("className", ""), ("namespace", "---")] {
            let value = text(vm, value);
            vm.struct_set(entry, key, value);
        }
        vm.struct_set(entry, "arguments", BxValue::new_ptr(arguments));
        vm.struct_set(entry, "isGlobal", BxValue::new_bool(true));
        vm.struct_set(list, known.map_or(function.name.as_str(), |known| known.name), BxValue::new_ptr(entry));
    }
    Ok(BxValue::new_ptr(list))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_has_the_boxlang_spelling_and_types() {
        let abs = &boxlang_functions()["abs"];
        assert_eq!(abs.name, "Abs");
        assert_eq!((abs.arguments[0].name, abs.arguments[0].kind, abs.arguments[0].required), ("value", "numeric", true));
        let append = &boxlang_functions()["arrayappend"];
        assert_eq!(append.name, "ArrayAppend");
        assert_eq!(append.arguments.len(), 3);
        assert!(boxlang_functions().len() > 700);
        // A type can hold a colon.
        let map = &boxlang_functions()["arraymap"];
        assert_eq!((map.arguments[1].name, map.arguments[1].kind, map.arguments[1].required), ("callback", "function:Function", true));
    }
}
