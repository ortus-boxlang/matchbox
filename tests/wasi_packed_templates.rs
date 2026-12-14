//! The WASI runner (`--target wasi` and `--target wasm`) serves packed templates through the one path resolver.
//!
//! The runner cannot run in a test process, so the first test follows its steps with the shared pieces: the
//! program envelope a build patches into the stub is decoded, [`Application::install_packed`] installs it, and
//! the runner's `include` ([`matchbox_vm::templates::include_bif`]) serves a template. The second test builds a
//! real `.wasm` and runs it with `node` when both the WASI stub and `node` exist.

use matchbox_vm::{bundle::Application, templates::include_bif, types::BxNativeFunction, vm::VM};
use std::{collections::HashMap, fs, path::{Path, PathBuf}, process::Command};

/// The real path of `path`, as a plain path on Windows: `canonicalize` gives a `\\?\` path there, which keeps `/` as a
/// character and which node cannot resolve. On macOS the real path matters too: the temporary folder is a link, and the
/// working folder the program sees is the real one.
fn real_path(path: &Path) -> PathBuf {
    let real = fs::canonicalize(path).unwrap();
    match real.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(plain) if !plain.starts_with("UNC") => PathBuf::from(plain),
        _ => real,
    }
}

/// A project folder with the given files, under a fresh temporary folder.
fn project(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("matchbox-wasi-{}-{}", std::process::id(), name));
    let _ = fs::remove_dir_all(&dir);
    for (file, body) in files {
        let path = dir.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    real_path(&dir)
}

const VIEWS: [(&str, &str); 2] = [
    ("views/page.bxm", "<bx:output>page(<bx:script>include 'part.bxm';</bx:script>)</bx:output>"),
    ("views/part.bxm", "<bx:output>part</bx:output>"),
];

#[test]
fn the_program_a_wasi_build_embeds_serves_its_templates_to_include() {
    let root = project("shared", &VIEWS);
    let mapping = matchbox_compiler::mappings::Mapping::new("/", &root, false);
    let compiled = matchbox_compiler::templates::compile_dir(&root.join("main.bxs"), &[mapping.clone()], false).unwrap();
    let source = "v = \"/views/PAGE.bxm\"; include v;";
    let ast = matchbox_compiler::parser::parse(source, Some("main.bxs")).unwrap();
    let chunk = matchbox_compiler::compile_with_treeshaking("main.bxs", &ast, source, compiled.keep_symbols.clone(), false, false, false, &[]).unwrap();

    // what produce_wasi_binary patches into the stub, and what the runner reads back
    let application = Application {
        chunk,
        modules: Vec::new(),
        resources: Default::default(),
        mappings: vec![matchbox_vm::paths::PathMapping::new(&mapping.name, mapping.path.clone(), false)],
        modules_home: None,
        scheduler: None,
        templates: compiled.templates,
    };
    let embedded = matchbox_vm::types::shared::encode(&application).unwrap();
    // the folders it was built from are gone: the program has to serve every template itself
    fs::remove_dir_all(&root).unwrap();

    let mut application: Application = matchbox_vm::types::shared::decode(&embedded).unwrap();
    let mut bifs = HashMap::new();
    bifs.insert("__bxinclude".to_string(), include_bif as BxNativeFunction);
    let mut vm = VM::new_with_bifs(bifs, HashMap::new());
    application.install_packed(&mut vm);
    vm.output_buffer = Some(String::new());
    let mut chunk = application.chunk;
    chunk.reconstruct_functions();
    vm.interpret(chunk).unwrap();
    assert_eq!(vm.output_buffer.take().unwrap_or_default().trim(), "page(part)");
}

#[test]
fn a_wasm_module_runs_its_packed_templates_with_node() {
    let root = project("node", &[("app/main.bxs", "v = \"/app/views/PAGE.bxm\"; include v;\nprintln( \"\" );\ninclude \"views/page.bxm\";\n"), ("app/views/page.bxm", VIEWS[0].1), ("app/views/part.bxm", VIEWS[1].1)]);
    let node = Command::new("node").arg("--version").output();
    if node.is_err() {
        eprintln!("skipping: no node to run the WASI module");
        return;
    }
    for target in ["wasi", "wasm"] {
        let out = root.join(format!("{target}.wasm"));
        let built = Command::new(env!("CARGO_BIN_EXE_matchbox"))
            .current_dir(&root)
            .args(["--target", target, "--output", out.to_str().unwrap(), "app/main.bxs"])
            .output()
            .unwrap();
        let text = format!("{}{}", String::from_utf8_lossy(&built.stdout), String::from_utf8_lossy(&built.stderr));
        if !built.status.success() {
            // The WASI runner stub is only embedded when the wasm32-wasip1 target is installed.
            assert!(text.contains("stub"), "{text}");
            eprintln!("skipping: {text}");
            return;
        }
        let runner = root.join("run.mjs");
        fs::write(&runner, "import { WASI } from 'node:wasi'; import { readFileSync } from 'node:fs';\nconst wasi = new WASI({ version: 'preview1', args: ['p'], env: {}, preopens: {} });\nconst m = await WebAssembly.compile(readFileSync(process.argv[2]));\nconst i = await WebAssembly.instantiate(m, wasi.getImportObject());\nwasi.start(i);\n").unwrap();
        // run from another folder than the build's: the packed templates are all the program has
        let elsewhere = project(&format!("node-{target}"), &[("keep.txt", "")]);
        let ran = Command::new("node").current_dir(&elsewhere).args(["--no-warnings", runner.to_str().unwrap(), out.to_str().unwrap()]).output().unwrap();
        let text = format!("{}{}", String::from_utf8_lossy(&ran.stdout), String::from_utf8_lossy(&ran.stderr));
        assert!(ran.status.success(), "{target}: {text}");
        assert_eq!(text.lines().next(), Some("page(part)"), "{target}: {text}");
        assert!(Path::new(&out).exists());
    }
}
