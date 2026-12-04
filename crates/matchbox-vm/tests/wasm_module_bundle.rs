//! A module bundle built by the native `matchbox --build-module` loads and runs in the WebAssembly VM.
//!
//! Run it with `crates/matchbox-vm/tests/wasm/run-module-bundle.sh`, which builds the fixture bundle and
//! runs this test under Node. Without `MB_BUNDLE` (the bundle's path) the test does nothing.
#![cfg(all(target_arch = "wasm32", feature = "js"))]

use matchbox_vm::{
    bundle::LoadedModules,
    module_bundle::{ModuleBundle, order_modules},
    types::BxVM,
    vm::VM,
};
use std::path::Path;
use wasm_bindgen::prelude::*;
use wasm_bindgen_test::*;

#[wasm_bindgen(module = "fs")]
extern "C" {
    /// Node's `fs.readFileSync`.
    #[wasm_bindgen(js_name = readFileSync, catch)]
    fn read_file(path: &str) -> Result<js_sys::Uint8Array, JsValue>;
}

/// The path of the fixture bundle, from the `MB_BUNDLE` environment variable of the Node process.
fn bundle_path() -> Option<String> {
    js_sys::eval("process.env.MB_BUNDLE").ok().and_then(|value| value.as_string())
}

#[wasm_bindgen_test]
fn a_bundle_built_on_the_host_runs_in_webassembly() {
    let Some(path) = bundle_path() else { return };
    let bytes = read_file(&path).unwrap().to_vec();
    let bundle = ModuleBundle::from_bytes(&bytes).unwrap();
    let mut vm = VM::new();
    let modules = order_modules(bundle.modules).unwrap();
    let loaded = LoadedModules::load(&mut vm, modules, Path::new("")).unwrap();
    let function = vm.get_global("__mb_bif_function_greeter__0").expect("the bundle's BIF is registered");
    let result = vm.call_function_value(function, vec![], None).unwrap();
    // the BIF reads the module's own resource, which the bundle packed
    assert_eq!(vm.to_string(result), "hi:greeter file");
    loaded.unload(&mut vm).unwrap();
}

#[wasm_bindgen_test]
fn damaged_bytes_are_refused_with_a_message() {
    let error = ModuleBundle::from_bytes(b"not a bundle").err().unwrap();
    assert!(error.to_string().contains("not a MatchBox module bundle"));
}
