use matchbox_vm::{Chunk, vm::VM};
use anyhow::Result;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use std::env as std_env;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use std::fs;
use postcard;

/// mimalloc serves the VM's many small, short-lived allocations faster than the system allocator.
#[cfg(all(feature = "mimalloc", not(target_family = "wasm")))]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
const MAGIC_FOOTER: &[u8; 8] = b"BOXLANG\x03"; // \x03: no source text, typed annotations; \x02: classes and interfaces are stored once (types::shared)

// ---------------------------------------------------------------------------
// WASM Entry Points (Web/Node)
// ---------------------------------------------------------------------------

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod wasm {
    use super::*;
    use js_sys::{Array, Error};
    use wasm_bindgen::JsValue;
    use wasm_bindgen::prelude::*;
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::collections::HashMap;
    use matchbox_vm::types::BxVM;
    use matchbox_vm::vm::gc::RootedValue;

    fn as_js_error(message: impl Into<String>) -> JsValue {
        Error::new(&message.into()).into()
    }

    #[wasm_bindgen]
    pub fn run_bytecode(bytecode: &[u8]) -> Result<String, JsValue> {
        console_error_panic_hook::set_once();
        let mut chunk: Chunk = matchbox_vm::types::shared::decode(bytecode)
            .map_err(|e| JsValue::from_str(&format!("Deserialize Error: {}", e)))?;
        chunk.reconstruct_functions();
        
        let mut vm = VM::new();
        let res = vm.interpret_sync(chunk)
            .map_err(|e| JsValue::from_str(&format!("Runtime Error: {}", e)))?;
        
        Ok(res.to_string())
    }

    #[wasm_bindgen]
    pub struct BoxLangVM {
        vm: VM,
        chunk: Option<Rc<RefCell<Chunk>>>,
        /// Compiled modules added with `add_module`, loaded together before the program runs.
        modules: Vec<matchbox_vm::bundle::Module>,
        loaded: Option<matchbox_vm::bundle::LoadedModules>,
        /// Calls started with `start` and not yet finished. Retained so the GC keeps
        /// their futures alive while the host waits.
        calls: HashMap<u32, Rc<RootedValue>>,
        next_call: u32,
    }

    #[wasm_bindgen]
    impl BoxLangVM {
        #[wasm_bindgen(constructor)]
        pub fn new() -> BoxLangVM {
            console_error_panic_hook::set_once();
            BoxLangVM {
                vm: VM::new(),
                chunk: None,
                modules: Vec::new(),
                loaded: None,
                calls: HashMap::new(),
                next_call: 1,
            }
        }

        /// Adds a compiled `.bxb` module bundle (built with `matchbox --build-module`) that the host fetched.
        /// Call it for every module before `load_bytecode`; they load together, in dependency order, when
        /// the program loads. A bundle with a native library is refused: WebAssembly cannot load one.
        pub fn add_module(&mut self, bytes: &[u8]) -> Result<(), JsValue> {
            if self.loaded.is_some() {
                return Err(as_js_error("Error: add modules before load_bytecode"));
            }
            let res = (|| -> Result<()> {
                let bundle = matchbox_vm::module_bundle::ModuleBundle::from_bytes(bytes)?;
                for module in bundle.modules {
                    if self.modules.iter().any(|m| m.name.eq_ignore_ascii_case(&module.name)) {
                        anyhow::bail!("Module {} was added twice", module.name);
                    }
                    self.modules.push(module);
                }
                Ok(())
            })();
            res.map_err(|e| js_sys::Error::new(&format!("Error: {}", e)).into())
        }

        /// Runs the shutdown hooks of the added modules. Call it before the page drops the VM.
        pub fn unload_modules(&mut self) -> Result<(), JsValue> {
            match self.loaded.take() {
                Some(loaded) => loaded.unload(&mut self.vm).map_err(|e| as_js_error(format!("Error: {}", e))),
                None => Ok(()),
            }
        }

        pub fn load_bytecode(&mut self, bytes: &[u8]) -> Result<(), JsValue> {
            let res = (|| -> Result<()> {
                let mut chunk: Chunk = matchbox_vm::types::shared::decode(bytes)?;
                chunk.reconstruct_functions();
                if self.loaded.is_none() && !self.modules.is_empty() {
                    let modules = matchbox_vm::module_bundle::order_modules(std::mem::take(&mut self.modules))?;
                    self.loaded = Some(matchbox_vm::bundle::LoadedModules::load(&mut self.vm, modules, std::path::Path::new(""))?);
                }
                let chunk_rc = Rc::new(RefCell::new(chunk.clone()));
                self.chunk = Some(chunk_rc);
                self.vm.interpret_sync(chunk)?;
                Ok(())
            })();
            res.map_err(|e| js_sys::Error::new(&format!("Error: {}", e)).into())
        }

        pub fn vm_ptr(&self) -> usize {
            &self.vm as *const VM as usize
        }

        /// Identifies this VM to the JS host. Call before `load_bytecode`.
        pub fn set_host_id(&mut self, host_id: usize) {
            self.vm.host_id = host_id;
        }

        pub fn pump(&mut self) -> Result<(), JsValue> {
            self.vm
                .pump_until_blocked()
                .map_err(|e| as_js_error(format!("Error: {}", e)))
        }

        /// Starts `name(...args)` as its own fiber and returns a handle for `poll`.
        /// Synchronous, so any number of calls can be in flight on one VM.
        pub fn start(&mut self, name: &str, args: Array) -> Result<u32, JsValue> {
            let func = self.vm.get_global(name)
                .ok_or_else(|| as_js_error(format!("Function {} not found", name)))?;

            let mut bx_args = Vec::new();
            for i in 0..args.length() {
                bx_args.push(self.vm.js_to_bx(args.get(i)));
            }

            let future = self.vm.start_call_function_value(func, bx_args)
                .map_err(|e| as_js_error(format!("Error: {}", e)))?;
            let root = self.vm.retain_value(future).map_err(as_js_error)?;
            let handle = self.next_call;
            self.next_call += 1;
            self.calls.insert(handle, root);
            Ok(handle)
        }

        /// Returns `{ done: false }` while the call is running and `{ done: true, value }` when it
        /// has finished. A failed call throws. A finished handle is released.
        pub fn poll(&mut self, handle: u32) -> Result<JsValue, JsValue> {
            let root = self.calls.get(&handle)
                .ok_or_else(|| as_js_error(format!("Unknown call handle {}", handle)))?;
            let future = self.vm.read_retained_value(root).map_err(as_js_error)?;
            let state = self.vm
                .future_state(future)
                .map_err(|e| as_js_error(format!("Error: {}", e)))?;
            let result = js_sys::Object::new();
            match state {
                matchbox_vm::vm::HostFutureState::Pending => {
                    js_sys::Reflect::set(&result, &"done".into(), &JsValue::FALSE)?;
                }
                matchbox_vm::vm::HostFutureState::Completed(value) => {
                    js_sys::Reflect::set(&result, &"done".into(), &JsValue::TRUE)?;
                    js_sys::Reflect::set(&result, &"value".into(), &self.vm.bx_to_js(&value))?;
                    self.calls.remove(&handle);
                }
                matchbox_vm::vm::HostFutureState::Failed(error) => {
                    let message = self.vm.format_error_value(error);
                    self.calls.remove(&handle);
                    return Err(as_js_error(message));
                }
            }
            Ok(result.into())
        }
    }

}

// ---------------------------------------------------------------------------
// Native Entry Point (CLI)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// WASI embedded bytecode
//
// A WASI module cannot read its own file, so `matchbox --target wasi` patches the
// bytecode into this region of the stub (see `produce_wasi_binary` in src/lib.rs).
// Layout: [0..8] magic "BXLG\0\0\0\x01", [8..12] bytecode length (u32 LE), [12..] bytecode.
// ---------------------------------------------------------------------------
#[cfg(target_os = "wasi")]
mod wasi_embed {
    use super::*;

    const EMBED_CAPACITY: usize = 1024 * 1024; // keep in sync with produce_wasi_binary

    #[used]
    #[no_mangle]
    static mut BOXLANG_EMBED: [u8; EMBED_CAPACITY] = {
        let mut arr = [0u8; EMBED_CAPACITY];
        arr[0] = b'B';
        arr[1] = b'X';
        arr[2] = b'L';
        arr[3] = b'G';
        arr[7] = 1;
        arr
    };

    /// The patched-in program (its bytecode, mappings and packed templates), or `None` for an unpatched stub.
    pub fn load() -> Result<Option<matchbox_vm::bundle::Application>> {
        // Safety: WASI modules run single-threaded and nothing writes to the region at run time.
        let embed: &[u8] =
            unsafe { std::slice::from_raw_parts((&raw const BOXLANG_EMBED) as *const u8, EMBED_CAPACITY) };
        if embed[0..8] != [b'B', b'X', b'L', b'G', 0, 0, 0, 1] {
            anyhow::bail!("BOXLANG_EMBED sentinel missing: the runner stub is corrupt");
        }
        let len = u32::from_le_bytes([embed[8], embed[9], embed[10], embed[11]]) as usize;
        if len == 0 {
            return Ok(None);
        }
        if 12 + len > EMBED_CAPACITY {
            anyhow::bail!("Embedded bytecode length {} exceeds the embed capacity", len);
        }
        Ok(Some(matchbox_vm::types::shared::decode(&embed[12..12 + len])?))
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn load_embedded_bytecode(_vm: &mut VM) -> Result<Chunk> {
    // The WASI program carries its packed templates and mappings, which `include` serves from now on.
    #[cfg(target_os = "wasi")]
    if let Some(mut application) = wasi_embed::load()? {
        application.install_packed(_vm);
        let mut chunk = application.chunk;
        chunk.reconstruct_functions();
        return Ok(chunk);
    }
    let exe_path = std_env::current_exe()?;
    let bytes = fs::read(exe_path)?;
    
    if bytes.len() < 16 {
        return Err(anyhow::anyhow!("Binary too small to contain bytecode"));
    }

    let footer_start = bytes.len() - 8;
    let footer = &bytes[footer_start..];
    if footer != MAGIC_FOOTER {
        return Err(anyhow::anyhow!("No embedded bytecode found"));
    }

    let len_start = footer_start - 8;
    let len_bytes = &bytes[len_start..footer_start];
    let len = u64::from_le_bytes(len_bytes.try_into()?) as usize;

    let chunk_start = len_start.checked_sub(len).ok_or_else(|| anyhow::anyhow!("Invalid embedded bytecode length"))?;
    let chunk_bytes = &bytes[chunk_start..len_start];
    
    let mut chunk: Chunk = matchbox_vm::types::shared::decode(chunk_bytes)?;
    chunk.reconstruct_functions();
    Ok(chunk)
}

// wasm32-unknown-unknown: entry points are the #[wasm_bindgen] exported fns above
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn main() {}

/// The VM for a native program: with the `bif-tui` feature it also has the terminal UI classes
/// (`createObject("rust", "tui.App")` and the widgets), like `matchbox script.bxs` built with `bif-tui`.
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "bif-tui"))]
fn new_vm() -> VM {
    let mut bifs = matchbox_tui::register_bifs();
    bifs.extend(external_bifs());
    let mut vm = VM::new_with_bifs(bifs, matchbox_tui::register_classes());
    vm.set_cli_args(std_env::args().collect());
    vm
}

/// The VM for a native program (no terminal UI classes without the `bif-tui` feature).
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), not(feature = "bif-tui")))]
fn new_vm() -> VM {
    let mut vm = VM::new_with_bifs(external_bifs(), std::collections::HashMap::new());
    vm.set_cli_args(std_env::args().collect());
    vm
}

/// The functions a native program has beyond the VM's own: `include` serves the templates compiled in at build
/// time. There is no parser or compiler in the runner.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn external_bifs() -> std::collections::HashMap<String, matchbox_vm::types::BxNativeFunction> {
    let mut bifs = std::collections::HashMap::new();
    bifs.insert("__bxinclude".to_string(), matchbox_vm::templates::include_bif as matchbox_vm::types::BxNativeFunction);
    // a scheduled task that runs a template (`__bxScheduleFetcher`) includes it through the same packed store
    bifs.insert("__bxIncludeTemplate".to_string(), matchbox_vm::templates::include_template_bif as matchbox_vm::types::BxNativeFunction);
    bifs
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn main() -> Result<()> {
    // Load ~/.matchbox.env and ./.env, set up the MatchBox home, config and logs.
    #[cfg(not(target_family = "wasm"))]
    match matchbox_utility::bootstrap::bootstrap(None, None) {
        // The services (caches, scheduler) read their settings from the layered configuration.
        Ok(runtime) => {
            matchbox_vm::services::configure(&matchbox_vm::services::ServiceConfig { raw: &runtime.config.raw, home: &runtime.home })
                .map_err(anyhow::Error::msg)?;
        }
        Err(e) => eprintln!("[matchbox] runtime home setup failed: {e}"),
    }

    // Keep the OS default Ctrl+C action: VM polling cannot interrupt blocked native calls.
    let mut vm = new_vm();
    #[cfg(feature = "jit")]
    vm.enable_jit();

    #[cfg(not(target_family = "wasm"))]
    {
        let bytes = fs::read(std_env::current_exe()?)?;
        if matchbox_vm::payload::locate(&bytes).is_ok() {
            let application = matchbox_vm::bundle::Application::from_executable(&bytes)?;
            application.run(&mut vm, &matchbox_vm::bundle::cache_root())?;
            return Ok(());
        }
    }

    // 1. Try to load embedded bytecode from the executable itself
    let chunk = match load_embedded_bytecode(&mut vm) {
        Ok(c) => c,
        Err(_) => {
            // 2. Fallback: Check for an external 'app.bxb' in the same directory
            let bytes = fs::read("app.bxb")
                .map_err(|_| anyhow::anyhow!("No embedded bytecode or app.bxb found"))?;
            #[cfg(not(target_family = "wasm"))]
            if matchbox_vm::payload::locate(&bytes).is_ok() {
                let application = matchbox_vm::bundle::Application::from_executable(&bytes)?;
                application.run(&mut vm, &matchbox_vm::bundle::cache_root())?;
                return Ok(());
            }
            let mut chunk: Chunk = match matchbox_vm::types::shared::decode(&bytes) {
                Ok(c) => c,
                Err(e) => return Err(anyhow::anyhow!("Failed to deserialize app.bxb: {}", e)),
            };
            chunk.reconstruct_functions();
            chunk
        }
    };

    // WASI: bundles in the folder named by MATCHBOX_MODULES_HOME (a preopened directory) load before the program.
    #[cfg(target_os = "wasi")]
    let loaded = match matchbox_vm::module_bundle::modules_home(None) {
        Some(home) => {
            let modules = matchbox_vm::module_bundle::order_modules(matchbox_vm::module_bundle::read_home(&home, &[])?)?;
            if modules.is_empty() {
                None
            } else {
                Some(matchbox_vm::bundle::LoadedModules::load(&mut vm, modules, std::path::Path::new(""))?)
            }
        }
        None => None,
    };
    // The services (the caches among them) start with the program and end with it, as in the command line.
    #[cfg(not(target_family = "wasm"))]
    matchbox_vm::services::start(&mut vm).map_err(anyhow::Error::msg)?;
    let ran = vm.interpret(chunk);
    #[cfg(not(target_family = "wasm"))]
    let ended = matchbox_vm::services::shutdown(&mut vm, false).map_err(anyhow::Error::msg);
    match ran {
        Ok(_val) => {
            #[cfg(target_os = "wasi")]
            if let Some(loaded) = loaded {
                loaded.unload(&mut vm)?;
            }
            // println!("Result: {}", val);
            #[cfg(not(target_family = "wasm"))]
            ended?;
            Ok(())
        }
        Err(e) => {
            eprintln!("Runtime Error: {}", e);
            std::process::exit(1);
        }
    }
}
