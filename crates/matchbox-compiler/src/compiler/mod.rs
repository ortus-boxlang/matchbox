use crate::ast::{
    Argument, Attribute,
    ClassMember, Expression, ExpressionKind, FunctionBody,
    FunctionModifiers as AstFunctionModifiers, Literal, Statement, StatementKind, StringPart,
};
use crate::parser;
use anyhow::{Context, Result, bail};
use matchbox_vm::Chunk;
use matchbox_vm::types::class_metadata::{AnnotationValue, Annotations};
use matchbox_vm::types::{
    BxClass, BxCompiledFunction, BxInterface, ClassModifiers as VmClassModifiers, Constant,
    FunctionKind, FunctionModifiers as VmFunctionModifiers, Shared, box_string::BoxString,
};
use matchbox_vm::vm::opcode::op;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

mod class_metadata;

#[derive(Debug, Clone)]
struct Local {
    name: String,
    depth: i32,
}

thread_local! {
    /// ASTs of the class and interface files loaded while compiling (`new`, `import`, `extends`).
    /// Tree-shaking needs them: a prelude function used only inside such a file must be kept.
    static LOADED_SOURCES: std::cell::RefCell<Vec<Vec<Statement>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A class or interface file compiled once in this compile, and what loading it adds to the caller.
#[derive(Clone)]
struct CachedFile {
    constant: Constant,
    /// parents in other files that the caller defines before the class (`pending_parent_defs`)
    parent_defs: Vec<(String, Constant)>,
    /// the file's imports after compiling it (its `js:` bindings are emitted in the caller)
    imports: HashMap<String, String>,
    /// the late classes its code reads, its own loads included
    late: Vec<LateClass>,
}

/// A class that was still being compiled where it is used, as when two classes create each other. The code reads
/// it from a global at run time, and whoever puts the finished classes in use defines that global first.
#[derive(Clone, PartialEq)]
struct LateClass {
    /// the class file, canonical
    file: PathBuf,
    /// the global the compiled code reads
    global: String,
}

/// A class file that is being compiled.
struct LoadingFile {
    /// the class file, canonical
    path: PathBuf,
    /// the late classes met so far
    late: Vec<LateClass>,
}

#[derive(Default)]
struct FileCache {
    files: HashMap<String, CachedFile>,
    /// the finished class files by canonical path, for late classes
    finished: HashMap<PathBuf, CachedFile>,
    /// the class files being compiled right now, outermost first
    loading: Vec<LoadingFile>,
}

impl FileCache {
    /// Adds late classes to the innermost class file being compiled, if there is one.
    fn note_late(&mut self, late: &[LateClass]) {
        if let Some(current) = self.loading.last_mut() {
            for class in late {
                if !current.late.contains(class) {
                    current.late.push(class.clone());
                }
            }
        }
    }
}

/// A class named in code: compiled already, or late (see [`LateClass`]) and read from this global.
enum UsedClass {
    Loaded(Constant),
    Late(String),
}

/// The class a run time construction starts from.
enum RuntimeClass<'a> {
    /// An expression that gives the class name.
    Named(&'a Expression),
    /// The global that holds a late class.
    Global(&'a str),
}

thread_local! {
    /// Each class and interface file is compiled once per compile (see [`CacheScope`]); every `new`,
    /// `extends` and `implements` of it shares that one compiled value, so bytecode holds it once.
    static FILE_CACHE: std::cell::RefCell<Option<FileCache>> = const { std::cell::RefCell::new(None) };
    static CACHE_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Keeps compiled class files for as long as it lives. [`Compiler::compile`] opens one, so a compile
/// never sees files compiled by an earlier one (an edited file is read again); a caller that compiles
/// the same program twice (tree-shaking) opens one around both to compile each file once.
pub struct CacheScope(());

impl CacheScope {
    /// Opens a cache scope, creating the file cache for the outermost scope.
    ///
    /// # Arguments
    /// None.
    ///
    /// # Returns
    /// A scope that clears the cache when the outermost scope of the thread ends.
    pub fn open() -> Self {
        CACHE_DEPTH.with(|d| {
            if d.get() == 0 {
                FILE_CACHE.with(|c| *c.borrow_mut() = Some(FileCache::default()));
            }
            d.set(d.get() + 1);
        });
        CacheScope(())
    }
}

impl Drop for CacheScope {
    /// Closes this scope and discards the file cache when the outermost scope ends.
    ///
    /// # Arguments
    /// * `self` - The scope being closed.
    ///
    /// # Returns
    /// Nothing; dropping the outermost scope clears the thread's file cache.
    fn drop(&mut self) {
        CACHE_DEPTH.with(|d| {
            d.set(d.get() - 1);
            if d.get() == 0 {
                FILE_CACHE.with(|c| *c.borrow_mut() = None);
            }
        });
    }
}

/// Identity of a loaded file in the cache: its kind, canonical path and importing imports.
///
/// # Arguments
/// * `kind` - `"class"` or `"interface"`, the kind of loaded file.
/// * `file` - The source file path, canonicalized for the key.
/// * `imports` - Import bindings of the importing file; they affect the compiled result.
///
/// # Returns
/// A string key that is equal for the same file compiled with the same imports.
fn cache_key(kind: &str, file: &Path, imports: &HashMap<String, String>) -> String {
    // the importing file's imports reach the loaded file's compile, so they are part of the key
    let mut pairs: Vec<_> = imports.iter().collect();
    pairs.sort();
    let canonical = fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf());
    format!("{kind}|{}|{:?}", canonical.display(), pairs)
}

/// Whether a class file (canonical path) is being compiled right now.
fn is_loading(file: &Path) -> bool {
    FILE_CACHE.with(|cache| cache.borrow().as_ref().is_some_and(|cache| cache.loading.iter().any(|loading| loading.path == file)))
}

/// Whether `class` is what the class file `file` (canonical path) compiled to, and not a class of the same name that
/// the program declares itself.
fn is_finished_file(file: &Path, class: &Shared<BxClass>) -> bool {
    FILE_CACHE.with(|cache| {
        let cache = cache.borrow();
        let finished = cache.as_ref().and_then(|cache| cache.finished.get(file));
        matches!(finished, Some(CachedFile { constant: Constant::Class(compiled), .. }) if Shared::ptr_eq(compiled, class))
    })
}

/// Tells the class file being compiled, if any, that its code reads these late classes.
fn note_late(late: &[LateClass]) {
    FILE_CACHE.with(|cache| {
        if let Some(cache) = cache.borrow_mut().as_mut() {
            cache.note_late(late);
        }
    });
}

/// The globals to define so that code reading these late classes finds them: each class with its parents and the
/// late classes it reads itself. A class that is still being compiled is left to the code that puts it in use.
fn late_definitions(mut late: Vec<LateClass>) -> Vec<(String, Constant)> {
    FILE_CACHE.with(|cache| {
        let cache = cache.borrow();
        let Some(cache) = cache.as_ref() else { return Vec::new() };
        let mut definitions = Vec::new();
        let mut next = 0;
        while let Some(class) = late.get(next).cloned() {
            next += 1;
            if cache.loading.iter().any(|loading| loading.path == class.file) {
                continue;
            }
            let Some(file) = cache.finished.get(&class.file) else { continue };
            definitions.extend(file.parent_defs.iter().cloned());
            definitions.push((class.global, file.constant.clone()));
            for other in &file.late {
                if !late.contains(other) {
                    late.push(other.clone());
                }
            }
        }
        definitions
    })
}

/// The global that holds a late class. It names the file by a digest, so no path of the build ends up in the
/// compiled program.
fn late_global(file: &Path) -> String {
    let mut digest = std::collections::hash_map::DefaultHasher::new();
    file.hash(&mut digest);
    let name = file.file_stem().unwrap_or_default().to_string_lossy().to_lowercase();
    format!("<class {name} {:016x}>", digest.finish())
}

/// Returns a previously compiled class or interface file, if it is cached.
///
/// # Arguments
/// * `key` - The key from [`cache_key`].
///
/// # Returns
/// A clone of the cached class constant, its parent definitions and imports, or `None` when this
/// compile has not loaded that file yet.
fn cached_file(key: &str) -> Option<CachedFile> {
    FILE_CACHE.with(|c| c.borrow().as_ref().and_then(|c| c.files.get(key).cloned()))
}

/// Keeps a compiled class or interface file for the rest of the current cache scope.
///
/// # Arguments
/// * `key` - The key from [`cache_key`].
/// * `file` - The compiled constant, parent definitions and imports to store.
///
/// # Returns
/// Nothing; later loads with the same key reuse `file`.
fn remember_file(key: String, file: CachedFile) {
    FILE_CACHE.with(|c| {
        if let Some(c) = c.borrow_mut().as_mut() {
            c.files.insert(key, file);
        }
    });
}

/// The annotations on a class line as metadata: the ones the parser took out (`extends`, `implements`) first.
fn class_annotations(attributes: &[Attribute], extends: Option<&str>, implements: &[String]) -> Annotations {
    let text = |text: &str| AnnotationValue::Text(text.to_string());
    let mut annotations = Annotations::new();
    if let Some(parent) = extends {
        annotations.push(("extends".to_string(), text(parent)));
    }
    if !implements.is_empty() {
        annotations.push(("implements".to_string(), text(&implements.join(","))));
    }
    annotations.extend(class_metadata::declared_annotations(attributes));
    annotations
}

/// Forgets the files recorded so far on this thread.
pub fn clear_loaded_sources() {
    LOADED_SOURCES.with(|l| l.borrow_mut().clear());
}

/// The ASTs of the class and interface files loaded since [`clear_loaded_sources`].
pub fn take_loaded_sources() -> Vec<Vec<Statement>> {
    LOADED_SOURCES.with(|l| std::mem::take(&mut *l.borrow_mut()))
}

/// Remembers the AST of a class or interface file the compiler just loaded (see [`take_loaded_sources`]).
fn record_loaded_source(ast: &[Statement]) {
    LOADED_SOURCES.with(|l| l.borrow_mut().push(ast.to_vec()));
}

/// The attribute that tells the compiler which file an inlined class was read from (see the `ClassDecl` arm).
pub const SOURCE_FILE_ATTRIBUTE: &str = "__bxsourcefile";

pub struct Compiler {
    pub chunk: Chunk,
    source_dependencies: Arc<AtomicBool>,
    locals: Vec<Local>,
    scope_depth: i32,
    is_class: bool,
    /// Name of the class whose method is being compiled, for `super.method()`.
    class_name: Option<String>,
    imports: HashMap<String, String>, // Alias -> Full dotted path
    /// Module namespaces are resolved by the application VM, not by running descriptors here.
    pub runtime_module_classes: bool,
    current_line: u32,
    pub is_repl: bool,
    /// Set while the `new` expression being compiled is the argument of its own `__bxClassEvents` wrapper.
    class_events_wrapped: bool,
    continue_patches: Vec<Vec<usize>>,
    break_patches: Vec<Vec<usize>>,
    /// Address of the argument being compiled that must read a query column as an array (the first
    /// argument of `arrayLen( q["col"] )`), so `INDEX_COLUMN` is emitted for it.
    column_array_arg: Option<usize>,
    loop_locals: Vec<usize>,
    // Parallel to break_patches: the label of each loop or switch, and whether it is a loop.
    jump_targets: Vec<(Option<String>, bool)>,
    pending_label: Option<String>,
    catch_exception_slots: Vec<usize>,
    /// The `try` statements being compiled whose handler is active: how many jump targets were open when each
    /// started, and its `finally` statements. A `break` or `continue` that leaves one pops its handler and runs them.
    active_tries: Vec<(usize, Option<Vec<Statement>>)>,
    class_methods: HashSet<String>, // Method names of the current class being compiled
    /// Directory to resolve unqualified source paths against (e.g. sibling interfaces).
    pub source_dir: Option<PathBuf>,
    /// Directory of the entry script. Dotted class paths (`models.Dog`) that are not found
    /// relative to the working directory are resolved against it, so a project builds the same
    /// from any directory.
    pub root_dir: Option<PathBuf>,
    interface_stack: Vec<PathBuf>,
    /// Mappings (`/models` -> directory) from boxlang.json and Application.bx, set per thread by
    /// the front end. Searched after the working directory and sibling lookups.
    mappings: Vec<crate::mappings::Mapping>,
    /// Class paths (directories) from the `Application.bx`, searched after the mappings.
    class_paths: Vec<PathBuf>,
    /// Parent classes of classes loaded from other files, to be defined as globals before the
    /// child class is used (the VM resolves `extends` by global name).
    pending_parent_defs: Vec<(String, Constant)>,
    /// Late classes of the classes loaded since the last one was emitted (see [`LateClass`]).
    pending_late: Vec<LateClass>,
    /// Tracks which class names (lowercased) are known to define an init() method.
    /// Propagated to sub-compilers so that `new` expressions in functions/methods
    /// can still determine whether to emit an `init` invocation.
    class_has_init_map: HashMap<String, bool>,
    /// Distinguishes static methods and static initializer bodies from instance code.
    static_function_kind: Option<FunctionKind>,
    is_function: bool,
    /// True while the root name of a safe chain (`?:`, `isNull()`, `?.`) is compiled: an undefined variable
    /// reads as null there instead of raising an error.
    safe_read: bool,
    /// Set once the function declarations of the body being compiled were compiled up front, so the
    /// statement that declares one compiles to nothing where it stands.
    hoisted_scope: bool,
    is_component_body: bool,
}

impl Compiler {
    pub fn new(filename: &str) -> Self {
        Self::with_chunk(Chunk::new(filename))
    }

    pub fn with_chunk(chunk: Chunk) -> Self {
        let source_dir = Path::new(&chunk.filename).parent().map(|p| p.to_path_buf());
        Compiler {
            source_dependencies: Arc::new(AtomicBool::new(false)),
            chunk,
            locals: Vec::new(),
            scope_depth: 0,
            is_class: false,
            class_name: None,
            imports: HashMap::new(),
            runtime_module_classes: false,
            current_line: 0,
            is_repl: false,
            class_events_wrapped: false,
            continue_patches: Vec::new(),
            break_patches: Vec::new(),
            column_array_arg: None,
            loop_locals: Vec::new(),
            jump_targets: Vec::new(),
            pending_label: None,
            catch_exception_slots: Vec::new(),
            active_tries: Vec::new(),
            class_methods: HashSet::new(),
            root_dir: source_dir.clone(),
            interface_stack: Vec::new(),
            mappings: crate::mappings::current_mappings(),
            class_paths: crate::mappings::current_class_paths(),
            pending_parent_defs: Vec::new(),
            pending_late: Vec::new(),
            source_dir,
            class_has_init_map: HashMap::new(),
            static_function_kind: None,
            is_function: false,
            safe_read: false,
            hoisted_scope: false,
            is_component_body: false,
        }
    }

    /// Whether compilation consulted other source files, including unresolved lookups.
    pub fn has_source_dependencies(&self) -> bool {
        self.source_dependencies.load(Ordering::Relaxed)
    }

    fn child_compiler(&self, chunk: Chunk) -> Self {
        let mut compiler = Self::with_chunk(chunk);
        compiler.source_dependencies = Arc::clone(&self.source_dependencies);
        compiler.class_name = self.class_name.clone();
        compiler.root_dir = self.root_dir.clone();
        compiler
    }

    /// Compile a web template included in an Application class's variables context.
    pub fn compile_class_template(&mut self, ast: &[Statement], source: &str) -> Result<Chunk> {
        self.is_class = true;
        self.compile(ast, source)
    }

    /// Compiles a template that `include` runs at run time (a `.bxm`, or a `.bxs` with no class).
    ///
    /// BoxLang runs an included template in the scopes of the code that includes it: inside a function it reads
    /// and writes that function's `local` and `arguments` and its class's `variables`. The template is compiled
    /// as the body of a function that borrows those scopes ([`FunctionKind::ComponentBody`], as a tag body is),
    /// so unscoped names are looked up at run time. `VM::run_template` runs the chunk with the scopes of the
    /// calling frame; at the top of a script there are none, and the template reads and writes the script's
    /// variables.
    ///
    /// # Errors
    /// Fails when a statement does not compile.
    pub fn compile_template(&mut self, ast: &[Statement], source: &str) -> Result<Chunk> {
        let _cache = CacheScope::open();
        self.chunk.source = source.to_string();
        self.predeclare_class_inits(ast);
        let name = self.chunk.filename.clone();
        let body = FunctionBody::Block(ast.to_vec());
        let mut chunk = self.compile_function(&name, &[], &body, AstFunctionModifiers::default(), FunctionKind::ComponentBody)?.chunk;
        chunk.source = source.to_string();
        Ok(chunk)
    }

    pub fn compile(&mut self, ast: &[Statement], source: &str) -> Result<Chunk> {
        let _cache = CacheScope::open();
        self.chunk.source = source.to_string();
        // BoxLang declares the functions of a script before it runs, so a call can come before the
        // declaration. Imports go first because the function bodies resolve names through them.
        let len = ast.len();
        // Hoisted functions compile before the script's classes, so record now which classes
        // have a constructor: `new Name()` in a hoisted function must still call `init`.
        self.predeclare_class_inits(ast);
        for stmt in ast {
            if matches!(stmt.kind, StatementKind::Import { .. }) {
                self.compile_statement(stmt, false)?;
            }
        }
        self.hoist_function_declarations(ast)?;
        for (i, stmt) in ast.iter().enumerate() {
            if matches!(stmt.kind, StatementKind::Import { .. } | StatementKind::FunctionDecl { .. }) {
                continue;
            }
            let is_last = i == len - 1;
            self.compile_statement(stmt, is_last)?;
        }
        self.chunk.emit0(op::RETURN, self.current_line as u32);
        Ok(self.chunk.clone())
    }

    /// Compiles one function declaration and defines it in the `variables` scope.
    ///
    /// A function declared inside another function is a [`FunctionKind::Nested`]: it keeps the
    /// scopes of the function around it, so it reads and writes that function's locals.
    ///
    /// # Errors
    /// Fails when the function body does not compile.
    fn compile_function_decl(&mut self, stmt: &Statement, is_last: bool) -> Result<()> {
        let StatementKind::FunctionDecl { name, modifiers, params, body, .. } = &stmt.kind else {
            return Ok(());
        };
        if let FunctionBody::Abstract = body {
            // Abstract function: no body to emit.
            return Ok(());
        }
        let kind = if self.is_function { FunctionKind::Nested } else { FunctionKind::Udf };
        let mut func = self.compile_function(name, params, body, modifiers.clone(), kind)?;
        // The library tags its own functions (see `matchbox_compiler::BUILTIN_ATTRIBUTE`).
        func.builtin = !self.is_function && modifiers.annotations.iter().any(|attribute| attribute.name == crate::BUILTIN_ATTRIBUTE);
        let func_idx = self.chunk.add_constant(Constant::CompiledFunction(func));
        if self.is_repl && is_last {
            self.chunk.emit1(op::CONSTANT, func_idx, stmt.line as u32);
        }
        self.chunk.emit1(op::CONSTANT, func_idx, stmt.line as u32);
        let name_idx = self.chunk.add_constant(Constant::String(BoxString::new(name.as_str())));
        self.chunk.emit1(op::DEFINE_GLOBAL, name_idx as u32, stmt.line as u32);
        Ok(())
    }

    /// Compiles every function declared in `stmts`, wherever it stands in the body, before the
    /// body's other statements, as BoxLang declares them when the body starts: a call can come
    /// before the declaration, also when the declaration is inside an `if` or a loop. Functions
    /// declared inside another function's body belong to that function and are not looked at here.
    ///
    /// # Errors
    /// Fails when two declarations share a name (BoxLang: "Cannot define multiple functions with
    /// the same name"), or when a function does not compile.
    fn hoist_function_declarations(&mut self, stmts: &[Statement]) -> Result<()> {
        let mut found: Vec<&Statement> = Vec::new();
        collect_function_declarations(stmts, &mut found);
        let mut seen = std::collections::HashSet::new();
        for stmt in found {
            if let StatementKind::FunctionDecl { name, body, .. } = &stmt.kind {
                if !matches!(body, FunctionBody::Abstract) && !seen.insert(name.to_lowercase()) {
                    bail!("Cannot define multiple functions with the same name: {name}");
                }
            }
            self.compile_function_decl(stmt, false)?;
        }
        self.hoisted_scope = true;
        Ok(())
    }

    /// Index into `jump_targets` of the loop (or switch, for `break`) a jump leaves.
    fn jump_target_index(&self, label: Option<&str>, loops_only: bool) -> Result<usize> {
        let found = match label {
            Some(name) => self
                .jump_targets
                .iter()
                .rposition(|(l, is_loop)| l.as_deref().is_some_and(|l| l.eq_ignore_ascii_case(name)) && *is_loop),
            None => self.jump_targets.iter().rposition(|(_, is_loop)| *is_loop || !loops_only),
        };
        found.ok_or_else(|| match (label, loops_only) {
            (Some(name), _) => anyhow::anyhow!("label '{name}' not found for enclosing loop"),
            (None, true) => anyhow::anyhow!("'continue' used outside of a loop"),
            (None, false) => anyhow::anyhow!("'break' used outside of a loop or switch"),
        })
    }

    /// Compiles the statements of one `case` (or the `default`) of a `switch`.
    ///
    /// Control enters the switch at the matching case, so the `var` slots declared by the bodies of the cases
    /// before it do not exist at run time. Each body therefore owns its locals: they are popped at its end
    /// (a fall-through into the next case sees a balanced stack) and removed from the compile-time list, so
    /// the slot numbers of the next body match what is on the stack.
    fn compile_switch_body(&mut self, body: &[Statement], line: u32) -> Result<()> {
        let base = self.locals.len();
        for body_stmt in body {
            self.compile_statement(body_stmt, false)?;
        }
        while self.locals.len() > base {
            self.chunk.emit0(op::POP, line);
            self.locals.pop();
        }
        Ok(())
    }

    /// Pops the locals declared since the target loop or switch began.
    /// Leaves the `try` statements a `break` or `continue` to `target` jumps out of: for each, innermost first,
    /// pops its handler and runs its `finally` statements in place.
    ///
    /// # Errors
    ///
    /// Fails when a `finally` statement fails to compile.
    fn emit_leave_tries(&mut self, target: usize, line: u32) -> Result<()> {
        let saved = self.active_tries.clone();
        for index in (0..saved.len()).rev() {
            let (opened, finally) = &saved[index];
            if *opened <= target {
                continue;
            }
            self.chunk.emit0(op::POP_HANDLER, line);
            if let Some(statements) = finally {
                // a jump inside these `finally` statements leaves only the tries around this one
                self.active_tries.truncate(index);
                self.begin_scope();
                for statement in statements {
                    self.compile_statement(statement, false)?;
                }
                self.end_scope();
            }
        }
        self.active_tries = saved;
        Ok(())
    }

    fn emit_jump_out(&mut self, target: usize, line: u32) {
        let target_local_count = self.loop_locals[target];
        for _ in target_local_count..self.locals.len() {
            self.chunk.emit0(op::POP, line);
        }
    }

    fn compile_statement(&mut self, stmt: &Statement, is_last: bool) -> Result<()> {
        self.current_line = stmt.line as u32;
        match &stmt.kind {
            StatementKind::Import { path, alias } => {
                if let Some(package) = path.strip_suffix(".*") {
                    return self.import_box_package(package);
                }
                let dotted_path = if let Some(pos) = path.find(':') {
                    &path[pos + 1..]
                } else {
                    path.as_str()
                };
                let original_alias = if let Some(a) = alias {
                    a.clone()
                } else {
                    // `models.Counter@module` is used as `Counter`
                    let last = dotted_path.split('.').last().unwrap();
                    last.split('@').next().unwrap_or(last).to_string()
                };
                let resolved_alias = original_alias.to_lowercase();

                if path.to_lowercase().starts_with("js:") {
                    let js_path = &path[3..];
                    let segments: Vec<&str> = js_path.split('.').collect();

                    let js_global = self
                        .chunk
                        .add_constant(Constant::String(BoxString::new("js")));
                    self.chunk
                        .emit1(op::GET_GLOBAL, js_global, self.current_line);

                    for segment in segments {
                        let idx = self
                            .chunk
                            .add_constant(Constant::String(BoxString::new(segment)));
                        self.chunk.emit1(op::MEMBER, idx, self.current_line);
                    }

                    let alias_idx = self
                        .chunk
                        .add_constant(Constant::String(BoxString::new(&original_alias)));
                    self.chunk
                        .emit1(op::SET_GLOBAL_POP, alias_idx, self.current_line);
                }

                self.imports.insert(resolved_alias, path.clone());
                Ok(())
            }
            StatementKind::ClassDecl {
                name,
                attributes,
                modifiers: class_modifiers,
                extends,
                accessors,
                implements,
                members,
            } => {
                let mut constructor_compiler = self.child_compiler(self.chunk.new_sub_chunk());
                // A class inlined from another file (the `Application.bx` of a program) says where it came from, so
                // `getCurrentTemplatePath()` in its code names that file.
                let class_file = attributes
                    .iter()
                    .find(|attribute| attribute.name == SOURCE_FILE_ATTRIBUTE)
                    .and_then(|attribute| attribute.args.first())
                    .and_then(|source| match &source.value.kind {
                        ExpressionKind::Literal(Literal::String(parts)) => match parts.as_slice() {
                            [StringPart::Text(path)] => Some(path.clone()),
                            _ => None,
                        },
                        _ => None,
                    });
                if let Some(path) = &class_file {
                    constructor_compiler.chunk.filename = path.clone();
                }
                constructor_compiler.is_class = true;
                constructor_compiler.class_name = Some(name.clone());
                constructor_compiler.scope_depth = 1;
                constructor_compiler.imports = self.imports.clone();
                constructor_compiler.runtime_module_classes = self.runtime_module_classes;
                constructor_compiler.source_dir = self.source_dir.clone();
                constructor_compiler.current_line = stmt.line as u32;
                constructor_compiler.class_has_init_map = self.class_has_init_map.clone();

                let mut methods = HashMap::new();
                let mut properties = Vec::new();
                let mut static_body = Vec::new();

                if class_modifiers.is_final && extends.is_some() {
                    bail!("Class {} is final and cannot extend another class", name);
                }
                if let Some(parent_name) = extends.as_ref() {
                    if let Some(parent_class) = self.find_class_constant(parent_name)? {
                        if parent_class.modifiers.is_final {
                            bail!(
                                "Class {} cannot extend final class {}",
                                name,
                                parent_class.name
                            );
                        }
                    }
                }

                // Collect method names so unqualified calls inside methods resolve correctly.
                let mut signatures = Vec::new();
                let mut class_method_names = HashSet::new();
                for member in members.iter() {
                    if let ClassMember::Statement(inner_stmt) = member {
                        if let StatementKind::FunctionDecl {
                            name: func_name, ..
                        } = &inner_stmt.kind
                        {
                            class_method_names.insert(func_name.to_lowercase());
                        }
                    }
                }
                for member in members {
                    match member {
                        ClassMember::Property(property) => {
                            properties.push(property.name.clone());
                            if let Some(value) = property.annotations.iter().find(|annotation| annotation.key.eq_ignore_ascii_case("default")).and_then(|annotation| annotation.value.as_ref()) {
                                constructor_compiler.compile_expression(value)?;
                            } else {
                                let null_idx = constructor_compiler.chunk.add_constant(Constant::Null);
                                constructor_compiler.chunk.emit1(op::CONSTANT, null_idx, property.span.line);
                            }
                            let name_idx = constructor_compiler
                                .chunk
                                .add_constant(Constant::String(BoxString::new(property.name.as_str())));
                            constructor_compiler.chunk.emit1(
                                op::SET_PRIVATE,
                                name_idx as u32,
                                stmt.line as u32,
                            );
                            constructor_compiler.chunk.emit0(op::POP, stmt.line as u32);
                        }
                        ClassMember::Statement(inner_stmt) => match &inner_stmt.kind {
                            StatementKind::StaticInitializer(body) => static_body.extend_from_slice(body),
                            StatementKind::FunctionDecl {
                                name: func_name,
                                modifiers,
                                return_type,
                                params,
                                body,
                            } => {
                                let bodyless = matches!(body, FunctionBody::Abstract);
                                if bodyless != modifiers.is_abstract || (bodyless && !class_modifiers.is_abstract) {
                                    bail!("Abstract method {func_name} must have no body and be declared abstract on an abstract class");
                                }
                                signatures.push(Self::method_signature(func_name, return_type.as_deref(), params, modifiers, bodyless, FunctionKind::Udf));
                                if bodyless { continue; } // A contract is not a callable method.

                                if let Some(parent_name) = extends.as_ref() {
                                    if let Some(parent_class) =
                                        self.find_class_constant(parent_name)?
                                    {
                                        if let Some((_, final_method)) =
                                            parent_class.methods.iter().find(|(method_name, _)| {
                                                method_name.eq_ignore_ascii_case(func_name)
                                            })
                                        {
                                            if final_method.modifiers.is_final {
                                                bail!(
                                                    "Method {} on class {} overrides final method from {}",
                                                    func_name,
                                                    name,
                                                    parent_class.name
                                                );
                                            }
                                        }
                                    }
                                }
                                let mut method_compiler =
                                    self.child_compiler(self.chunk.new_sub_chunk());
                                if let Some(path) = &class_file {
                                    method_compiler.chunk.filename = path.clone();
                                }
                                method_compiler.is_class = true;
                                method_compiler.class_name = Some(name.clone());
                                method_compiler.imports = self.imports.clone();
                                method_compiler.runtime_module_classes = self.runtime_module_classes;
                                method_compiler.source_dir = self.source_dir.clone();
                                method_compiler.current_line = inner_stmt.line as u32;
                                method_compiler.class_methods = class_method_names.clone();
                                method_compiler.class_has_init_map =
                                    self.class_has_init_map.clone();
                                let mut func = method_compiler.compile_function(
                                    &func_name,
                                    &params,
                                    &body,
                                    modifiers.clone(),
                                    FunctionKind::Udf,
                                )?;
                                func.modifiers.interception_point = modifiers.annotations.iter().any(|attribute| attribute.name.eq_ignore_ascii_case("interceptionPoint"));
                                methods.insert(func_name.to_lowercase(), func);
                            }
                            _ => {
                                constructor_compiler.compile_statement(inner_stmt, false)?;
                            }
                        },
                    }
                }

                if *accessors {
                    for prop in &properties {
                        if prop.is_empty() {
                            continue;
                        }
                        let capitalized = format!("{}{}", &prop[..1].to_uppercase(), &prop[1..]);

                        // Getter: getProp()
                        let getter_name = format!("get{}", capitalized);
                        if !methods.contains_key(&getter_name.to_lowercase()) {
                            let mut getter_chunk = Chunk::default();
                            getter_chunk.filename = self.chunk.filename.clone();
                            let name_idx = getter_chunk
                                .add_constant(Constant::String(BoxString::new(prop.as_str())));
                            getter_chunk.emit1(op::GET_PRIVATE, name_idx as u32, stmt.line as u32);
                            getter_chunk.emit0(op::RETURN, stmt.line as u32);

                            let func = BxCompiledFunction {
                                name: format!("{}.{}", name, getter_name),
                                bif: None,
                                builtin: false,
                                kind: FunctionKind::Udf,
                                arity: 0,
                                min_arity: 0,
                                params: Vec::new(),
                                modifiers: VmFunctionModifiers::default(),
                                captured_receiver: None,
                                captured_scopes: Vec::new(),
                                chunk: getter_chunk,
                            };
                            signatures.push(Self::method_signature(&getter_name, None, &[], &Default::default(), false, FunctionKind::Udf));
                            methods.insert(getter_name.to_lowercase(), func);
                        }

                        // Setter: setProp(val)
                        let setter_name = format!("set{}", capitalized);
                        if !methods.contains_key(&setter_name.to_lowercase()) {
                            let mut setter_chunk = Chunk::default();
                            setter_chunk.filename = self.chunk.filename.clone();
                            setter_chunk.emit1(op::GET_LOCAL, 0, stmt.line as u32);
                            let name_idx = setter_chunk
                                .add_constant(Constant::String(BoxString::new(prop.as_str())));
                            setter_chunk.emit1(op::SET_PRIVATE, name_idx as u32, stmt.line as u32);
                            setter_chunk.emit0(op::POP, stmt.line as u32);
                            // BoxLang's generated setter returns the instance so calls can chain.
                            let this_idx = setter_chunk
                                .add_constant(Constant::String(BoxString::new("this")));
                            setter_chunk.emit1(op::GET_PRIVATE, this_idx as u32, stmt.line as u32);
                            setter_chunk.emit0(op::RETURN, stmt.line as u32);

                            let func = BxCompiledFunction {
                                name: format!("{}.{}", name, setter_name),
                                bif: None,
                                builtin: false,
                                kind: FunctionKind::Udf,
                                arity: 1,
                                min_arity: 1,
                                params: vec!["val".to_string()],
                                modifiers: VmFunctionModifiers::default(),
                                captured_receiver: None,
                                captured_scopes: Vec::new(),
                                chunk: setter_chunk,
                            };
                            methods.insert(setter_name.to_lowercase(), func);
                        }
                    }
                }

                // Handle Interfaces (Traits and Contracts)
                let mut inherited_contracts = Vec::new();
                let mut implemented_interfaces = Vec::new();
                for iface_name in implements {
                    let iface = self.resolve_interface(iface_name)?;
                    implemented_interfaces.push(iface_name.to_lowercase());
                    implemented_interfaces.extend(iface.ancestors.iter().cloned());
                    {
                        for (method_name, method_opt) in &iface.methods {
                            if !methods.contains_key(method_name) {
                                if let Some(implementation) = method_opt.as_ref().filter(|m| !m.modifiers.is_abstract) {
                                    methods.insert(method_name.clone(), implementation.clone());
                                } else if extends.is_some() && !signatures.iter().any(|s| s.name.eq_ignore_ascii_case(method_name)) {
                                    if let Some(Constant::MethodSignatures(contract)) = method_opt.as_ref().and_then(|m| m.chunk.constants().last()) {
                                        inherited_contracts.extend_from_slice(contract);
                                    } else { bail!("Missing interface signature for {method_name}"); }
                                } else if class_modifiers.is_abstract && !signatures.iter().any(|s| s.name.eq_ignore_ascii_case(method_name)) {
                                    if let Some(Constant::MethodSignatures(contract)) = method_opt.as_ref().and_then(|m| m.chunk.constants().last()) {
                                        signatures.extend_from_slice(contract);
                                    } else { bail!("Missing interface signature for {method_name}"); }
                                } else if !signatures.iter().any(|s| s.is_abstract && s.name.eq_ignore_ascii_case(method_name)) {
                                    bail!(
                                        "Class {} must implement abstract method {} from interface {}",
                                        name,
                                        method_name,
                                        iface.name
                                    );
                                }
                            }
                        }
                    }
                }

                constructor_compiler
                    .chunk
                    .emit0(op::RETURN, stmt.line as u32);

                if !signatures.is_empty() {
                    constructor_compiler.chunk.add_constant(Constant::MethodSignatures(signatures));
                }
                // The spans of a class inlined from another file do not point into this source.
                let source = if class_file.is_some() { "" } else { self.chunk.source.as_str() };
                let annotations = class_annotations(attributes, extends.as_deref(), implements);
                let start = stmt.span.map_or(0, |span| span.start);
                let metadata = class_metadata::collect(source, start, annotations, members);
                constructor_compiler.chunk.add_constant(Constant::ClassMetadata(Box::new(metadata)));
                if !static_body.is_empty() {
                    constructor_compiler.class_methods = class_method_names;
                    let initializer = constructor_compiler.compile_function(
                        "<static>", &[], &FunctionBody::Block(static_body),
                        AstFunctionModifiers { is_static: true, ..Default::default() }, FunctionKind::StaticInitializer,
                    )?;
                    constructor_compiler.chunk.add_constant(Constant::CompiledFunction(initializer));
                }
                let constructor = BxCompiledFunction {
                    name: BxClass::constructor_name(name),
                    bif: None,
                    builtin: false,
                    kind: FunctionKind::Udf,
                    arity: 0,
                    min_arity: 0,
                    params: Vec::new(),
                    modifiers: VmFunctionModifiers::default(),
                    captured_receiver: None,
                    captured_scopes: Vec::new(),
                    chunk: constructor_compiler.chunk,
                };

                let has_init = methods.keys().any(|n| n.eq_ignore_ascii_case("init"))
                    || extends
                        .as_deref()
                        .is_some_and(|parent| self.class_chain_has_init(parent, 0));
                self.class_has_init_map
                    .insert(name.to_lowercase(), has_init);

                let class = BxClass {
                    name: name.clone(),
                    modifiers: VmClassModifiers {
                        is_abstract: class_modifiers.is_abstract,
                        is_final: class_modifiers.is_final,
                    },
                    extends: extends.as_ref().map(|s| self.imports.get(&s.to_lowercase())
                        .filter(|path| self.is_runtime_module_class(path)).unwrap_or(s).to_lowercase()),
                    implements: implemented_interfaces,
                    inherited_contracts,
                    constructor,
                    methods: methods.into_iter().collect(),
                };

                let class_idx = self.chunk.add_constant(Constant::Class(Shared::new(class)));
                self.chunk.emit1(op::CONSTANT, class_idx, stmt.line as u32);
                let name_idx = self
                    .chunk
                    .add_constant(Constant::String(BoxString::new(name.as_str())));
                self.chunk
                    .emit1(op::DEFINE_GLOBAL, name_idx as u32, stmt.line as u32);
                Ok(())
            }
            StatementKind::InterfaceDecl { name, extends, members, .. } => {
                let mut methods = HashMap::new();
                let mut ancestors = Vec::new();
                for parent_name in extends {
                    let parent = self.resolve_interface(parent_name)?;
                    for ancestor in std::iter::once(parent_name.to_lowercase()).chain(parent.ancestors.iter().cloned()) {
                        if !ancestors.contains(&ancestor) { ancestors.push(ancestor); }
                    }
                    methods.extend(parent.methods.iter().map(|(name, method)| (name.clone(), method.clone())));
                }
                for member in members {
                    if let StatementKind::FunctionDecl {
                        name: func_name,
                        modifiers,
                        return_type,
                        params,
                        body,
                    } = &member.kind
                    {
                        let method = {
                            let mut method_compiler =
                                self.child_compiler(self.chunk.new_sub_chunk());
                            method_compiler.is_class = true;
                            method_compiler.imports = self.imports.clone();
                            method_compiler.runtime_module_classes = self.runtime_module_classes;
                            method_compiler.source_dir = self.source_dir.clone();
                            method_compiler.current_line = member.line;
                            let mut flags = modifiers.clone();
                            flags.is_abstract = matches!(body, FunctionBody::Abstract);
                            let signature = Self::method_signature(func_name, return_type.as_deref(), params, &flags, flags.is_abstract, FunctionKind::Udf);
                            let mut func = method_compiler.compile_function(func_name, params, body, flags, FunctionKind::Udf)?;
                            func.chunk.add_constant(Constant::MethodSignatures(vec![signature]));
                            Some(func)
                        };
                        methods.insert(func_name.to_lowercase(), method);
                    } else {
                        bail!("Only function declarations allowed in interfaces");
                    }
                }

                let iface = BxInterface {
                    name: name.clone(),
                    ancestors,
                    methods: methods.into_iter().collect(),
                };

                let iface_idx = self.chunk.add_constant(Constant::Interface(Shared::new(iface)));
                self.chunk.emit1(op::CONSTANT, iface_idx, stmt.line as u32);
                let name_idx = self
                    .chunk
                    .add_constant(Constant::String(BoxString::new(name.as_str())));

                self.chunk
                    .emit1(op::DEFINE_GLOBAL, name_idx as u32, stmt.line as u32);
                Ok(())
            }
            StatementKind::Expression(expr) => {
                if self.is_repl && is_last {
                    self.compile_expression(expr)?;
                } else {
                    self.compile_expression_as_statement(expr)?;
                }
                Ok(())
            }
            StatementKind::Component { name, attributes, body } if name.eq_ignore_ascii_case("lock") => {
                // `lock name="..." | scope="..." { body }` takes the named lock, runs the body when it holds it and
                // always gives it back. A fiber that has to wait yields to the others between its tries (see
                // `bifs::lock` in the VM for the rules):
                //   var token = __bxLockBegin( attributes );
                //   while ( !__bxLockTry( token ) ) { }
                //   try { if ( __bxLockHeld( token ) ) { body } } finally { __bxLockEnd( token ); }
                let Some(body) = body else { bail!("The lock component requires a body") };
                let line = stmt.line;
                static LOCKS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
                // One variable per lock statement, so a lock inside a lock keeps its own token.
                let token = format!("__bxLockToken{}", LOCKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
                let ident = |name: &str| Expression::new(ExpressionKind::Identifier(name.into()), line);
                let call = |function: &str, arguments: Vec<Expression>| {
                    Expression::new(
                        ExpressionKind::FunctionCall {
                            base: Box::new(ident(function)),
                            args: arguments.into_iter().map(|value| crate::ast::Argument { name: None, value }).collect(),
                        },
                        line,
                    )
                };
                let statement = |kind| Statement::new(kind, line);
                let begin = statement(StatementKind::VariableDecl {
                    name: token.clone(),
                    value: call("__bxLockBegin", vec![Expression::new(ExpressionKind::Literal(Literal::Struct(attributes.to_vec())), line)]),
                });
                let wait = statement(StatementKind::WhileLoop {
                    condition: Expression::new(ExpressionKind::UnaryNot(Box::new(call("__bxLockTry", vec![ident(&token)]))), line),
                    body: Vec::new(),
                });
                let guarded = statement(StatementKind::TryCatch {
                    try_branch: vec![statement(StatementKind::If {
                        condition: call("__bxLockHeld", vec![ident(&token)]),
                        then_branch: body.clone(),
                        else_branch: None,
                    })],
                    catches: Vec::new(),
                    finally_branch: Some(vec![statement(StatementKind::Expression(call("__bxLockEnd", vec![ident(&token)])))]),
                });
                self.begin_scope();
                for part in [&begin, &wait, &guarded] {
                    self.compile_statement(part, false)?;
                }
                self.end_scope();
                Ok(())
            }
            StatementKind::Component { name, attributes, body } if name.eq_ignore_ascii_case("transaction") => {
                // `transaction attributes { body }` opens a transaction, runs the body, rolls back when it
                // throws and always closes it; `bx:transaction action="..."` with no body acts on the open one.
                let line = stmt.line;
                let call = |function: &str, attributes: Option<&[(Expression, Expression)]>| {
                    let args = attributes
                        .map(|attributes| vec![crate::ast::Argument { name: None, value: Expression::new(ExpressionKind::Literal(Literal::Struct(attributes.to_vec())), line) }])
                        .unwrap_or_default();
                    Statement::new(
                        StatementKind::Expression(Expression::new(
                            ExpressionKind::FunctionCall { base: Box::new(Expression::new(ExpressionKind::Identifier(function.into()), line)), args },
                            line,
                        )),
                        line,
                    )
                };
                let Some(body) = body else {
                    return self.compile_statement(&call("__bxTransactionAction", Some(attributes)), false);
                };
                self.compile_statement(&call("__bxTransactionBegin", Some(attributes)), false)?;
                let guarded = Statement::new(
                    StatementKind::TryCatch {
                        // BoxLang ends only the block on `break` and `continue`, so the body is a loop that runs once.
                        try_branch: vec![Statement::new(
                            StatementKind::ForLoop {
                                item: "__bxTransactionOnce".into(),
                                index: None,
                                collection: Expression::new(ExpressionKind::Literal(Literal::Array(vec![Expression::new(ExpressionKind::Literal(Literal::Number(1.0)), line)])), line),
                                body: body.clone(),
                            },
                            line,
                        )],
                        catches: vec![crate::ast::CatchBlock {
                            types: Vec::new(),
                            exception_var: "__bxTransactionError".into(),
                            body: vec![call("__bxTransactionAbort", None), Statement::new(StatementKind::Rethrow, line)],
                        }],
                        finally_branch: Some(vec![call("__bxTransactionEnd", None)]),
                    },
                    line,
                );
                self.compile_statement(&guarded, false)
            }
            StatementKind::Component { name, attributes, body } if name.eq_ignore_ascii_case("thread") => {
                // `thread name="..." action="..." { body }` is the native function `__bxThreadComponent`, called with
                // the attributes and the body as a function. The runtime gives the body its `attributes` and `thread`
                // scopes; the actions `join`, `terminate` and `sleep` have no body.
                let line = stmt.line;
                let mut args = vec![crate::ast::Argument {
                    name: None,
                    value: Expression::new(ExpressionKind::Literal(Literal::Struct(attributes.to_vec())), line),
                }];
                if let Some(body) = body {
                    args.push(crate::ast::Argument {
                        name: None,
                        value: Expression::new(
                            ExpressionKind::Literal(Literal::Function {
                                params: Vec::new(),
                                annotations: Vec::new(),
                                body: FunctionBody::Block(body.clone()),
                                is_lambda: false,
                            }),
                            line,
                        ),
                    });
                }
                let call = Expression::new(ExpressionKind::FunctionCall {
                    base: Box::new(Expression::new(ExpressionKind::Identifier("__bxThreadComponent".into()), line)),
                    args,
                }, line);
                self.compile_statement(&Statement::new(StatementKind::Expression(call), line), false)
            }
            StatementKind::Component { name, attributes, .. } if name.eq_ignore_ascii_case("schedule") => {
                // `bx:schedule` is the prelude function `__bxScheduleComponent`, called with the attributes.
                // `result="name"` receives what the action returns.
                let line = stmt.line;
                let call = Expression::new(ExpressionKind::FunctionCall {
                    base: Box::new(Expression::new(ExpressionKind::Identifier("__bxScheduleComponent".into()), line)),
                    args: vec![crate::ast::Argument { name: None, value: Expression::new(ExpressionKind::Literal(Literal::Struct(attributes.to_vec())), line) }],
                }, line);
                let literal_text = |e: &Expression| match &e.kind {
                    ExpressionKind::Literal(Literal::String(parts)) => match parts.as_slice() {
                        [StringPart::Text(text)] => Some(text.clone()),
                        _ => None,
                    },
                    ExpressionKind::Identifier(text) => Some(text.clone()),
                    _ => None,
                };
                let result = attributes.iter().find(|(k, _)| literal_text(k).is_some_and(|t| t.eq_ignore_ascii_case("result"))).and_then(|(_, v)| literal_text(v));
                let statement = match result {
                    Some(variable) => Expression::new(ExpressionKind::Assignment { target: crate::ast::AssignmentTarget::Identifier(variable), value: Box::new(call) }, line),
                    None => call,
                };
                self.compile_statement(&Statement::new(StatementKind::Expression(statement), line), false)
            }
            StatementKind::Component { name, attributes, body } => {
                self.compile_component(name, attributes, body.as_deref(), stmt.line)
            }
            StatementKind::Return(expr) => {
                if self.is_component_body {
                    self.compile_body_result(1, expr.as_ref(), stmt.line)?;
                    self.chunk.emit0(op::RETURN, stmt.line);
                    return Ok(());
                }
                if let Some(e) = expr {
                    self.compile_expression(e)?;
                } else {
                    let null_idx = self.chunk.add_constant(Constant::Null);
                    self.chunk.emit1(op::CONSTANT, null_idx, stmt.line as u32);
                }
                self.chunk.emit0(op::RETURN, stmt.line as u32);
                Ok(())
            }
            StatementKind::Throw(expr) => {
                if let Some(e) = expr {
                    self.compile_expression(e)?;
                } else {
                    let null_idx = self.chunk.add_constant(Constant::Null);
                    self.chunk.emit1(op::CONSTANT, null_idx, stmt.line as u32);
                }
                self.chunk.emit0(op::THROW, stmt.line as u32);
                Ok(())
            }
            StatementKind::Continue(label) => {
                if self.is_component_body && self.continue_patches.is_empty() {
                    self.compile_body_result(3, None, stmt.line)?;
                    self.chunk.emit0(op::RETURN, stmt.line);
                    return Ok(());
                }
                let target = self.jump_target_index(label.as_deref(), true)?;
                self.emit_leave_tries(target, stmt.line as u32)?;
                self.emit_jump_out(target, stmt.line as u32);
                let jump_idx = self.chunk.code.len();
                self.chunk.emit1(op::JUMP, 0, stmt.line as u32);
                // continue_patches only has entries for loops, so skip switch targets.
                let loop_pos = self.jump_targets[..=target].iter().filter(|(_, is_loop)| *is_loop).count() - 1;
                self.continue_patches[loop_pos].push(jump_idx);
                Ok(())
            }
            StatementKind::Break(label) => {
                if self.is_component_body && self.break_patches.is_empty() {
                    self.compile_body_result(2, None, stmt.line)?;
                    self.chunk.emit0(op::RETURN, stmt.line);
                    return Ok(());
                }
                let target = self.jump_target_index(label.as_deref(), false)?;
                self.emit_leave_tries(target, stmt.line as u32)?;
                self.emit_jump_out(target, stmt.line as u32);
                let jump_idx = self.chunk.code.len();
                self.chunk.emit1(op::JUMP, 0, stmt.line as u32);
                self.break_patches[target].push(jump_idx);
                Ok(())
            }
            StatementKind::StaticInitializer(_) => bail!("Static initializer must belong to a class"),
            StatementKind::Block(body) => {
                for inner in body {
                    self.compile_statement(inner, false)?;
                }
                Ok(())
            }
            StatementKind::Labeled { label, body } => {
                self.pending_label = Some(label.clone());
                for inner in body {
                    self.compile_statement(inner, false)?;
                }
                self.pending_label = None;
                Ok(())
            }
            StatementKind::Rethrow => {
                let slot = self.catch_exception_slots.last().copied().ok_or_else(|| {
                    anyhow::anyhow!("rethrow can only be used inside a catch block")
                })?;
                self.chunk
                    .emit1(op::GET_LOCAL, slot as u32, stmt.line as u32);
                self.chunk.emit0(op::RETHROW, stmt.line as u32);
                Ok(())
            }
            StatementKind::Assert { condition, message } => {
                // Compile: condition, JUMP_IF_FALSE to throw, POP, JUMP end, throw: POP + THROW
                self.compile_expression(condition)?;
                let jif_idx = self.chunk.code.len();
                self.chunk.emit1(op::JUMP_IF_FALSE, 0, stmt.line as u32);
                // Truthy path
                self.chunk.emit0(op::POP, stmt.line as u32);
                let jump_idx = self.chunk.code.len();
                self.chunk.emit1(op::JUMP, 0, stmt.line as u32);
                // Falsy path
                let falsy_target = self.chunk.code.len();
                self.chunk.code[jif_idx] =
                    op::JUMP_IF_FALSE as u32 | (((falsy_target - jif_idx - 1) as u32) << 8);
                self.chunk.emit0(op::POP, stmt.line as u32);
                if let Some(message) = message {
                    self.compile_expression(message)?;
                } else {
                    let msg_idx = self
                        .chunk
                        .add_constant(Constant::String(BoxString::new("Assertion failed")));
                    self.chunk.emit1(op::CONSTANT, msg_idx, stmt.line as u32);
                }
                self.chunk.emit0(op::THROW, stmt.line as u32);
                // End
                let end_target = self.chunk.code.len();
                self.chunk.code[jump_idx] =
                    op::JUMP as u32 | (((end_target - jump_idx - 1) as u32) << 8);
                Ok(())
            }
            StatementKind::Param { name, default } => {
                let line = stmt.line;
                let parts: Vec<&str> = name.split('.').collect();
                let root = Expression::new(ExpressionKind::Identifier(parts[0].to_owned()), line);
                let mut lookup = root.clone();
                for part in &parts[1..] {
                    lookup = Expression::new(ExpressionKind::SafeMemberAccess { base: Box::new(lookup), member: (*part).to_owned() }, line);
                }
                // The variable may not exist yet; that is what `param` is for.
                self.compile_safe_chain(&lookup)?;
                let jn_idx = self.chunk.code.len();
                self.chunk.emit1(op::JUMP_IF_NULL, 0, stmt.line as u32);
                // Variable exists — pop and skip to end
                self.chunk.emit0(op::POP, stmt.line as u32);
                let jump_idx = self.chunk.code.len();
                self.chunk.emit1(op::JUMP, 0, stmt.line as u32);
                // Variable is null/undefined
                let null_target = self.chunk.code.len();
                self.chunk.code[jn_idx] =
                    op::JUMP_IF_NULL as u32 | (((null_target - jn_idx - 1) as u32) << 8);
                self.chunk.emit0(op::POP, stmt.line as u32);
                if let Some(def) = default {
                    if parts.len() == 1 {
                        self.compile_expression(&Expression::new(ExpressionKind::Assignment {
                            target: crate::ast::AssignmentTarget::Identifier(parts[0].to_owned()), value: Box::new(def.clone()),
                        }, line))?;
                    } else {
                        // Evaluate the default before creating parents; a failed default must not change the path.
                        self.compile_expression(def)?;
                        self.compile_param_parent(root, &parts[..parts.len()-1], line)?;
                        self.chunk.emit0(op::SWAP, line);
                        let key = self.chunk.add_constant(Constant::String(BoxString::new(parts.last().unwrap())));
                        self.chunk.emit1(op::SET_MEMBER, key, line);
                    }
                    self.chunk.emit0(op::POP, line);
                } else {
                    // No default — throw error
                    let err_idx =
                        self.chunk
                            .add_constant(Constant::String(BoxString::new(&format!(
                                "Required param '{}' not set",
                                name
                            ))));
                    self.chunk.emit1(op::CONSTANT, err_idx, stmt.line as u32);
                    self.chunk.emit0(op::THROW, stmt.line as u32);
                }
                // End
                let end_target = self.chunk.code.len();
                self.chunk.code[jump_idx] =
                    op::JUMP as u32 | (((end_target - jump_idx - 1) as u32) << 8);
                Ok(())
            }
            StatementKind::Not(expr) => {
                self.compile_expression(expr)?;
                self.chunk.emit0(op::POP, stmt.line as u32);
                Ok(())
            }
            StatementKind::Include(expr) => {
                let inlined = match self.literal_include_path(expr) {
                    Some(include_path) => self.compile_include_file(&include_path)?,
                    None => false,
                };
                if !inlined {
                    let include_idx = self
                        .chunk
                        .add_constant(Constant::String(BoxString::new("__bxinclude")));
                    self.chunk
                        .emit1(op::GET_GLOBAL, include_idx, stmt.line as u32);
                    self.compile_expression(expr)?;
                    self.chunk.emit1(op::CALL, 1, stmt.line as u32);
                    self.chunk.emit0(op::POP, stmt.line as u32);
                }
                Ok(())
            }
            StatementKind::BufferOutput(expr) => {
                self.compile_expression(expr)?;
                self.chunk.emit0(op::BUFFER_WRITE, stmt.line as u32);
                Ok(())
            }
            StatementKind::Destructure {
                kind,
                source,
                bindings,
                rest,
            } => {
                self.compile_expression(source)?;
                // The rest helper reads the source through a hidden local that aliases the stack slot.
                if rest.is_some() {
                    self.locals.push(Local {
                        name: "$destructure".to_string(),
                        depth: self.scope_depth,
                    });
                }
                for (idx, (src_name, local_name)) in bindings.iter().enumerate() {
                    self.chunk.emit0(op::DUP, source.line);
                    match kind {
                        crate::ast::DestructureKind::Object => {
                            let name_idx = self
                                .chunk
                                .add_constant(Constant::String(BoxString::new(src_name.as_str())));
                            self.chunk.emit1(op::MEMBER, name_idx, source.line);
                        }
                        crate::ast::DestructureKind::Array => {
                            let index_idx =
                                self.chunk.add_constant(Constant::Number((idx + 1) as f64));
                            self.chunk.emit1(op::CONSTANT, index_idx, source.line);
                            self.chunk.emit0(op::INDEX, source.line);
                        }
                    }
                    let bind_name = local_name.as_ref().unwrap_or(src_name);
                    if let Some(local_idx) = self.resolve_local(bind_name) {
                        self.chunk
                            .emit1(op::SET_LOCAL_POP, local_idx as u32, source.line);
                    } else {
                        let bind_idx = self
                            .chunk
                            .add_constant(Constant::String(BoxString::new(bind_name.as_str())));
                        self.chunk.emit1(op::DEFINE_GLOBAL, bind_idx, source.line);
                    }
                }
                if let Some(rest_name) = rest {
                    let line = source.line;
                    let ident = |name: &str| Expression::new(ExpressionKind::Identifier(name.to_string()), line);
                    let argument = |value: Expression| crate::ast::Argument { name: None, value };
                    let (helper, second) = match kind {
                        crate::ast::DestructureKind::Array => (
                            "_destructureArrayRest",
                            Expression::new(
                                ExpressionKind::Literal(crate::ast::Literal::Number((bindings.len() + 1) as f64)),
                                line,
                            ),
                        ),
                        crate::ast::DestructureKind::Object => (
                            "_destructureObjectRest",
                            Expression::new(
                                ExpressionKind::Literal(crate::ast::Literal::Array(
                                    bindings
                                        .iter()
                                        .map(|(src_name, _)| {
                                            Expression::new(
                                                ExpressionKind::Literal(crate::ast::Literal::String(vec![
                                                    crate::ast::StringPart::Text(src_name.clone()),
                                                ])),
                                                line,
                                            )
                                        })
                                        .collect(),
                                )),
                                line,
                            ),
                        ),
                    };
                    let call = Expression::new(
                        ExpressionKind::FunctionCall {
                            base: Box::new(ident(helper)),
                            args: vec![argument(ident("$destructure")), argument(second)],
                        },
                        line,
                    );
                    self.compile_expression(&call)?;
                    if let Some(local_idx) = self.resolve_local(rest_name) {
                        self.chunk.emit1(op::SET_LOCAL_POP, local_idx as u32, line);
                    } else {
                        let bind_idx = self
                            .chunk
                            .add_constant(Constant::String(BoxString::new(rest_name.as_str())));
                        self.chunk.emit1(op::DEFINE_GLOBAL, bind_idx, line);
                    }
                    self.locals.pop();
                }
                self.chunk.emit0(op::POP, source.line);
                Ok(())
            }
            StatementKind::TryCatch {
                try_branch,
                catches,
                finally_branch,
            } => {
                let push_handler_idx = self.chunk.code.len();
                // The handler stores absolute catch/finally instruction pointers. A zero
                // catch target means that this is a try/finally with no catch branch.
                self.chunk.emit2(op::PUSH_HANDLER, 0, 0, stmt.line as u32);

                self.active_tries.push((self.jump_targets.len(), finally_branch.clone()));
                self.begin_scope();
                let try_result = (|| -> Result<()> {
                    for s in try_branch {
                        self.compile_statement(s, false)?;
                    }
                    Ok(())
                })();
                self.end_scope();
                if try_result.is_err() {
                    self.active_tries.pop();
                }
                try_result?;

                self.chunk.emit0(op::POP_HANDLER, stmt.line as u32);

                let jump_to_finally_idx = self.chunk.code.len();
                self.chunk.emit1(op::JUMP, 0, stmt.line as u32);

                let catch_target = if catches.is_empty() {
                    0
                } else {
                    self.chunk.code.len()
                };
                let mut completed = vec![jump_to_finally_idx];
                let mut catch_all = false;
                for catch in catches {
                    let typed = !catch.types.is_empty() && !catch.types.iter().any(|t| t.eq_ignore_ascii_case("any"));
                    let mismatch = if typed {
                        let helper = self.chunk.add_constant(Constant::String(BoxString::new("__mb_catch_matches")));
                        self.chunk.emit1(op::GET_GLOBAL, helper, stmt.line);
                        self.chunk.emit0(op::OVER, stmt.line); // keep the original exception for a later clause
                        let types = self.chunk.add_constant(Constant::StringArray(catch.types.clone()));
                        self.chunk.emit1(op::CONSTANT, types, stmt.line);
                        self.chunk.emit1(op::CALL, 2, stmt.line);
                        let branch = self.chunk.code.len();
                        self.chunk.emit1(op::JUMP_IF_FALSE, 0, stmt.line);
                        self.chunk.emit0(op::POP, stmt.line);
                        Some(branch)
                    } else { None };
                    self.begin_scope();
                    self.add_local(catch.exception_var.clone());
                    let catch_slot = self.locals.len() - 1;
                    self.catch_exception_slots.push(catch_slot);
                    let catch_result = (|| -> Result<()> {
                        for s in &catch.body {
                            self.compile_statement(s, false)?;
                        }
                        Ok(())
                    })();
                    self.catch_exception_slots.pop();
                    self.end_scope();
                    catch_result?;
                    // Keep the handler active while the catch body runs so a throw or
                    // return from catch still enters finally. Normal catch completion
                    // consumes it before falling through to the shared finalizer.
                    self.chunk.emit0(op::POP_HANDLER, stmt.line);
                    completed.push(self.chunk.code.len());
                    self.chunk.emit1(op::JUMP, 0, stmt.line);
                    if let Some(branch) = mismatch {
                        self.chunk.code[branch] |= ((self.chunk.code.len() - branch - 1) as u32) << 8;
                        self.chunk.emit0(op::POP, stmt.line);
                    } else { catch_all = true; break; }
                }
                self.active_tries.pop();
                if !catches.is_empty() && !catch_all { self.chunk.emit0(op::RETHROW, stmt.line); }
                let finally_target = self.chunk.code.len();
                for jump in completed { self.chunk.code[jump] |= ((finally_target - jump - 1) as u32) << 8; }

                self.chunk.code[push_handler_idx] =
                    op::PUSH_HANDLER as u32 | ((catch_target as u32) << 8);
                self.chunk.code[push_handler_idx + 1] = if finally_branch.is_some() {
                    finally_target as u32
                } else {
                    0
                };

                if let Some(finally_stmts) = finally_branch {
                    self.begin_scope();
                    for s in finally_stmts {
                        self.compile_statement(s, false)?;
                    }
                    self.end_scope();
                    self.chunk.emit0(op::END_FINALLY, stmt.line as u32);
                }

                Ok(())
            }
            StatementKind::FinalDecl { name, value } => {
                if self.static_function_kind != Some(FunctionKind::StaticInitializer) {
                    bail!("Final variable declarations outside static initializers are not yet supported");
                }
                self.compile_expression(value)?;
                let key = self.chunk.add_constant(Constant::String(BoxString::new(name)));
                self.chunk.emit1(op::DEFINE_FINAL_STATIC, key, stmt.line as u32);
                Ok(())
            }
            StatementKind::VariableDecl { name, value } => {
                self.compile_expression(value)?;
                if self.scope_depth > 0 {
                    self.add_local(name.clone());
                } else {
                    if self.is_repl && is_last {
                        self.chunk.emit0(op::DUP, stmt.line as u32);
                    }
                    let name_idx = self
                        .chunk
                        .add_constant(Constant::String(BoxString::new(name.as_str())));
                    self.chunk
                        .emit1(op::DEFINE_GLOBAL, name_idx as u32, stmt.line as u32);
                }
                Ok(())
            }
            StatementKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                let mut optimized = false;
                let mut jump_if_false_idx = 0;

                if let ExpressionKind::Binary {
                    left,
                    operator,
                    right,
                } = &condition.kind
                {
                    if *operator == "==" {
                        if let (ExpressionKind::Identifier(name), ExpressionKind::Literal(lit)) =
                            (&left.kind, &right.kind)
                        {
                            if let Some(slot) = self.resolve_local(name) {
                                // Only apply LOCAL_JUMP_IF_NE_CONST for value-typed constants
                                // (numbers, bools, null). Strings are heap-allocated GC objects
                                // and require content comparison — bitwise BxValue equality fails
                                // because the argument and the constant are different allocations.
                                let const_idx = match lit {
                                    Literal::Number(n) => {
                                        Some(self.chunk.add_constant(Constant::Number(*n)))
                                    }
                                    Literal::Boolean(b) => {
                                        Some(self.chunk.add_constant(Constant::Boolean(*b)))
                                    }
                                    Literal::Null => Some(self.chunk.add_constant(Constant::Null)),
                                    _ => None,
                                };

                                if let Some(c_idx) = const_idx {
                                    jump_if_false_idx = self.chunk.code.len();
                                    self.chunk.emit3(
                                        op::LOCAL_JUMP_IF_NE_CONST,
                                        slot as u32,
                                        c_idx as u32,
                                        0,
                                        condition.line as u32,
                                    );
                                    optimized = true;
                                }
                            }
                        }
                    }
                }

                if !optimized {
                    self.compile_expression(condition)?;
                    jump_if_false_idx = self.chunk.code.len();
                    self.chunk.emit1(op::JUMP_IF_FALSE, 0, stmt.line as u32);

                    // True branch: pop truthy result
                    self.chunk.emit0(op::POP, stmt.line as u32);
                }

                self.begin_scope();
                for stmt in then_branch {
                    self.compile_statement(stmt, false)?;
                }
                self.end_scope();

                let jump_idx = self.chunk.code.len();
                self.chunk.emit1(op::JUMP, 0, stmt.line as u32);

                let false_target = self.chunk.code.len();
                let offset = if optimized {
                    false_target - jump_if_false_idx - 3 // 3-word LOCAL_JUMP_IF_NE_CONST
                } else {
                    false_target - jump_if_false_idx - 1 // 1-word JUMP_IF_FALSE
                };

                if optimized {
                    self.chunk.code[jump_if_false_idx + 2] = offset as u32;
                } else {
                    self.chunk.code[jump_if_false_idx] =
                        op::JUMP_IF_FALSE as u32 | ((offset as u32) << 8);

                    // False branch: pop falsy result
                    self.chunk.emit0(op::POP, stmt.line as u32);
                }

                if let Some(else_stmts) = else_branch {
                    self.begin_scope();
                    for stmt in else_stmts {
                        self.compile_statement(stmt, false)?;
                    }
                    self.end_scope();
                }

                let end_target = self.chunk.code.len();
                let jump_offset = end_target - jump_idx - 1;
                self.chunk.code[jump_idx] = op::JUMP as u32 | ((jump_offset as u32) << 8);

                Ok(())
            }
            StatementKind::ForClassic {
                init,
                condition,
                update,
                body,
            } => {
                self.begin_scope();
                if let Some(init_stmt) = init {
                    self.compile_statement(init_stmt, false)?;
                }

                let loop_start = self.chunk.code.len();
                let mut exit_jump = None;
                let mut optimized_condition = None;

                if let Some(cond_expr) = condition {
                    // Try to optimize i < CONST
                    let mut handled = false;
                    if let ExpressionKind::Binary {
                        left,
                        operator,
                        right,
                    } = &cond_expr.kind
                    {
                        if *operator == "<" {
                            if let (
                                ExpressionKind::Identifier(name),
                                ExpressionKind::Literal(Literal::Number(limit)),
                            ) = (&left.kind, &right.kind)
                            {
                                let const_idx = self.chunk.add_constant(Constant::Number(*limit));

                                if let Some(slot) = self.resolve_local(name) {
                                    // Local optimized candidate
                                    self.compile_expression(cond_expr)?;
                                    let jump_idx = self.chunk.code.len();
                                    self.chunk
                                        .emit1(op::JUMP_IF_FALSE, 0, cond_expr.line as u32);
                                    self.chunk.emit0(op::POP, cond_expr.line as u32);
                                    exit_jump = Some(jump_idx);
                                    optimized_condition =
                                        Some((true, slot as u32, const_idx as u32)); // true = is_local
                                    handled = true;
                                } else if !self.is_class && !self.is_function {
                                    // Global optimized candidate
                                    let name_lower = name.to_lowercase();
                                    let name_idx = self.chunk.add_constant(Constant::String(
                                        BoxString::new(name_lower.as_str()),
                                    ));

                                    // Initial check (standard instructions)
                                    self.compile_expression(cond_expr)?;
                                    let jump_idx = self.chunk.code.len();
                                    self.chunk
                                        .emit1(op::JUMP_IF_FALSE, 0, cond_expr.line as u32);
                                    self.chunk.emit0(op::POP, cond_expr.line as u32);
                                    exit_jump = Some(jump_idx);
                                    optimized_condition =
                                        Some((false, name_idx as u32, const_idx as u32)); // false = is_local
                                    handled = true;
                                }
                            }
                        }
                    }

                    if !handled {
                        self.compile_expression(cond_expr)?;
                        let jump_idx = self.chunk.code.len();
                        self.chunk.emit1(op::JUMP_IF_FALSE, 0, stmt.line as u32);
                        self.chunk.emit0(op::POP, stmt.line as u32);
                        exit_jump = Some(jump_idx);
                    }
                }

                let body_start = self.chunk.code.len();

                self.continue_patches.push(Vec::new());
                self.break_patches.push(Vec::new());
                self.jump_targets.push((self.pending_label.take(), true));
                self.loop_locals.push(self.locals.len());
                for stmt in body {
                    self.compile_statement(stmt, false)?;
                }
                let loop_local_count = self.loop_locals.last().copied().unwrap_or(0);
                self.loop_locals.pop();

                // Pop any locals declared inside the loop body before update/loop.
                while self.locals.len() > loop_local_count {
                    self.chunk.emit0(op::POP, stmt.line as u32);
                    self.locals.pop();
                }

                // Patch all continue jumps to land here (before the update step)
                let continue_target = self.chunk.code.len();
                if let Some(patches) = self.continue_patches.pop() {
                    for idx in patches {
                        let offset = continue_target - idx - 1;
                        self.chunk.code[idx] = op::JUMP as u32 | ((offset as u32) << 8);
                    }
                }

                let mut merged_into_step = false;
                if let Some(update_expr) = update {
                    let mut optimized_update = false;
                    if let ExpressionKind::Postfix { base, operator } = &update_expr.kind {
                        if *operator == "++" {
                            if let ExpressionKind::Identifier(name) = &base.kind {
                                if let Some(slot) = self.resolve_local(name) {
                                    // If condition is also `this_local < CONST`, merge into FOR_LOOP_STEP
                                    let can_merge = if let Some((is_local_cond, cond_slot, _)) =
                                        optimized_condition
                                    {
                                        is_local_cond && cond_slot == slot as u32
                                    } else {
                                        false
                                    };
                                    if can_merge {
                                        merged_into_step = true;
                                        // INC will be handled by FOR_LOOP_STEP; don't emit INC_LOCAL
                                    } else {
                                        self.chunk.emit1(
                                            op::INC_LOCAL,
                                            slot as u32,
                                            update_expr.line,
                                        );
                                    }
                                    optimized_update = true;
                                } else if !self.is_class && !self.is_function {
                                    let name_idx = self.chunk.add_constant(Constant::String(
                                        BoxString::new(name.as_str()),
                                    ));
                                    self.chunk.emit1(
                                        op::INC_GLOBAL,
                                        name_idx as u32,
                                        update_expr.line,
                                    );
                                    optimized_update = true;
                                }
                            }
                        }
                    }

                    if !optimized_update {
                        self.compile_expression(update_expr)?;
                        self.chunk.emit0(op::POP, stmt.line as u32);
                    }
                }

                // The fused compare-and-jump opcodes (FOR_LOOP_STEP, LOCAL_COMPARE_JUMP, GLOBAL_COMPARE_JUMP)
                // test the condition without pushing a boolean, so when they fall through (condition false)
                // the stack holds no bool: the one from the initial JUMP_IF_FALSE guard was already consumed
                // by the POP in the loop header. Each of them is followed by a JUMP over the bool-POP below,
                // which only applies to the early JUMP_IF_FALSE exit. Falling into that POP instead removed
                // the slot beneath the loop (an enclosing for-in's item or cursor, or a caller's local).
                let mut fused_exit_jump: Option<usize> = None;

                if let Some((is_local, idx, const_idx)) = optimized_condition {
                    let fused_op = if is_local && merged_into_step {
                        op::FOR_LOOP_STEP // increment local + compare + jump back
                    } else if is_local {
                        op::LOCAL_COMPARE_JUMP
                    } else {
                        op::GLOBAL_COMPARE_JUMP
                    };
                    let offset = self.chunk.code.len() - body_start + 3;
                    self.chunk.emit3(
                        fused_op,
                        idx as u32,
                        const_idx as u32,
                        offset as u32,
                        stmt.line as u32,
                    );
                    let jump_ip = self.chunk.code.len();
                    self.chunk.emit1(op::JUMP, 0, stmt.line as u32);
                    fused_exit_jump = Some(jump_ip);
                } else {
                    let loop_end = self.chunk.code.len();
                    let offset = loop_end - loop_start + 1;
                    self.chunk.emit1(op::LOOP, offset as u32, stmt.line as u32);
                }

                // Patch JUMP_IF_FALSE to land here; emit POP to discard the bool.
                // This POP is only reached via the early JUMP_IF_FALSE exit; the fused
                // opcode's fallthrough jumps past it (see fused_exit_jump).
                if let Some(idx) = exit_jump {
                    let exit_target = self.chunk.code.len();
                    let offset = exit_target - idx - 1;
                    self.chunk.code[idx] = op::JUMP_IF_FALSE as u32 | ((offset as u32) << 8);
                    self.chunk.emit0(op::POP, stmt.line as u32);
                }

                // Patch the fused opcode's done-jump to land here (after the bool-POP).
                if let Some(jump_ip) = fused_exit_jump {
                    let target = self.chunk.code.len();
                    let offset = target - jump_ip - 1;
                    self.chunk.code[jump_ip] = op::JUMP as u32 | ((offset as u32) << 8);
                }

                // `break` pops the body's locals but not the loop variable declared in the init clause (it is
                // still on the stack), so its jumps must land BEFORE `end_scope` emits that pop. Landing after
                // it leaked one stack slot per `break`, which shifted every later local of the function.
                let break_target = self.chunk.code.len();
                self.jump_targets.pop();
                if let Some(breaks) = self.break_patches.pop() {
                    for idx in breaks {
                        let offset = break_target - idx - 1;
                        self.chunk.code[idx] = op::JUMP as u32 | ((offset as u32) << 8);
                    }
                }

                self.end_scope();

                Ok(())
            }
            StatementKind::WhileLoop { condition, body } => {
                let loop_start = self.chunk.code.len();

                // 1. Evaluate condition
                self.compile_expression(condition)?;

                // 2. Jump to end if false
                let exit_jump = self.chunk.code.len();
                self.chunk.emit1(op::JUMP_IF_FALSE, 0, condition.line);

                // 3. Pop truthy result and execute body
                self.chunk.emit0(op::POP, condition.line);

                self.begin_scope();
                self.continue_patches.push(Vec::new());
                self.break_patches.push(Vec::new());
                self.jump_targets.push((self.pending_label.take(), true));
                self.loop_locals.push(self.locals.len());
                for stmt in body {
                    self.compile_statement(stmt, false)?;
                }
                self.loop_locals.pop();
                self.end_scope();

                // 4. Continue target
                let continue_target = self.chunk.code.len();
                let continues = self.continue_patches.pop().unwrap();
                for idx in continues {
                    let offset = continue_target - idx - 1;
                    self.chunk.code[idx] = op::JUMP as u32 | ((offset as u32) << 8);
                }

                // 5. Loop back
                let loop_end = self.chunk.code.len();
                let offset = loop_end - loop_start + 1;
                self.chunk.emit1(op::LOOP, offset as u32, condition.line);

                // 6. Exit target
                let exit_target = self.chunk.code.len();
                let exit_offset = exit_target - exit_jump - 1;
                self.chunk.code[exit_jump] = op::JUMP_IF_FALSE as u32 | ((exit_offset as u32) << 8);

                // 7. Pop falsy result
                self.chunk.emit0(op::POP, condition.line);

                // Patch any break jumps to land at the end of the loop
                let break_target = self.chunk.code.len();
                self.jump_targets.pop();
                if let Some(breaks) = self.break_patches.pop() {
                    for idx in breaks {
                        let offset = break_target - idx - 1;
                        self.chunk.code[idx] = op::JUMP as u32 | ((offset as u32) << 8);
                    }
                }

                Ok(())
            }
            StatementKind::DoWhile { body, condition } => {
                let loop_start = self.chunk.code.len();

                // 1. Execute body unconditionally first
                self.begin_scope();
                self.continue_patches.push(Vec::new());
                self.break_patches.push(Vec::new());
                self.jump_targets.push((self.pending_label.take(), true));
                self.loop_locals.push(self.locals.len());
                for stmt in body {
                    self.compile_statement(stmt, false)?;
                }
                self.loop_locals.pop();
                self.end_scope();

                // 2. Continue target
                let continue_target = self.chunk.code.len();
                let continues = self.continue_patches.pop().unwrap();
                for idx in continues {
                    let offset = continue_target - idx - 1;
                    self.chunk.code[idx] = op::JUMP as u32 | ((offset as u32) << 8);
                }

                // 3. Evaluate condition
                self.compile_expression(condition)?;

                // 4. Jump to exit if false
                let exit_jump = self.chunk.code.len();
                self.chunk.emit1(op::JUMP_IF_FALSE, 0, condition.line);

                // 5. Pop truthy result and loop back
                self.chunk.emit0(op::POP, condition.line);
                let loop_end = self.chunk.code.len();
                let offset = loop_end - loop_start + 1;
                self.chunk.emit1(op::LOOP, offset as u32, condition.line);

                // 6. Exit: patch exit_jump, pop falsy result
                let exit_target = self.chunk.code.len();
                let exit_offset = exit_target - exit_jump - 1;
                self.chunk.code[exit_jump] = op::JUMP_IF_FALSE as u32 | ((exit_offset as u32) << 8);
                self.chunk.emit0(op::POP, condition.line);

                // 7. Patch break jumps
                let break_target = self.chunk.code.len();
                self.jump_targets.pop();
                if let Some(breaks) = self.break_patches.pop() {
                    for idx in breaks {
                        let offset = break_target - idx - 1;
                        self.chunk.code[idx] = op::JUMP as u32 | ((offset as u32) << 8);
                    }
                }

                Ok(())
            }
            StatementKind::Switch {
                value,
                cases,
                default_case,
            } => {
                // 1. Evaluate switch value and leave it on the stack
                self.compile_expression(value)?;

                self.begin_scope();
                // Not pushing continue_patches since 'continue' isn't for switch, only 'break'.
                self.break_patches.push(Vec::new());
                self.jump_targets.push((None, false));
                self.loop_locals.push(self.locals.len());

                let mut jump_to_bodies = Vec::new();

                // 2. Generate case conditions
                for switch_case in cases {
                    self.chunk.emit0(op::DUP, stmt.line as u32);
                    self.compile_expression(&switch_case.value)?;
                    self.chunk.emit0(op::EQUAL, stmt.line as u32);

                    // If equal, jump to the body (we will patch this later)
                    let jump_idx = self.chunk.code.len();
                    self.chunk.emit1(op::JUMP_IF_FALSE, 0, stmt.line as u32);

                    // Equal: pop the comparison result
                    self.chunk.emit0(op::POP, stmt.line as u32);
                    // Also pop the switch value since we found a match
                    self.chunk.emit0(op::POP, stmt.line as u32);

                    // Jump to body start
                    let body_jump_idx = self.chunk.code.len();
                    self.chunk.emit1(op::JUMP, 0, stmt.line as u32);
                    jump_to_bodies.push(body_jump_idx);

                    // Not equal: patch the JUMP_IF_FALSE to here
                    let next_target = self.chunk.code.len();
                    let offset = next_target - jump_idx - 1;
                    self.chunk.code[jump_idx] = op::JUMP_IF_FALSE as u32 | ((offset as u32) << 8);

                    // Pop the falsy comparison result, leaving switch value on stack
                    self.chunk.emit0(op::POP, stmt.line as u32);
                }

                // 3. Generate default case jump
                // Pop the switch value as we either match default or fall out
                self.chunk.emit0(op::POP, stmt.line as u32);
                // The JUMP is patched below; patching the POP instead dropped the pop and left the switch
                // value on the stack for the default body (and after the switch when no case matched).
                let jump_to_default = self.chunk.code.len();
                self.chunk.emit1(op::JUMP, 0, stmt.line as u32);

                // 4. Generate case bodies
                let mut i = 0;
                for switch_case in cases {
                    // Patch the conditional jump to land at this body
                    let body_start = self.chunk.code.len();
                    let offset = body_start - jump_to_bodies[i] - 1;
                    self.chunk.code[jump_to_bodies[i]] = op::JUMP as u32 | ((offset as u32) << 8);

                    self.compile_switch_body(&switch_case.body, stmt.line as u32)?;
                    i += 1;
                }

                // 5. Generate default body
                let default_start = self.chunk.code.len();
                let def_offset = default_start - jump_to_default - 1;
                self.chunk.code[jump_to_default] = op::JUMP as u32 | ((def_offset as u32) << 8);

                if let Some(def_case) = default_case {
                    self.compile_switch_body(def_case, stmt.line as u32)?;
                }

                // Cleanup scope and loop_locals tracking
                self.loop_locals.pop();
                self.end_scope();

                // 6. Patch breaks
                let end_target = self.chunk.code.len();
                self.jump_targets.pop();
                if let Some(breaks) = self.break_patches.pop() {
                    for idx in breaks {
                        let offset = end_target - idx - 1;
                        self.chunk.code[idx] = op::JUMP as u32 | ((offset as u32) << 8);
                    }
                }

                Ok(())
            }
            StatementKind::FunctionDecl { .. } => {
                // Declarations are compiled at the top of the body that holds them (see
                // `hoist_function_declarations`), so there is nothing to emit where one stands.
                if self.hoisted_scope {
                    return Ok(());
                }
                self.compile_function_decl(stmt, is_last)
            }
            StatementKind::ForLoop {
                item,
                index,
                collection,
                body,
            } => {
                self.begin_scope();

                self.compile_expression(collection)?;
                let collection_slot = self.locals.len();
                self.locals.push(Local {
                    name: "$collection".to_string(),
                    depth: self.scope_depth,
                });

                let zero_idx = self.chunk.add_constant(Constant::Number(0.0));
                self.chunk.emit1(op::CONSTANT, zero_idx, stmt.line as u32);
                let cursor_slot = self.locals.len();
                self.locals.push(Local {
                    name: "$cursor".to_string(),
                    depth: self.scope_depth,
                });

                let loop_start = self.chunk.code.len();

                let has_index = index.is_some();
                let iter_next_idx = self.chunk.code.len();
                self.chunk.emit_iter_next(
                    collection_slot as u32,
                    cursor_slot as u32,
                    has_index,
                    stmt.line as u32,
                );

                // `break` and `continue` pop everything above the cursor, including the item (and index)
                // slots of this loop, so record the local count before they are added.
                let loop_locals_base = self.locals.len();

                // Script-level loop variables live in the `variables` scope (shared with closures,
                // readable and writable by the body); the stack slot only carries the iteration value.
                let script_scope = !self.is_function && !self.is_class;
                if script_scope {
                    self.add_local("$item".to_string());
                    self.publish_script_loop_variable(item, stmt.line as u32);
                    if let Some(index_name) = index {
                        self.add_local("$index".to_string());
                        self.publish_script_loop_variable(index_name, stmt.line as u32);
                    }
                } else {
                    self.add_local(item.clone());
                    if let Some(index_name) = index {
                        self.add_local(index_name.clone());
                    }
                }

                self.continue_patches.push(Vec::new());
                self.break_patches.push(Vec::new());
                self.jump_targets.push((self.pending_label.take(), true));
                self.loop_locals.push(loop_locals_base);
                for stmt in body {
                    self.compile_statement(stmt, false)?;
                }
                let loop_local_count = self.loop_locals.last().copied().unwrap_or(0);
                self.loop_locals.pop();

                // Pop the locals declared inside the body and the item (and index) slots before looping
                // back. `continue` and `break` pop the same slots before they jump, so every path reaches
                // the next iteration (or the loop exit) with only the collection and the cursor left.
                while self.locals.len() > loop_local_count {
                    self.chunk.emit0(op::POP, stmt.line as u32);
                    self.locals.pop();
                }

                // Patch continue jumps to land here (the loop variables are already popped)
                let continue_target = self.chunk.code.len();
                if let Some(patches) = self.continue_patches.pop() {
                    for idx in patches {
                        let offset = continue_target - idx - 1;
                        self.chunk.code[idx] = op::JUMP as u32 | ((offset as u32) << 8);
                    }
                }

                let loop_end = self.chunk.code.len();
                let offset = loop_end - loop_start + 1;
                self.chunk.emit1(op::LOOP, offset as u32, stmt.line as u32);

                let exit_target = self.chunk.code.len();
                let offset = exit_target - iter_next_idx - 3;
                self.chunk.code[iter_next_idx + 2] = offset as u32;

                // Patch any break jumps to land at the end of the loop
                let break_target = self.chunk.code.len();
                self.jump_targets.pop();
                if let Some(breaks) = self.break_patches.pop() {
                    for idx in breaks {
                        let offset = break_target - idx - 1;
                        self.chunk.code[idx] = op::JUMP as u32 | ((offset as u32) << 8);
                    }
                }

                // Normal exit and `break` both land here: a query being walked goes back to its first row.
                self.chunk.emit1(op::ITER_END, collection_slot as u32, stmt.line as u32);

                self.end_scope();
                Ok(())
            }
        }
    }

    fn compile_expression(&mut self, expr: &Expression) -> Result<()> {
        self.current_line = expr.line;
        match &expr.kind {
            ExpressionKind::DynamicNew { class_name, args } => {
                self.compile_runtime_constructor(RuntimeClass::Named(class_name), args, expr.line)
            }
            ExpressionKind::New { class_path, args } => {
                // BoxLang announces `afterBoxClassCreation` and `afterBoxClassInit` for every class it builds, so
                // a `new` of a BoxLang class becomes `__bxClassEvents( new X( ... ), "X" )`, which hands the
                // instance back after announcing. The wrapped `new` is compiled the ordinary way.
                let prefix = class_path.split(':').next().unwrap_or_default().to_lowercase();
                let foreign = class_path.contains(':') && matches!(prefix.as_str(), "java" | "rust" | "js")
                    || class_path.get(..3).is_some_and(|start| start.eq_ignore_ascii_case("js."));
                if !std::mem::take(&mut self.class_events_wrapped) && !foreign {
                    let line = expr.line;
                    let name = Expression::new(
                        ExpressionKind::Literal(Literal::String(vec![crate::ast::StringPart::Text(class_path.clone())])),
                        line,
                    );
                    let wrapped = Expression::new(
                        ExpressionKind::FunctionCall {
                            base: Box::new(Expression::new(ExpressionKind::Identifier("__bxClassEvents".into()), line)),
                            args: vec![expr.clone(), name]
                                .into_iter()
                                .map(|value| crate::ast::Argument { name: None, value })
                                .collect(),
                        },
                        line,
                    );
                    self.class_events_wrapped = true;
                    return self.compile_expression(&wrapped);
                }
                let lower_path = class_path.to_lowercase();
                let mut resolved_path = self
                    .imports
                    .get(&lower_path)
                    .cloned()
                    .unwrap_or(class_path.clone());

                // js: imports are bound to globals at load time; they are not instantiate-able classes.
                if resolved_path.to_lowercase().starts_with("js:") {
                    resolved_path = class_path.clone();
                }

                // `new js.X(...)`: `js` is the browser global, so the path is a JS constructor
                // (`js.X` or `js.a.b.X`), never a BoxLang class file. The VM's NEW handler runs
                // Reflect::construct on it.
                if let Some(js_path) = class_path
                    .get(3..)
                    .filter(|_| class_path[..3].eq_ignore_ascii_case("js."))
                {
                    if args.iter().any(|arg| arg.name.is_some()) { bail!("Cannot use named arguments on a JavaScript constructor."); }
                    if args.iter().any(|arg| matches!(arg.value.kind, ExpressionKind::Spread(_))) { bail!("JavaScript constructor spread arguments are not yet supported"); }
                    let js_global = self.chunk.add_constant(Constant::String(BoxString::new("js")));
                    self.chunk.emit1(op::GET_GLOBAL, js_global, expr.line);
                    for segment in js_path.split('.') {
                        let idx = self.chunk.add_constant(Constant::String(BoxString::new(segment)));
                        self.chunk.emit1(op::MEMBER, idx, expr.line);
                    }
                    for arg in args { self.compile_expression(&arg.value)?; }
                    self.chunk.emit1(op::NEW, args.len() as u32, expr.line);
                    return Ok(());
                }

                if resolved_path.to_lowercase().starts_with("java:") {
                    let java_class = &resolved_path[5..];

                    self.compile_class_reference(&format!("java:{java_class}"), expr.line);
                    if args.iter().any(|arg| arg.name.is_some()) { bail!("Cannot use named arguments on a Java constructor."); }
                    if args.iter().any(|arg| matches!(arg.value.kind, ExpressionKind::Spread(_))) { bail!("Java constructor spread arguments are not yet supported"); }
                    for arg in args { self.compile_expression(&arg.value)?; }
                    let init = self.chunk.add_constant(Constant::String(BoxString::new("init")));
                    self.chunk.emit2(op::INVOKE, init, args.len() as u32, expr.line);
                    return Ok(());
                }

                if resolved_path.to_lowercase().starts_with("rust:") {
                    let rust_class = &resolved_path[5..];

                    // Push createObject onto stack
                    let bif_name_idx = self
                        .chunk
                        .add_constant(Constant::String(BoxString::new("createobject")));
                    self.chunk.emit1(op::GET_GLOBAL, bif_name_idx, expr.line);

                    // Push type "rust"
                    let type_idx = self
                        .chunk
                        .add_constant(Constant::String(BoxString::new("rust")));
                    self.chunk.emit1(op::CONSTANT, type_idx, expr.line);

                    // Push class name
                    let class_idx = self
                        .chunk
                        .add_constant(Constant::String(BoxString::new(rust_class)));
                    self.chunk.emit1(op::CONSTANT, class_idx, expr.line);

                    // Push arguments
                    for arg in args {
                        self.compile_expression(&arg.value)?;
                    }

                    // Call createObject(type, class, ...args)
                    self.chunk.emit1(op::CALL, 2 + args.len() as u32, expr.line);
                    return Ok(());
                }

                if resolved_path.to_ascii_lowercase().starts_with("bx:") {
                    resolved_path = resolved_path[3..].to_owned();
                }
                let bundled_self = self.runtime_module_classes && self.class_name.as_deref() == Some(resolved_path.as_str());
                if bundled_self || self.is_runtime_module_class(&resolved_path) {
                    let class_name = Expression::new(ExpressionKind::Literal(Literal::String(vec![StringPart::Text(resolved_path)])), expr.line);
                    return self.compile_runtime_constructor(RuntimeClass::Named(&class_name), args, expr.line);
                }

                let mut class_has_init = false;
                if resolved_path.contains('.') || self.plain_class_file(&resolved_path)? {
                    let class_val = match self.load_used_class(&resolved_path)? {
                        UsedClass::Loaded(class) => class,
                        UsedClass::Late(global) => return self.compile_runtime_constructor(RuntimeClass::Global(&global), args, expr.line),
                    };
                    if let Constant::Class(ref cls) = class_val {
                        if cls.modifiers.is_abstract {
                            bail!("Cannot instantiate abstract class {}", cls.name);
                        }
                        class_has_init = cls
                            .methods
                            .iter()
                            .any(|(n, _)| n.eq_ignore_ascii_case("init"))
                            // parents loaded from other files are not in this chunk yet
                            || self.pending_parent_defs.iter().any(|(_, parent)| {
                                matches!(parent, Constant::Class(p) if p.methods.iter().any(|(n, _)| n.eq_ignore_ascii_case("init")))
                            })
                            || cls
                                .extends
                                .as_deref()
                                .is_some_and(|parent| self.class_chain_has_init(parent, 0));
                    }
                    self.emit_loaded_class(class_val, expr.line);
                } else {
                    if let Some(class) = self.find_class_constant(&resolved_path)? {
                        if class.modifiers.is_abstract {
                            bail!("Cannot instantiate abstract class {}", class.name);
                        }
                        class_has_init = class
                            .methods
                            .iter()
                            .any(|(n, _)| n.eq_ignore_ascii_case("init"));
                    }
                    // Check inline classes in this chunk or any parent chunk tracked
                    // via the shared class_has_init_map.
                    if !class_has_init {
                        class_has_init = self
                            .class_has_init_map
                            .get(&resolved_path.to_lowercase())
                            .copied()
                            .unwrap_or(false);
                    }
                    if !class_has_init {
                        class_has_init = self.chunk.constants.iter().any(|c| {
                            if let Constant::Class(cls) = c {
                                cls.name.eq_ignore_ascii_case(&resolved_path)
                                    && cls
                                        .methods
                                        .iter()
                                        .any(|(n, _)| n.eq_ignore_ascii_case("init"))
                            } else {
                                false
                            }
                        });
                    }
                    if !class_has_init {
                        class_has_init = self.class_chain_has_init(&resolved_path, 0);
                    }
                    let class_idx = self
                        .chunk
                        .add_constant(Constant::String(BoxString::new(resolved_path.as_str())));
                    self.chunk.emit1(op::GET_GLOBAL, class_idx, expr.line);
                }

                let mut arg_names = Vec::new();
                let mut has_named = false;
                for arg in args {
                    if let Some(name) = &arg.name {
                        arg_names.push(name.clone());
                        has_named = true;
                    } else {
                        arg_names.push("".to_string());
                    }
                    self.compile_expression(&arg.value)?;
                }

                // OpNew(args.len()) replaces Class with Instance BELOW args
                // and sets up the constructor frame
                self.chunk.emit1(op::NEW, args.len() as u32, expr.line);

                // JS imports are constructors; args are passed directly via Reflect::construct
                // in the VM's NEW handler. They do not have a separate init() method.
                let is_js_import = self
                    .imports
                    .get(&lower_path)
                    .map(|p| p.to_lowercase().starts_with("js:"))
                    == Some(true);

                // Call init() if args were passed or if the class is known to define init().
                // BoxLang yields the instance unless init() returns a non-null value, so
                // keep a copy of the instance below the receiver and settle it afterwards.
                if (!args.is_empty() || class_has_init) && !is_js_import {
                    self.chunk
                        .emit1(op::DUP_BELOW, args.len() as u32, expr.line);
                    let name_idx = self
                        .chunk
                        .add_constant(Constant::String(BoxString::new("init")));
                    if has_named {
                        let names_idx = self.chunk.add_constant(Constant::StringArray(arg_names));
                        self.chunk.emit3(
                            op::INVOKE_NAMED,
                            name_idx as u32,
                            args.len() as u32,
                            names_idx as u32,
                            expr.line,
                        );
                    } else {
                        self.chunk
                            .emit2(op::INVOKE, name_idx as u32, args.len() as u32, expr.line);
                    }
                    self.chunk.emit0(op::CTOR_FINISH, expr.line);
                }

                Ok(())
            }
            ExpressionKind::Literal(lit) => match lit {
                Literal::Number(n) => {
                    let idx = self.chunk.add_constant(Constant::Number(*n));
                    self.chunk.emit1(op::CONSTANT, idx as u32, expr.line);
                    Ok(())
                }
                Literal::String(parts) => {
                    if parts.is_empty() {
                        let idx = self
                            .chunk
                            .add_constant(Constant::String(BoxString::new("")));
                        self.chunk.emit1(op::CONSTANT, idx as u32, expr.line);
                        return Ok(());
                    }
                    self.compile_string_part(&parts[0])?;
                    for i in 1..parts.len() {
                        self.compile_string_part(&parts[i])?;
                        self.chunk.emit0(op::STRING_CONCAT, expr.line);
                    }
                    Ok(())
                }
                Literal::Boolean(b) => {
                    let idx = self.chunk.add_constant(Constant::Boolean(*b));
                    self.chunk.emit1(op::CONSTANT, idx as u32, expr.line);
                    Ok(())
                }
                Literal::Null => {
                    let idx = self.chunk.add_constant(Constant::Null);
                    self.chunk.emit1(op::CONSTANT, idx as u32, expr.line);
                    Ok(())
                }
                Literal::Array(items) => {
                    let has_spread = items
                        .iter()
                        .any(|i| matches!(i.kind, ExpressionKind::Spread(_)));
                    if has_spread {
                        let count = items.len() as u32;
                        for item in items {
                            let (is_spread, inner) = match &item.kind {
                                ExpressionKind::Spread(expr) => (true, expr.as_ref()),
                                _ => (false, item),
                            };
                            // Push spread marker (boolean)
                            let marker_idx = self.chunk.add_constant(Constant::Boolean(is_spread));
                            self.chunk.emit1(op::CONSTANT, marker_idx, expr.line);
                            // Push the value
                            self.compile_expression(inner)?;
                        }
                        self.chunk.emit1(op::ARRAY_SPREAD, count, expr.line);
                    } else {
                        for item in items {
                            self.compile_expression(item)?;
                        }
                        self.chunk.emit1(op::ARRAY, items.len() as u32, expr.line);
                    }
                    Ok(())
                }
                Literal::OrderedStruct(members) => {
                    self.compile_expression(&Expression::new(ExpressionKind::Literal(Literal::Struct(members.clone())), expr.line))?;
                    self.chunk.emit0(op::MARK_ORDERED, expr.line);
                    Ok(())
                }
                Literal::Struct(members) => {
                    let has_spread = members
                        .iter()
                        .any(|(key_expr, _)| matches!(key_expr.kind, ExpressionKind::Spread(_)));
                    if has_spread {
                        for (key_expr, val_expr) in members {
                            match &key_expr.kind {
                                ExpressionKind::Spread(inner) => {
                                    self.compile_expression(inner)?;
                                    let marker_idx =
                                        self.chunk.add_constant(Constant::Boolean(true));
                                    self.chunk.emit1(op::CONSTANT, marker_idx, expr.line);
                                }
                                ExpressionKind::Identifier(name) => {
                                    let idx = self.chunk.add_constant(Constant::String(
                                        BoxString::new(name.as_str()),
                                    ));
                                    self.chunk.emit1(op::CONSTANT, idx as u32, expr.line);
                                    self.compile_expression(val_expr)?;
                                    let marker_idx =
                                        self.chunk.add_constant(Constant::Boolean(false));
                                    self.chunk.emit1(op::CONSTANT, marker_idx, expr.line);
                                }
                                _ => {
                                    self.compile_expression(key_expr)?;
                                    self.compile_expression(val_expr)?;
                                    let marker_idx =
                                        self.chunk.add_constant(Constant::Boolean(false));
                                    self.chunk.emit1(op::CONSTANT, marker_idx, expr.line);
                                }
                            }
                        }
                        self.chunk
                            .emit1(op::STRUCT_SPREAD, members.len() as u32, expr.line);
                    } else {
                        for (key_expr, val_expr) in members {
                            match &key_expr.kind {
                                ExpressionKind::Identifier(name) => {
                                    let idx = self.chunk.add_constant(Constant::String(
                                        BoxString::new(name.as_str()),
                                    ));
                                    self.chunk.emit1(op::CONSTANT, idx as u32, expr.line);
                                }
                                _ => self.compile_expression(key_expr)?,
                            }
                            self.compile_expression(val_expr)?;
                        }
                        self.chunk
                            .emit1(op::STRUCT, members.len() as u32, expr.line);
                    }
                    Ok(())
                }
                Literal::Function {
                    params,
                    annotations,
                    body,
                    is_lambda,
                } => {
                    let anon_name = format!("anonymous@{}@{}", expr.line, self.chunk.code.len());
                    let func = self.compile_function(
                        &anon_name,
                        &params,
                        &body,
                        AstFunctionModifiers { annotations: annotations.clone(), ..Default::default() },
                        if *is_lambda {
                            FunctionKind::Lambda
                        } else {
                            FunctionKind::Closure
                        },
                    )?;
                    let func_idx = self.chunk.add_constant(Constant::CompiledFunction(func));
                    self.chunk.emit1(op::CONSTANT, func_idx, expr.line);
                    Ok(())
                }
            },
            ExpressionKind::Binary {
                left,
                operator,
                right,
            } => {
                // Short-circuit operators handle their own right-side compilation
                match operator.as_str() {
                    "||" => {
                        self.compile_expression(left)?;
                        self.chunk.emit0(op::NOT, expr.line);
                        self.chunk.emit0(op::NOT, expr.line);
                        // If left is falsy, skip the unconditional jump to land at pop+right
                        let jif_idx = self.chunk.code.len();
                        self.chunk.emit1(op::JUMP_IF_FALSE, 0, expr.line);
                        // Left is truthy: jump past pop+right to end
                        let jump_idx = self.chunk.code.len();
                        self.chunk.emit1(op::JUMP, 0, expr.line);
                        // False path: pop falsy left, evaluate right
                        let false_target = self.chunk.code.len();
                        self.chunk.code[jif_idx] =
                            op::JUMP_IF_FALSE as u32 | (((false_target - jif_idx - 1) as u32) << 8);
                        self.chunk.emit0(op::POP, expr.line);
                        self.compile_expression(right)?;
                        // Logical operators return a boolean in BoxLang, not the
                        // operand value.  Normalize both short-circuit paths.
                        self.chunk.emit0(op::NOT, expr.line);
                        self.chunk.emit0(op::NOT, expr.line);
                        // Patch unconditional jump to end
                        let end_target = self.chunk.code.len();
                        self.chunk.code[jump_idx] =
                            op::JUMP as u32 | (((end_target - jump_idx - 1) as u32) << 8);
                        return Ok(());
                    }
                    ".." => {
                        self.compile_range(expr, left, right, false, false);
                        return Ok(());
                    }
                    "..<" => {
                        self.compile_range(expr, left, right, false, true);
                        return Ok(());
                    }
                    ">.." => {
                        self.compile_range(expr, left, right, true, false);
                        return Ok(());
                    }
                    ">..<" => {
                        self.compile_range(expr, left, right, true, true);
                        return Ok(());
                    }
                    "contains" | "ct" => {
                        self.compile_expression(left)?;
                        self.compile_expression(right)?;
                        self.chunk.emit0(op::CONTAINS, expr.line);
                        return Ok(());
                    }
                    "not contains" => {
                        self.compile_expression(left)?;
                        self.compile_expression(right)?;
                        self.chunk.emit0(op::CONTAINS, expr.line);
                        self.chunk.emit0(op::NOT, expr.line);
                        return Ok(());
                    }
                    "instanceof" => {
                        self.compile_expression(left)?;
                        self.compile_expression(right)?;
                        self.chunk.emit0(op::INSTANCEOF, expr.line);
                        return Ok(());
                    }
                    "castas" => {
                        self.compile_expression(left)?;
                        self.compile_expression(right)?;
                        self.chunk.emit0(op::CASTAS, expr.line);
                        return Ok(());
                    }
                    "&&" => {
                        self.compile_expression(left)?;
                        self.chunk.emit0(op::NOT, expr.line);
                        self.chunk.emit0(op::NOT, expr.line);
                        // If left is falsy, jump to end (left stays on stack as result)
                        let jif_idx = self.chunk.code.len();
                        self.chunk.emit1(op::JUMP_IF_FALSE, 0, expr.line);
                        // Left is truthy: pop it, evaluate right
                        self.chunk.emit0(op::POP, expr.line);
                        self.compile_expression(right)?;
                        // Logical operators return a boolean in BoxLang, not the
                        // operand value.  Normalize both short-circuit paths.
                        self.chunk.emit0(op::NOT, expr.line);
                        self.chunk.emit0(op::NOT, expr.line);
                        // Patch JumpIfFalse to end
                        let end_target = self.chunk.code.len();
                        self.chunk.code[jif_idx] =
                            op::JUMP_IF_FALSE as u32 | (((end_target - jif_idx - 1) as u32) << 8);
                        return Ok(());
                    }
                    _ => {}
                }
                // All other operators: eager evaluation
                self.compile_expression(left)?;
                self.compile_expression(right)?;
                match operator.as_str() {
                    "+" => {
                        let mut specialized = false;
                        if let (
                            ExpressionKind::Literal(Literal::Number(a)),
                            ExpressionKind::Literal(Literal::Number(b)),
                        ) = (&left.kind, &right.kind)
                        {
                            if a.fract() == 0.0 && b.fract() == 0.0 {
                                self.chunk.emit0(op::ADD_INT, expr.line);
                            } else {
                                self.chunk.emit0(op::ADD_FLOAT, expr.line);
                            }
                            specialized = true;
                        }

                        if !specialized {
                            self.chunk.emit0(op::ADD, expr.line);
                        }
                    }
                    "-" => {
                        let mut specialized = false;
                        if let (
                            ExpressionKind::Literal(Literal::Number(a)),
                            ExpressionKind::Literal(Literal::Number(b)),
                        ) = (&left.kind, &right.kind)
                        {
                            if a.fract() == 0.0 && b.fract() == 0.0 {
                                self.chunk.emit0(op::SUB_INT, expr.line);
                            } else {
                                self.chunk.emit0(op::SUB_FLOAT, expr.line);
                            }
                            specialized = true;
                        }
                        if !specialized {
                            self.chunk.emit0(op::SUBTRACT, expr.line);
                        }
                    }
                    "*" => {
                        let mut specialized = false;
                        if let (
                            ExpressionKind::Literal(Literal::Number(a)),
                            ExpressionKind::Literal(Literal::Number(b)),
                        ) = (&left.kind, &right.kind)
                        {
                            if a.fract() == 0.0 && b.fract() == 0.0 {
                                self.chunk.emit0(op::MUL_INT, expr.line);
                            } else {
                                self.chunk.emit0(op::MUL_FLOAT, expr.line);
                            }
                            specialized = true;
                        }
                        if !specialized {
                            self.chunk.emit0(op::MULTIPLY, expr.line);
                        }
                    }
                    "/" => {
                        let mut specialized = false;
                        if let (
                            ExpressionKind::Literal(Literal::Number(_)),
                            ExpressionKind::Literal(Literal::Number(_)),
                        ) = (&left.kind, &right.kind)
                        {
                            self.chunk.emit0(op::DIV_FLOAT, expr.line);
                            specialized = true;
                        }
                        if !specialized {
                            self.chunk.emit0(op::DIVIDE, expr.line);
                        }
                    }
                    "\\" => self.chunk.emit0(op::INTEGER_DIVIDE, expr.line),
                    "%" => self.chunk.emit0(op::MODULO, expr.line),
                    "&" => self.chunk.emit0(op::STRING_CONCAT, expr.line),
                    "==" => self.chunk.emit0(op::EQUAL, expr.line),
                    "===" => self.chunk.emit0(op::STRICT_EQUAL, expr.line),
                    "!=" => self.chunk.emit0(op::NOT_EQUAL, expr.line),
                    "!==" => self.chunk.emit0(op::STRICT_NOT_EQUAL, expr.line),
                    "<" => self.chunk.emit0(op::LESS, expr.line),
                    "<=" => self.chunk.emit0(op::LESS_EQUAL, expr.line),
                    ">" => self.chunk.emit0(op::GREATER, expr.line),
                    ">=" => self.chunk.emit0(op::GREATER_EQUAL, expr.line),
                    "b|" => self.chunk.emit0(op::BIT_OR, expr.line),
                    "b&" => self.chunk.emit0(op::BIT_AND, expr.line),
                    "b^" => self.chunk.emit0(op::BIT_XOR, expr.line),
                    "b<<" => self.chunk.emit0(op::BIT_SHL, expr.line),
                    "b>>" => self.chunk.emit0(op::BIT_SHR, expr.line),
                    "b>>>" => self.chunk.emit0(op::BIT_USHR, expr.line),
                    "xor" => self.chunk.emit0(op::XOR_OP, expr.line),
                    "eqv" => self.chunk.emit0(op::EQV_OP, expr.line),
                    "^" => self.chunk.emit0(op::POW, expr.line),
                    _ => bail!("Unknown operator: {}", operator),
                }
                Ok(())
            }
            ExpressionKind::UnaryNot(inner) => {
                self.compile_expression(inner)?;
                self.chunk.emit0(op::NOT, expr.line);
                Ok(())
            }
            ExpressionKind::UnaryBitwiseNot(inner) => {
                self.compile_expression(inner)?;
                self.chunk.emit0(op::BIT_NOT, expr.line);
                Ok(())
            }
            ExpressionKind::Ternary {
                condition,
                then_expr,
                else_expr,
            } => {
                // Compile condition
                self.compile_expression(condition)?;
                // Jump to else branch if false
                let jif_idx = self.chunk.code.len();
                self.chunk.emit1(op::JUMP_IF_FALSE, 0, expr.line);
                // True branch
                self.chunk.emit0(op::POP, expr.line);
                self.compile_expression(then_expr)?;
                // Jump over else branch
                let jump_idx = self.chunk.code.len();
                self.chunk.emit1(op::JUMP, 0, expr.line);
                // False branch
                let else_target = self.chunk.code.len();
                self.chunk.code[jif_idx] =
                    op::JUMP_IF_FALSE as u32 | (((else_target - jif_idx - 1) as u32) << 8);
                self.chunk.emit0(op::POP, expr.line);
                self.compile_expression(else_expr)?;
                // Patch end jump
                let end_target = self.chunk.code.len();
                self.chunk.code[jump_idx] =
                    op::JUMP as u32 | (((end_target - jump_idx - 1) as u32) << 8);
                Ok(())
            }
            ExpressionKind::Elvis { left, right } => {
                self.compile_safe_chain(left)?;
                // If null, skip unconditional jump to land at pop+right
                let jmp_null_idx = self.chunk.code.len();
                self.chunk.emit1(op::JUMP_IF_NULL, 0, expr.line);
                // If not null, jump over the right expression
                let jmp_end_idx = self.chunk.code.len();
                self.chunk.emit1(op::JUMP, 0, expr.line);
                // Null branch
                let null_target = self.chunk.code.len();
                self.chunk.code[jmp_null_idx] =
                    op::JUMP_IF_NULL as u32 | (((null_target - jmp_null_idx - 1) as u32) << 8);
                self.chunk.emit0(op::POP, expr.line); // Pop the null
                self.compile_expression(right)?;
                // Patch end jump
                let end_target = self.chunk.code.len();
                self.chunk.code[jmp_end_idx] =
                    op::JUMP as u32 | (((end_target - jmp_end_idx - 1) as u32) << 8);
                Ok(())
            }
            ExpressionKind::Spread(expr) => {
                self.compile_expression(expr)?;
                Ok(())
            }
            ExpressionKind::QualifiedClass(path) if !path.contains('.') => {
                // A bare class name: an import, else a class or global, but never a local variable.
                let lower_name = path.to_lowercase();
                if let Some(target) = self.imports.get(&lower_name).filter(|t| t.to_ascii_lowercase().starts_with("java:") || self.is_runtime_module_class(t)) {
                    let target = target.clone();
                    self.compile_class_reference(&target, expr.line);
                } else if let Some(file_class) = self.imports.get(&lower_name)
                    .filter(|t| !self.is_class && !self.is_function
                        && !t.to_ascii_lowercase().starts_with("js:") && self.resolve_source_file(t).is_ok())
                    .cloned()
                {
                    // An imported class file: load it now, the way `new Name()` does.
                    let class = self.load_used_class(&file_class)?;
                    self.emit_used_class(class, expr.line);
                } else {
                    if self.is_class || self.is_function {
                        // The `::` prefix tells the VM to look for a class and skip local variables.
                        let idx = self.chunk.add_constant(Constant::String(BoxString::new(&format!("::{path}"))));
                        self.chunk.emit1(op::GET_PRIVATE, idx as u32, expr.line);
                    } else {
                        let idx = self.chunk.add_constant(Constant::String(BoxString::new(path.as_str())));
                        self.chunk.emit1(op::GET_GLOBAL, idx as u32, expr.line);
                    }
                }
                Ok(())
            }
            ExpressionKind::QualifiedClass(path) => {
                if self.is_runtime_module_class(path) {
                    self.compile_class_reference(path, expr.line);
                } else {
                    let class = self.load_used_class(path)?;
                    self.emit_used_class(class, expr.line);
                }
                Ok(())
            }
            ExpressionKind::Identifier(name) => {
                let lower_name = name.to_lowercase();
                let is_js_import = self
                    .imports
                    .get(&lower_name)
                    .map(|p| p.to_lowercase().starts_with("js:"))
                    == Some(true);
                // Outside a class `static` is a name like any other, as in BoxLang; in a class it is the static scope.
                if lower_name == "static" && self.class_name.is_some() {
                    let owner = self.class_name.as_ref().context("Static scope requires a declaring class")?;
                    let idx = self.chunk.add_constant(Constant::String(BoxString::new(&BxClass::constructor_name(owner))));
                    self.chunk.emit1(op::GET_STATIC_SCOPE, idx, expr.line);
                } else if lower_name == "this" {
                    if self.static_function_kind.is_some() {
                        bail!("Cannot reference 'this' in a static function");
                    }
                    let idx = self
                        .chunk
                        .add_constant(Constant::String(BoxString::new("this")));
                    self.chunk.emit1(if self.safe_read { op::GET_PRIVATE_SAFE } else { op::GET_PRIVATE }, idx as u32, expr.line);
                } else if lower_name == "variables" {
                    let idx = self
                        .chunk
                        .add_constant(Constant::String(BoxString::new("variables")));
                    self.chunk.emit1(op::GET_PRIVATE, idx as u32, expr.line);
                } else if let Some(slot) = self.resolve_local(&name) {
                    self.chunk.emit1(op::GET_LOCAL, slot as u32, expr.line);
                } else if let Some(path) = self.imports.get(&lower_name).filter(|path| path.to_ascii_lowercase().starts_with("java:") || self.is_runtime_module_class(path)) {
                    let path = path.clone();
                    self.compile_class_reference(&path, expr.line);
                } else if (self.is_class || self.is_function) && !is_js_import {
                    let idx = self
                        .chunk
                        .add_constant(Constant::String(BoxString::new(name.as_str())));
                    self.chunk.emit1(if self.safe_read { op::GET_PRIVATE_SAFE } else { op::GET_PRIVATE }, idx as u32, expr.line);
                } else {
                    let idx = self
                        .chunk
                        .add_constant(Constant::String(BoxString::new(name.as_str())));
                    // At the top of a script an undefined variable is an error, unless the read is in a safe chain.
                    self.chunk.emit1(if self.safe_read { op::GET_GLOBAL } else { op::GET_GLOBAL_CHECKED }, idx as u32, expr.line);
                }
                Ok(())
            }
            ExpressionKind::Assignment { target, value } => {
                match target {
                    crate::ast::AssignmentTarget::Identifier(name) => {
                        let lower_name = name.to_lowercase();
                        if lower_name == "variables" {
                            bail!("Cannot assign to the 'variables' scope directly");
                        }
                        let is_js_import = self
                            .imports
                            .get(&lower_name)
                            .map(|p| p.to_lowercase().starts_with("js:"))
                            == Some(true);
                        self.compile_expression(value)?;
                        if let Some(slot) = self.resolve_local(&name) {
                            self.chunk.emit1(op::SET_LOCAL, slot as u32, expr.line);
                        } else if (self.is_class || self.is_function) && !is_js_import {
                            let name_idx = self
                                .chunk
                                .add_constant(Constant::String(BoxString::new(name.as_str())));
                            self.chunk
                                .emit1(op::SET_PRIVATE, name_idx as u32, expr.line);
                        } else {
                            let name_idx = self
                                .chunk
                                .add_constant(Constant::String(BoxString::new(name.as_str())));
                            self.chunk.emit1(op::SET_GLOBAL, name_idx as u32, expr.line);
                        }
                    }
                    crate::ast::AssignmentTarget::Member { base, member } => {
                        self.compile_assignment_base(base)?;
                        self.compile_expression(value)?;
                        let name_idx = self
                            .chunk
                            .add_constant(Constant::String(BoxString::new(member.as_str())));
                        self.chunk.emit1(op::SET_MEMBER, name_idx as u32, expr.line);
                    }
                    crate::ast::AssignmentTarget::Index { base, index } => {
                        self.compile_index_assignment_base(base, index)?;
                        self.compile_expression(index)?;
                        self.compile_expression(value)?;
                        self.chunk.emit0(op::SET_INDEX, expr.line);
                    }
                }
                Ok(())
            }
            ExpressionKind::FunctionCall { base, args } => {
                if let ExpressionKind::MemberAccess { base: owner, member } = &base.kind {
                    if matches!(&owner.kind, ExpressionKind::Identifier(id) if id.eq_ignore_ascii_case("super"))
                        && self.resolve_local("super").is_none()
                    {
                        return self.compile_super_call(member, args, expr.line);
                    }
                }
                if let ExpressionKind::Identifier(name) = &base.kind {
                    if self.resolve_local(name).is_none() {
                        if let Some(path) = self.imports.get(&name.to_ascii_lowercase()).filter(|path| path.to_ascii_lowercase().starts_with("java:") || self.is_runtime_module_class(path)).cloned() {
                            return self.compile_expression(&Expression::new(ExpressionKind::New { class_path:path, args:args.clone() }, expr.line));
                        }
                    }
                }
                // BoxLang hands the whole column to `array*` functions and `jsonSerialize` when the first
                // argument is bracket access on a query.
                self.column_array_arg = None;
                if let (ExpressionKind::Identifier(name), Some(first)) = (&base.kind, args.first()) {
                    let lower = name.to_ascii_lowercase();
                    if (lower.starts_with("array") || lower == "jsonserialize")
                        && matches!(first.value.kind, ExpressionKind::ArrayAccess { .. })
                    {
                        self.column_array_arg = Some(&first.value as *const Expression as usize);
                    }
                }
                let mut arg_names = Vec::new();
                let mut has_named = false;

                for arg in args {
                    if let Some(name) = &arg.name {
                        arg_names.push(name.to_lowercase());
                        has_named = true;
                    } else {
                        arg_names.push("".to_string());
                    }
                }

                if let ExpressionKind::Identifier(name) = &base.kind {
                    let lower_name = name.to_lowercase();
                    if lower_name == "println" || lower_name == "echo" {
                        for arg in args {
                            self.compile_expression(&arg.value)?;
                        }
                        self.chunk.emit1(op::PRINTLN, args.len() as u32, expr.line);
                        let null_idx = self.chunk.add_constant(Constant::Null);
                        self.chunk.emit1(op::CONSTANT, null_idx, expr.line);
                        return Ok(());
                    }
                    if lower_name == "print" {
                        for arg in args {
                            self.compile_expression(&arg.value)?;
                        }
                        self.chunk.emit1(op::PRINT, args.len() as u32, expr.line);
                        let null_idx = self.chunk.add_constant(Constant::Null);
                        self.chunk.emit1(op::CONSTANT, null_idx, expr.line);
                        return Ok(());
                    }
                    if lower_name == "isnull" && args.len() == 1 && args[0].name.is_none() {
                        self.compile_expression(&base)?;
                        // `isNull( a.b.c )` and `isNull( a[ "k" ] )` are true when any key on the way is missing.
                        self.compile_safe_chain(&args[0].value)?;
                        self.chunk.emit1(op::CALL, 1, expr.line);
                        return Ok(());
                    }
                }

                // BoxLang compatibility: unqualified method calls inside a class
                // implicitly use `this` as the receiver.
                if self.is_class {
                    if let ExpressionKind::Identifier(name) = &base.kind {
                        if self.class_methods.contains(&name.to_lowercase()) {
                            let this_idx = self
                                .chunk
                                .add_constant(Constant::String(BoxString::new("this")));
                            self.chunk
                                .emit1(op::GET_PRIVATE, this_idx as u32, expr.line);
                            for arg in args {
                                self.compile_expression(&arg.value)?;
                            }
                            let name_idx = self
                                .chunk
                                .add_constant(Constant::String(BoxString::new(name.as_str())));
                            if has_named {
                                let names_idx =
                                    self.chunk.add_constant(Constant::StringArray(arg_names));
                                self.chunk.emit3(
                                    op::INVOKE_NAMED,
                                    name_idx as u32,
                                    args.len() as u32,
                                    names_idx as u32,
                                    expr.line,
                                );
                            } else {
                                self.chunk.emit2(
                                    op::INVOKE,
                                    name_idx as u32,
                                    args.len() as u32,
                                    expr.line,
                                );
                            }
                            return Ok(());
                        }
                    }
                }

                if let ExpressionKind::MemberAccess {
                    base: member_base,
                    member,
                } = &base.kind
                {
                    let has_spread = args
                        .iter()
                        .any(|arg| matches!(arg.value.kind, ExpressionKind::Spread(_)));
                    self.compile_expression(member_base)?;
                    let name_idx = self
                        .chunk
                        .add_constant(Constant::String(BoxString::new(member.as_str())));
                    if has_spread {
                        for arg in args {
                            match &arg.value.kind {
                                ExpressionKind::Spread(inner) => {
                                    self.compile_expression(inner)?;
                                    let key_idx = self
                                        .chunk
                                        .add_constant(Constant::String(BoxString::new("")));
                                    self.chunk.emit1(op::CONSTANT, key_idx as u32, expr.line);
                                    let marker_idx =
                                        self.chunk.add_constant(Constant::Boolean(true));
                                    self.chunk.emit1(op::CONSTANT, marker_idx, expr.line);
                                }
                                _ => {
                                    self.compile_expression(&arg.value)?;
                                    let key_idx = self.chunk.add_constant(Constant::String(
                                        BoxString::new(arg.name.as_deref().unwrap_or("")),
                                    ));
                                    self.chunk.emit1(op::CONSTANT, key_idx as u32, expr.line);
                                    let marker_idx =
                                        self.chunk.add_constant(Constant::Boolean(false));
                                    self.chunk.emit1(op::CONSTANT, marker_idx, expr.line);
                                }
                            }
                        }
                        self.chunk.emit3(
                            op::INVOKE_NAMED_SPREAD,
                            name_idx as u32,
                            args.len() as u32,
                            0,
                            expr.line,
                        );
                    } else {
                        for arg in args {
                            self.compile_expression(&arg.value)?;
                        }
                        if has_named {
                            let names_idx =
                                self.chunk.add_constant(Constant::StringArray(arg_names));
                            self.chunk.emit3(
                                op::INVOKE_NAMED,
                                name_idx as u32,
                                args.len() as u32,
                                names_idx as u32,
                                expr.line,
                            );
                        } else {
                            self.chunk.emit2(
                                op::INVOKE,
                                name_idx as u32,
                                args.len() as u32,
                                expr.line,
                            );
                        }
                    }
                    return Ok(());
                }

                self.compile_expression(base)?;
                let has_spread = args
                    .iter()
                    .any(|arg| matches!(arg.value.kind, ExpressionKind::Spread(_)));
                if has_spread && has_named {
                    for arg in args {
                        match &arg.value.kind {
                            ExpressionKind::Spread(inner) => {
                                self.compile_expression(inner)?;
                                let key_idx = self.chunk.add_constant(Constant::String(
                                    BoxString::new(arg.name.as_deref().unwrap_or("")),
                                ));
                                self.chunk.emit1(op::CONSTANT, key_idx as u32, expr.line);
                                let marker_idx = self.chunk.add_constant(Constant::Boolean(true));
                                self.chunk.emit1(op::CONSTANT, marker_idx, expr.line);
                            }
                            _ => {
                                self.compile_expression(&arg.value)?;
                                let key_idx = self.chunk.add_constant(Constant::String(
                                    BoxString::new(arg.name.as_deref().unwrap_or("")),
                                ));
                                self.chunk.emit1(op::CONSTANT, key_idx as u32, expr.line);
                                let marker_idx = self.chunk.add_constant(Constant::Boolean(false));
                                self.chunk.emit1(op::CONSTANT, marker_idx, expr.line);
                            }
                        }
                    }
                    self.chunk
                        .emit1(op::CALL_NAMED_SPREAD, args.len() as u32, expr.line);
                } else if has_spread {
                    for arg in args {
                        match &arg.value.kind {
                            ExpressionKind::Spread(inner) => {
                                self.compile_expression(inner)?;
                                let marker_idx = self.chunk.add_constant(Constant::Boolean(true));
                                self.chunk.emit1(op::CONSTANT, marker_idx, expr.line);
                            }
                            _ => {
                                self.compile_expression(&arg.value)?;
                                let marker_idx = self.chunk.add_constant(Constant::Boolean(false));
                                self.chunk.emit1(op::CONSTANT, marker_idx, expr.line);
                            }
                        }
                    }
                    self.chunk
                        .emit1(op::CALL_SPREAD, args.len() as u32, expr.line);
                } else if has_named {
                    for arg in args {
                        self.compile_expression(&arg.value)?;
                    }
                    let names_idx = self.chunk.add_constant(Constant::StringArray(arg_names));
                    self.chunk.emit2(
                        op::CALL_NAMED,
                        args.len() as u32,
                        names_idx as u32,
                        expr.line,
                    );
                } else {
                    for arg in args {
                        self.compile_expression(&arg.value)?;
                    }
                    self.chunk.emit1(op::CALL, args.len() as u32, expr.line);
                }
                Ok(())
            }
            ExpressionKind::ArrayAccess { base, index } => {
                self.compile_index_base(base)?;
                self.compile_expression(index)?;
                // `arrayLen( q["col"] )` gets the whole column, as in BoxLang.
                let whole_column = self.column_array_arg.take_if(|arg| *arg == expr as *const Expression as usize).is_some();
                self.chunk.emit0(if whole_column { op::INDEX_COLUMN } else { op::INDEX }, expr.line);
                Ok(())
            }
            ExpressionKind::MemberAccess { base, member } => {
                self.compile_expression(base)?;
                let name_idx = self
                    .chunk
                    .add_constant(Constant::String(BoxString::new(member.as_str())));
                self.chunk.emit1(op::MEMBER, name_idx, expr.line);
                Ok(())
            }
            ExpressionKind::SafeMemberAccess { base, member } => {
                // `?.` guards its own base only: a bare undefined name is tolerated, but `s.nope?.x` and
                // `s?.nope.x` still raise the missing key error, as in BoxLang.
                if matches!(base.kind, ExpressionKind::Identifier(_)) {
                    self.compile_safe_chain(base)?;
                } else {
                    self.compile_expression(base)?;
                }
                let jmp_null_idx = self.chunk.code.len();
                self.chunk.emit1(op::JUMP_IF_NULL, 0, expr.line); // if null, leave null on stack and jump over member access
                let name_idx = self
                    .chunk
                    .add_constant(Constant::String(BoxString::new(member.as_str())));
                // `s?.nope` is null when `s` has no key `nope`.
                self.chunk.emit1(op::MEMBER_SAFE, name_idx, expr.line);
                let end_target = self.chunk.code.len();
                self.chunk.code[jmp_null_idx] =
                    op::JUMP_IF_NULL as u32 | (((end_target - jmp_null_idx - 1) as u32) << 8);
                Ok(())
            }
            ExpressionKind::Prefix { operator, target } => {
                match target {
                    crate::ast::AssignmentTarget::Identifier(name) => {
                        self.compile_expression(&Expression::new(
                            ExpressionKind::Identifier(name.clone()),
                            expr.line,
                        ))?;
                        if operator == "++" {
                            self.chunk.emit0(op::INC, expr.line);
                        } else {
                            self.chunk.emit0(op::DEC, expr.line);
                        }
                        if let Some(slot) = self.resolve_local(&name) {
                            self.chunk.emit1(op::SET_LOCAL, slot as u32, expr.line);
                        } else if self.is_class || self.is_function {
                            let idx = self
                                .chunk
                                .add_constant(Constant::String(BoxString::new(name.as_str())));
                            self.chunk.emit1(op::SET_PRIVATE, idx as u32, expr.line);
                        } else {
                            let idx = self
                                .chunk
                                .add_constant(Constant::String(BoxString::new(name.as_str())));
                            self.chunk.emit1(op::SET_GLOBAL, idx as u32, expr.line);
                        }
                    }
                    crate::ast::AssignmentTarget::Member { base, member } => {
                        self.compile_expression(base)?;
                        self.chunk.emit0(op::DUP, expr.line);
                        let name_idx = self
                            .chunk
                            .add_constant(Constant::String(BoxString::new(member.as_str())));
                        self.chunk.emit1(op::MEMBER, name_idx, expr.line);
                        if operator == "++" {
                            self.chunk.emit0(op::INC, expr.line);
                        } else {
                            self.chunk.emit0(op::DEC, expr.line);
                        }
                        self.chunk.emit1(op::SET_MEMBER, name_idx as u32, expr.line);
                    }
                    crate::ast::AssignmentTarget::Index { base, index } => {
                        self.compile_index_update(base, index, operator, false, expr.line)?;
                    }
                }
                Ok(())
            }
            ExpressionKind::Postfix { base, operator } => {
                match &base.kind {
                    ExpressionKind::Identifier(name) => {
                        self.compile_expression(base)?;
                        self.chunk.emit0(op::DUP, expr.line);
                        if operator == "++" {
                            self.chunk.emit0(op::INC, expr.line);
                        } else {
                            self.chunk.emit0(op::DEC, expr.line);
                        }
                        if let Some(slot) = self.resolve_local(&name) {
                            self.chunk.emit1(op::SET_LOCAL, slot as u32, expr.line);
                        } else if self.is_class || self.is_function {
                            let idx = self
                                .chunk
                                .add_constant(Constant::String(BoxString::new(name.as_str())));
                            self.chunk.emit1(op::SET_PRIVATE, idx as u32, expr.line);
                        } else {
                            let idx = self
                                .chunk
                                .add_constant(Constant::String(BoxString::new(name.as_str())));
                            self.chunk.emit1(op::SET_GLOBAL, idx as u32, expr.line);
                        }
                        self.chunk.emit0(op::POP, expr.line as u32);
                    }
                    ExpressionKind::MemberAccess {
                        base: member_base,
                        member,
                    } => {
                        self.compile_expression(member_base)?;
                        self.chunk.emit0(op::DUP, expr.line);
                        let name_idx = self
                            .chunk
                            .add_constant(Constant::String(BoxString::new(member.as_str())));
                        self.chunk.emit1(op::MEMBER, name_idx, expr.line);
                        self.chunk.emit0(op::SWAP, expr.line);
                        self.chunk.emit0(op::OVER, expr.line);
                        if operator == "++" {
                            self.chunk.emit0(op::INC, expr.line);
                        } else {
                            self.chunk.emit0(op::DEC, expr.line);
                        }
                        self.chunk.emit1(op::SET_MEMBER, name_idx as u32, expr.line);
                        self.chunk.emit0(op::POP, expr.line as u32);
                    }
                    ExpressionKind::ArrayAccess { base, index } => {
                        self.compile_index_update(base, index, operator, true, expr.line)?;
                    }
                    _ => bail!("Invalid postfix target"),
                }
                Ok(())
            }
        }
    }

    /// Compiles the base of an index access, `base[ index ]`.
    ///
    /// `q.col[ n ]` and `q[ "col" ][ n ]` need the column of a query, where a plain `q.col` reads
    /// the current row's cell. The base is therefore compiled with `MEMBER_REF` / `INDEX_REF`,
    /// which behave exactly like `MEMBER` / `INDEX` on everything that is not a query. Only a
    /// dotted member and a string literal key qualify, so `grid[ i ][ j ]` stays on the plain ops.
    /// Compiles the base of a plain assignment (`a.b.c = 1`, `a["b"]["c"] = 1`). A key on the way that the struct does
    /// not have is created as an empty struct, as BoxLang does; compound assignments (`a.b.c += 1`) do not use this.
    fn compile_assignment_base(&mut self, base: &Expression) -> Result<()> {
        match &base.kind {
            // `this.a.b = 1` with no `this.a` creates `this.a` as an empty struct, as BoxLang does. The
            // generic vivify step writes the `variables` scope of an instance, so `this` has its own steps.
            ExpressionKind::MemberAccess { base: inner, member }
                if matches!(&inner.kind, ExpressionKind::Identifier(name) if name.eq_ignore_ascii_case("this")) =>
            {
                let name_idx = self.chunk.add_constant(Constant::String(BoxString::new(member.as_str()))) as u32;
                self.compile_expression(inner)?;
                self.chunk.emit0(op::DUP, base.line);
                self.chunk.emit1(op::MEMBER_SAFE, name_idx, base.line);
                let if_null = self.chunk.code.len();
                self.chunk.emit1(op::JUMP_IF_NULL, 0, base.line);
                // Set: drop `this`, keep the value.
                self.chunk.emit0(op::SWAP, base.line);
                self.chunk.emit0(op::POP, base.line);
                let skip = self.chunk.code.len();
                self.chunk.emit1(op::JUMP, 0, base.line);
                // Not set: drop the null, store an empty struct in `this.a`, keep it.
                let create = self.chunk.code.len();
                self.chunk.code[if_null] = op::JUMP_IF_NULL as u32 | (((create - if_null - 1) as u32) << 8);
                self.chunk.emit0(op::POP, base.line);
                self.compile_expression(&Expression::new(ExpressionKind::Literal(Literal::Struct(Vec::new())), base.line))?;
                self.chunk.emit1(op::SET_MEMBER, name_idx, base.line);
                let end = self.chunk.code.len();
                self.chunk.code[skip] = op::JUMP as u32 | (((end - skip - 1) as u32) << 8);
                Ok(())
            }
            ExpressionKind::MemberAccess { base: inner, member } => {
                self.compile_assignment_base(inner)?;
                let name_idx = self.chunk.add_constant(Constant::String(BoxString::new(member.as_str())));
                self.chunk.emit1(op::VIVIFY_MEMBER, name_idx, base.line);
                Ok(())
            }
            ExpressionKind::ArrayAccess { base: inner, index } if matches!(&index.kind, ExpressionKind::Literal(Literal::String(_))) => {
                self.compile_assignment_base(inner)?;
                self.compile_expression(index)?;
                self.chunk.emit0(op::VIVIFY_INDEX, base.line);
                Ok(())
            }
            // `a.b = 1` with no `a` creates `a` as an empty struct, as BoxLang does.
            ExpressionKind::Identifier(name) if self.vivifies_root(name) => {
                let name_idx = self.chunk.add_constant(Constant::String(BoxString::new(name.as_str()))) as u32;
                let in_function = self.is_class || self.is_function;
                self.chunk.emit1(if in_function { op::GET_PRIVATE_SAFE } else { op::GET_GLOBAL }, name_idx, base.line);
                let if_null = self.chunk.code.len();
                self.chunk.emit1(op::JUMP_IF_NULL, 0, base.line);
                let skip = self.chunk.code.len();
                self.chunk.emit1(op::JUMP, 0, base.line);
                let create = self.chunk.code.len();
                self.chunk.code[if_null] = op::JUMP_IF_NULL as u32 | (((create - if_null - 1) as u32) << 8);
                self.chunk.emit0(op::POP, base.line);
                self.compile_expression(&Expression::new(ExpressionKind::Literal(Literal::Struct(Vec::new())), base.line))?;
                self.chunk.emit1(if in_function { op::SET_PRIVATE } else { op::SET_GLOBAL }, name_idx, base.line);
                let end = self.chunk.code.len();
                self.chunk.code[skip] = op::JUMP as u32 | (((end - skip - 1) as u32) << 8);
                Ok(())
            }
            _ => self.compile_expression(base),
        }
    }

    /// The base of `base[ index ] = value`. A plain variable that is not set is created as a struct only
    /// for a string key (`a[ "b" ] = 1`); `a[ 2 ] = 1` on a null `a` keeps raising `Invalid indexed assignment`.
    fn compile_index_assignment_base(&mut self, base: &Expression, index: &Expression) -> Result<()> {
        if matches!(&base.kind, ExpressionKind::Identifier(_)) && !matches!(&index.kind, ExpressionKind::Literal(Literal::String(_))) {
            return self.compile_expression(base);
        }
        self.compile_assignment_base(base)
    }

    /// Whether the name at the root of an assignment target (`name.key = 1`) is created when it is not set:
    /// a plain variable, not a local slot, `this`, `variables`, `static` or an import.
    fn vivifies_root(&self, name: &str) -> bool {
        let lower = name.to_lowercase();
        !matches!(lower.as_str(), "this" | "variables" | "static")
            && self.resolve_local(name).is_none()
            && !self.imports.contains_key(&lower)
    }

    fn compile_index_base(&mut self, base: &Expression) -> Result<()> {
        match &base.kind {
            ExpressionKind::MemberAccess { base: inner, member } => {
                self.compile_expression(inner)?;
                let name_idx = self
                    .chunk
                    .add_constant(Constant::String(BoxString::new(member.as_str())));
                self.chunk.emit1(op::MEMBER_REF, name_idx, base.line);
                Ok(())
            }
            ExpressionKind::ArrayAccess { base: inner, index }
                if matches!(&index.kind, ExpressionKind::Literal(Literal::String(_))) =>
            {
                self.compile_expression(inner)?;
                self.compile_expression(index)?;
                self.chunk.emit0(op::INDEX_REF, base.line);
                Ok(())
            }
            _ => self.compile_expression(base),
        }
    }

    /// Keep both lvalue operands for SET_INDEX; neither expression is re-evaluated.
    fn compile_index_update(&mut self, base: &Expression, index: &Expression, operator: &str, postfix: bool, line: u32) -> Result<()> {
        self.compile_index_base(base)?;
        self.compile_expression(index)?;
        self.chunk.emit0(op::OVER, line);
        self.chunk.emit0(op::OVER, line);
        self.chunk.emit0(op::INDEX, line);
        if postfix { self.chunk.emit1(op::DUP_TOP_UNDER, 2, line); }
        self.chunk.emit0(if operator == "++" { op::INC } else { op::DEC }, line);
        self.chunk.emit0(op::SET_INDEX, line);
        if postfix { self.chunk.emit0(op::POP, line); }
        Ok(())
    }

    fn compile_string_part(&mut self, part: &StringPart) -> Result<()> {
        match part {
            StringPart::Text(t) => {
                let idx = self
                    .chunk
                    .add_constant(Constant::String(BoxString::new(t.as_str())));
                self.chunk
                    .emit1(op::CONSTANT, idx as u32, self.current_line);
                Ok(())
            }
            StringPart::Expression(expr) => self.compile_expression(expr),
        }
    }

    fn method_signature(name: &str, result: Option<&str>, params: &[crate::ast::FunctionParam], flags: &AstFunctionModifiers, is_abstract: bool, kind: FunctionKind) -> matchbox_vm::types::MethodSignature {
        // BoxLang gives `@parameter.name` to the parameter for a declared function only, not for a function literal.
        let (annotations, parameter_annotations) = if matches!(kind, FunctionKind::Closure | FunctionKind::Lambda) {
            (class_metadata::declared_annotations(&flags.annotations).collect(), class_metadata::parameter_annotations(params))
        } else {
            class_metadata::function_annotations(&flags.annotations, params)
        };
        matchbox_vm::types::MethodSignature {
            name: name.to_ascii_lowercase(), result: result.unwrap_or("any").to_ascii_lowercase(),
            parameters: params.iter().map(|p| (p.name.clone(), p.type_name.as_deref().unwrap_or("any").to_owned(), p.required)).collect(),
            public_instance: !flags.is_static && !flags.access.as_deref().is_some_and(|a| a.eq_ignore_ascii_case("private")), is_abstract,
            declared_result: flags.return_type.clone(),
            annotations,
            parameter_annotations,
            defaults: params.iter().map(|p| p.default_value.as_ref().and_then(|value| match &value.kind {
                ExpressionKind::Literal(Literal::String(parts)) if parts.iter().all(|part| matches!(part, StringPart::Text(_))) => {
                    Some(parts.iter().map(|part| if let StringPart::Text(text) = part { text.as_str() } else { "" }).collect())
                }
                ExpressionKind::Literal(Literal::Number(number)) => Some(if number.fract() == 0.0 { format!("{}", *number as i64) } else { number.to_string() }),
                ExpressionKind::Literal(Literal::Boolean(flag)) => Some(flag.to_string()),
                _ => None,
            })).collect(),
        }
    }

    /// Compiles `expr` so that reading through struct keys is tolerant, as it is in BoxLang inside `?:` and `isNull()`:
    /// a key the struct does not have, an index past the end and a null on the way all give null instead of an error.
    /// Anything that is not a member or index access is compiled as usual.
    fn compile_safe_chain(&mut self, expr: &Expression) -> Result<()> {
        match &expr.kind {
            ExpressionKind::MemberAccess { base, member } | ExpressionKind::SafeMemberAccess { base, member } => {
                self.compile_safe_chain(base)?;
                let jump_if_null = self.chunk.code.len();
                self.chunk.emit1(op::JUMP_IF_NULL, 0, expr.line);
                let name_idx = self.chunk.add_constant(Constant::String(BoxString::new(member.as_str())));
                self.chunk.emit1(op::MEMBER_SAFE, name_idx, expr.line);
                let end = self.chunk.code.len();
                self.chunk.code[jump_if_null] = op::JUMP_IF_NULL as u32 | (((end - jump_if_null - 1) as u32) << 8);
                Ok(())
            }
            ExpressionKind::ArrayAccess { base, index } => {
                self.compile_safe_chain(base)?;
                let jump_if_null = self.chunk.code.len();
                self.chunk.emit1(op::JUMP_IF_NULL, 0, expr.line);
                self.compile_expression(index)?;
                self.chunk.emit0(op::SAFE_INDEX, expr.line);
                let end = self.chunk.code.len();
                self.chunk.code[jump_if_null] = op::JUMP_IF_NULL as u32 | (((end - jump_if_null - 1) as u32) << 8);
                Ok(())
            }
            ExpressionKind::Identifier(_) => {
                self.safe_read = true;
                let result = self.compile_expression(expr);
                self.safe_read = false;
                result
            }
            _ => self.compile_expression(expr),
        }
    }

    fn compile_function(
        &mut self,
        name: &str,
        params: &[crate::ast::FunctionParam],
        body: &crate::ast::FunctionBody,
        modifiers: AstFunctionModifiers,
        kind: FunctionKind,
    ) -> Result<BxCompiledFunction> {
        let mut sub_compiler = self.child_compiler(self.chunk.new_sub_chunk());
        // Source text lives only in the root chunk to avoid N copies per file.
        // The VM falls back to disk when chunk.source is empty.
        sub_compiler.scope_depth = 1;
        sub_compiler.is_function = true;
        sub_compiler.is_component_body = matches!(body, FunctionBody::Component(_));
        sub_compiler.is_class = self.is_class;
        sub_compiler.imports = self.imports.clone();
        sub_compiler.runtime_module_classes = self.runtime_module_classes;
        sub_compiler.source_dir = self.source_dir.clone();
        sub_compiler.class_methods = self.class_methods.clone();
        sub_compiler.current_line = self.current_line;
        sub_compiler.class_has_init_map = self.class_has_init_map.clone();
        sub_compiler.static_function_kind = modifiers.is_static.then_some(kind);

        let mut min_arity = 0;
        for (i, param) in params.iter().enumerate() {
            if param.required {
                min_arity = (i + 1) as u32;
            }
            sub_compiler.locals.push(Local {
                name: param.name.to_lowercase(),
                depth: 1,
            });
        }

        // Emit default value logic at the beginning of the function
        for (i, param) in params.iter().enumerate() {
            if let Some(default_expr) = &param.default_value {
                sub_compiler
                    .chunk
                    .emit1(op::GET_LOCAL, i as u32, self.current_line);
                let null_idx = sub_compiler.chunk.add_constant(Constant::Null);
                sub_compiler
                    .chunk
                    .emit1(op::CONSTANT, null_idx, self.current_line);
                sub_compiler.chunk.emit0(op::EQUAL, self.current_line);

                let jump_idx = sub_compiler.chunk.code.len();
                sub_compiler
                    .chunk
                    .emit1(op::JUMP_IF_FALSE, 0, self.current_line);

                // True branch: value IS null
                sub_compiler.chunk.emit0(op::POP, self.current_line); // pop true
                sub_compiler.compile_expression(default_expr)?;
                sub_compiler
                    .chunk
                    .emit1(op::SET_LOCAL, i as u32, self.current_line);
                sub_compiler.chunk.emit0(op::POP, self.current_line); // pop set value

                let end_jump_idx = sub_compiler.chunk.code.len();
                sub_compiler.chunk.emit1(op::JUMP, 0, self.current_line);

                // False target: value IS NOT null
                let false_target = sub_compiler.chunk.code.len();
                let offset = false_target - jump_idx - 1;
                sub_compiler.chunk.code[jump_idx] =
                    op::JUMP_IF_FALSE as u32 | ((offset as u32) << 8);
                sub_compiler.chunk.emit0(op::POP, self.current_line); // pop false

                let end_target = sub_compiler.chunk.code.len();
                let end_offset = end_target - end_jump_idx - 1;
                sub_compiler.chunk.code[end_jump_idx] =
                    op::JUMP as u32 | ((end_offset as u32) << 8);
            }
        }

        // BoxLang: a `required` parameter without a default must be passed.
        if kind != FunctionKind::ComponentBody {
            for param in params.iter().filter(|p| p.required && p.default_value.is_none()) {
                // Build the guard directly: compiler-generated parameter names need not
                // be source identifiers, and diagnostic text is a literal, not source.
                let line = self.current_line;
                let expr = |kind| Expression::new(kind, line);
                let ident = |name: &str| expr(ExpressionKind::Identifier(name.into()));
                let text = |s: &str| expr(ExpressionKind::Literal(Literal::String(vec![StringPart::Text(s.into())])));
                let message = format!("Required argument [{}] is missing for function [{}]", param.name, name);
                let failure = expr(ExpressionKind::Literal(Literal::Struct(vec![
                    (text("type"), text("Application")), (text("message"), text(&message)),
                ])));
                sub_compiler.compile_statement(&Statement::new(StatementKind::If {
                    condition: expr(ExpressionKind::FunctionCall { base: Box::new(ident("isNull")),
                        args: vec![crate::ast::Argument { name: None, value: ident(&param.name) }] }),
                    then_branch: vec![Statement::new(StatementKind::Throw(Some(failure)), line)],
                    else_branch: None,
                }, line), false)?;
            }
        }

        // The VM supplies the complete arguments scope; defaults update declared entries.
        sub_compiler.locals.push(Local {
            name: "arguments".to_string(),
            depth: 1,
        });
        let args_local_idx = params.len() as u32;
        for (i, param) in params.iter().enumerate() {
            let key_idx = sub_compiler.chunk.add_constant(Constant::String(BoxString::new(&param.name)));
            sub_compiler.chunk.emit1(op::GET_LOCAL, args_local_idx, self.current_line);
            sub_compiler.chunk.emit1(op::GET_LOCAL, i as u32, self.current_line);
            sub_compiler.chunk.emit1(op::SET_MEMBER, key_idx, self.current_line);
            sub_compiler.chunk.emit0(op::POP, self.current_line);
        }

        if kind != FunctionKind::ComponentBody {
            // Declarations are advisory JIT inputs, never permission for unchecked
            // casts. The interpreter keeps its existing dynamic parameter behavior.
            let hints: Vec<String> = params.iter().map(|p| p.type_name.as_deref().unwrap_or("").to_ascii_lowercase()).collect();
            let hint_index = if hints.iter().any(|hint| !hint.is_empty() && hint != "any") {
                sub_compiler.chunk.add_constant(Constant::StringArray(hints)) + 1
            } else { 0 };
            sub_compiler.chunk.emit1(op::FUNCTION_ENTER, hint_index, self.current_line);
        }
        match body {
            FunctionBody::Block(stmts) | FunctionBody::Component(stmts) => {
                sub_compiler.hoist_function_declarations(stmts)?;
                for stmt in stmts {
                    sub_compiler.compile_statement(stmt, false)?;
                }
                let null_idx = sub_compiler.chunk.add_constant(Constant::Null);
                sub_compiler
                    .chunk
                    .emit1(op::CONSTANT, null_idx, sub_compiler.current_line);
                sub_compiler
                    .chunk
                    .emit0(op::RETURN, sub_compiler.current_line);
            }
            FunctionBody::Expression(expr) => {
                sub_compiler.compile_expression(expr)?;
                sub_compiler
                    .chunk
                    .emit0(op::RETURN, sub_compiler.current_line);
            }
            FunctionBody::Abstract if modifiers.is_abstract => {} // Metadata only; never installed as a callable.
            FunctionBody::Abstract => {
                bail!("Cannot compile an abstract function body");
            }
        }

        // Keep declaration metadata on the callable itself, including closures/lambdas
        // that do not belong to a class. Do not evaluate parameter defaults to inspect it.
        if !matches!(kind, FunctionKind::ComponentBody | FunctionKind::StaticInitializer) {
            sub_compiler.chunk.add_constant(Constant::MethodSignatures(vec![Self::method_signature(name, None, params, &modifiers, modifiers.is_abstract, kind)]));
        }
        Ok(BxCompiledFunction {
            name: name.to_string(),
            bif: None,
            builtin: false,
            kind,
            arity: (params.len() + 1) as u32, // +1 for the implicit `arguments` local
            min_arity,
            params: params.iter().map(|p| p.name.to_lowercase()).collect(),
            modifiers: VmFunctionModifiers {
                interception_point: false,
                access: modifiers.access,
                is_static: modifiers.is_static,
                is_abstract: modifiers.is_abstract,
                is_final: modifiers.is_final,
            },
            captured_receiver: None,
            captured_scopes: Vec::new(),
            chunk: sub_compiler.chunk,
        })
    }

    fn compile_body_result(&mut self, kind: u32, value: Option<&Expression>, line: u32) -> Result<()> {
        let callback = self.chunk.add_constant(Constant::String(BoxString::new("__mb_body_result")));
        self.chunk.emit1(op::GET_GLOBAL, callback, line);
        let kind = self.chunk.add_constant(Constant::Number(kind as f64));
        self.chunk.emit1(op::CONSTANT, kind, line);
        if let Some(value) = value { self.compile_expression(value)?; }
        else { let null = self.chunk.add_constant(Constant::Null); self.chunk.emit1(op::CONSTANT, null, line); }
        self.chunk.emit1(op::CALL, 2, line);
        Ok(())
    }

    fn compile_component(&mut self, name: &str, attributes: &[(Expression, Expression)], body: Option<&[Statement]>, line: u32) -> Result<()> {
        let callback = self.chunk.add_constant(Constant::String(BoxString::new("__mb_component")));
        self.chunk.emit1(op::GET_GLOBAL, callback, line);
        let name = self.chunk.add_constant(Constant::String(BoxString::new(name)));
        self.chunk.emit1(op::CONSTANT, name, line);
        self.compile_expression(&Expression::new(ExpressionKind::Literal(Literal::Struct(attributes.to_vec())), line))?;
        if let Some(body) = body {
            let function = self.compile_function(&format!("component@{line}@{}", self.chunk.code.len()), &[], &FunctionBody::Component(body.to_vec()), AstFunctionModifiers::default(), FunctionKind::ComponentBody)?;
            let function = self.chunk.add_constant(Constant::CompiledFunction(function));
            self.chunk.emit1(op::CONSTANT, function, line);
        } else {
            let null = self.chunk.add_constant(Constant::Null);
            self.chunk.emit1(op::CONSTANT, null, line);
        }
        self.chunk.emit1(op::CALL, 3, line);
        self.chunk.emit0(op::DUP, line);
        let early = self.chunk.add_constant(Constant::String(BoxString::new("isEarlyExit")));
        self.chunk.emit2(op::INVOKE, early, 0, line);
        let skip = self.chunk.code.len();
        self.chunk.emit1(op::JUMP_IF_FALSE, 0, line);
        self.chunk.emit0(op::POP, line);
        if !self.is_component_body {
            let value = self.chunk.add_constant(Constant::String(BoxString::new("returnValue")));
            self.chunk.emit1(op::MEMBER, value, line);
        }
        self.chunk.emit0(op::RETURN, line);
        let target = self.chunk.code.len();
        self.chunk.code[skip] = op::JUMP_IF_FALSE as u32 | (((target - skip - 1) as u32) << 8);
        self.chunk.emit0(op::POP, line);
        self.chunk.emit0(op::POP, line);
        Ok(())
    }

    fn resolve_local(&self, name: &str) -> Option<usize> {
        let lower_name = name.to_lowercase();
        for (i, local) in self.locals.iter().enumerate().rev() {
            if local.name == lower_name {
                return Some(i);
            }
        }
        None
    }

    /// Leaves the parent of a missing param on the stack, creating only missing structs.
    fn compile_param_parent(&mut self, root: Expression, parts: &[&str], line: u32) -> Result<()> {
        self.compile_safe_chain(&root)?;
        for (index, part) in parts.iter().enumerate() {
            let key = self.chunk.add_constant(Constant::String(BoxString::new(part)));
            if index == 0 && matches!(part.to_ascii_lowercase().as_str(), "variables" | "this" | "static" | "arguments" | "local") { continue; }
            if index > 0 {
                self.chunk.emit0(op::DUP, line);
                self.chunk.emit1(op::MEMBER_SAFE, key, line);
            }
            let missing = self.chunk.code.len();
            self.chunk.emit1(op::JUMP_IF_NULL, 0, line);
            if index > 0 { self.chunk.emit0(op::SWAP, line); self.chunk.emit0(op::POP, line); }
            let done = self.chunk.code.len();
            self.chunk.emit1(op::JUMP, 0, line);
            self.chunk.code[missing] |= ((self.chunk.code.len() - missing - 1) as u32) << 8;
            self.chunk.emit0(op::POP, line);
            if index == 0 {
                self.compile_expression(&Expression::new(ExpressionKind::Assignment {
                    target: crate::ast::AssignmentTarget::Identifier((*part).to_owned()),
                    value: Box::new(Expression::new(ExpressionKind::Literal(Literal::Struct(vec![])), line)),
                }, line))?;
            } else {
                self.chunk.emit1(op::STRUCT, 0, line);
                self.chunk.emit1(op::SET_MEMBER, key, line);
            }
            self.chunk.code[done] |= ((self.chunk.code.len() - done - 1) as u32) << 8;
        }
        Ok(())
    }

    /// Evaluates the class name before its arguments, then constructs through the VM resolver.
    fn compile_runtime_constructor(&mut self, class: RuntimeClass, args: &[Argument], line: u32) -> Result<()> {
        let callback = self.chunk.add_constant(Constant::String(BoxString::new("__mb_construct_box_class")));
        self.chunk.emit1(op::GET_GLOBAL, callback, line);
        match class {
            RuntimeClass::Named(name) => self.compile_expression(name)?,
            RuntimeClass::Global(global) => self.emit_global(global, line),
        }
        let mut names = Vec::with_capacity(args.len());
        for arg in args {
            if matches!(arg.value.kind, ExpressionKind::Spread(_)) { bail!("Runtime class constructor spread arguments are not yet supported"); }
            self.compile_expression(&arg.value)?;
            names.push(arg.name.clone().unwrap_or_default());
        }
        self.chunk.emit1(op::ARRAY, args.len() as u32, line);
        let names = self.chunk.add_constant(Constant::StringArray(names));
        self.chunk.emit1(op::CONSTANT, names, line);
        self.chunk.emit1(op::CALL, 3, line);
        Ok(())
    }

    /// `super.method( args )`: run the parent's `method` with `this` bound to the current instance.
    fn compile_super_call(&mut self, method: &str, args: &[Argument], line: u32) -> Result<()> {
        let Some(class_name) = self.class_name.clone() else {
            bail!("'super' can only be used inside a class method");
        };
        let named = args.iter().any(|arg| arg.name.is_some());
        let helper = if named { "__supercallnamed" } else { "__supercall" };
        self.compile_expression(&Expression::new(ExpressionKind::Identifier(helper.into()), line))?;
        let this_idx = self.chunk.add_constant(Constant::String(BoxString::new("this")));
        self.chunk.emit1(op::GET_PRIVATE, this_idx as u32, line);
        let class_idx = self.chunk.add_constant(Constant::String(BoxString::new(class_name.as_str())));
        self.chunk.emit1(op::CONSTANT, class_idx as u32, line);
        let method_idx = self.chunk.add_constant(Constant::String(BoxString::new(method)));
        self.chunk.emit1(op::CONSTANT, method_idx as u32, line);
        if named {
            let names = args.iter().map(|a| a.name.clone().unwrap_or_default()).collect();
            let index = self.chunk.add_constant(Constant::StringArray(names));
            self.chunk.emit1(op::CONSTANT, index, line);
        }
        for arg in args {
            self.compile_expression(&arg.value)?;
        }
        self.chunk.emit1(op::CALL, (args.len() + 3 + usize::from(named)) as u32, line);
        Ok(())
    }

    /// Whether `class_name` or one of its ancestors defines `init()`, as far as the compiler can see.
    /// Records in `class_has_init_map` the classes declared in `ast` that have an `init`
    /// method, their own or inherited.
    ///
    /// Functions are hoisted and compiled before the class declarations of the same script, so
    /// without this a `new Name()` inside a function would not know that `Name` has a
    /// constructor and would skip it. A parent declared in the same script is looked up in
    /// `ast`; any other parent is resolved with [`Self::class_chain_has_init`]. Classes without
    /// an `init` are left out, so the map entry written when the class compiles still decides.
    ///
    /// # Arguments
    /// * `self` - The compiler whose `class_has_init_map` is filled.
    /// * `ast` - The statements of the script being compiled.
    fn predeclare_class_inits(&mut self, ast: &[Statement]) {
        let mut classes: HashMap<String, (bool, Option<String>)> = HashMap::new();
        for stmt in ast {
            if let StatementKind::ClassDecl { name, extends, members, .. } = &stmt.kind {
                let own_init = members.iter().any(|member| {
                    matches!(member, ClassMember::Statement(Statement { kind: StatementKind::FunctionDecl { name, .. }, .. })
                        if name.eq_ignore_ascii_case("init"))
                });
                classes.insert(name.to_lowercase(), (own_init, extends.clone()));
            }
        }
        let names: Vec<String> = classes.keys().cloned().collect();
        for name in names {
            let mut current = name.clone();
            let mut has_init = false;
            for _ in 0..32 {
                let Some((own_init, extends)) = classes.get(&current.to_lowercase()).cloned() else {
                    // A parent declared outside this script.
                    has_init = self.class_chain_has_init(&current, 0);
                    break;
                };
                if own_init {
                    has_init = true;
                    break;
                }
                match extends {
                    Some(parent) => current = parent,
                    None => break,
                }
            }
            if has_init {
                self.class_has_init_map.insert(name, true);
            }
        }
    }

    fn class_chain_has_init(&mut self, class_name: &str, depth: usize) -> bool {
        if depth > 32 {
            return false;
        }
        if self
            .class_has_init_map
            .get(&class_name.to_lowercase())
            .copied()
            .unwrap_or(false)
        {
            return true;
        }
        let Ok(Some(class)) = self.find_class_constant(class_name) else {
            return false;
        };
        class.methods.iter().any(|(n, _)| n.eq_ignore_ascii_case("init"))
            || class
                .extends
                .as_deref()
                .is_some_and(|parent| self.class_chain_has_init(parent, depth + 1))
    }

    /// Whether a plain class name (no dots) is a class file BoxLang would find (next to the calling file, in the
    /// working folder, under a mapping or a class path of the `Application.bx`) and no class of that name is
    /// defined in the program itself. A class file that is still being compiled counts, also for its own code.
    ///
    /// # Errors
    /// Fails when a class of that name cannot be looked up.
    fn plain_class_file(&mut self, class_name: &str) -> Result<bool> {
        // Only a class file is a class: `new T()` never runs the script `T.bxs`.
        let file = self.find_source_file(class_name).ok().filter(|file| file.extension().is_some_and(|extension| extension == "bx"));
        let Some(file) = file else { return Ok(false) };
        let file = fs::canonicalize(&file).unwrap_or(file);
        if is_loading(&file) {
            return Ok(true);
        }
        if self.class_has_init_map.contains_key(&class_name.to_lowercase()) {
            return Ok(false);
        }
        Ok(self.find_class_constant(class_name)?.is_none_or(|class| is_finished_file(&file, &class)))
    }

    /// Finds a class by name in this chunk, loading a dotted name from its file if needed.
    ///
    /// # Arguments
    /// * `self` - The compiler whose chunk and cache are searched.
    /// * `class_name` - The class name, optionally dotted (a path to a class file).
    ///
    /// # Returns
    /// The shared class, if one is defined in this chunk or can be loaded from a file. A class file
    /// that fails to load is treated as not found.
    fn find_class_constant(&mut self, class_name: &str) -> Result<Option<Shared<BxClass>>> {
        let lower_name = class_name.to_lowercase();
        for constant in &self.chunk.constants {
            if let Constant::Class(class) = constant {
                if class.name.to_lowercase() == lower_name {
                    return Ok(Some(class.clone()));
                }
            }
        }

        if class_name.contains('.') {
            if let Ok(class_val) = self.load_class_from_path(class_name) {
                if let Constant::Class(class) = class_val {
                    return Ok(Some(class));
                }
            }
        }

        Ok(None)
    }

    fn literal_include_path(&self, expr: &Expression) -> Option<String> {
        match &expr.kind {
            ExpressionKind::Literal(Literal::String(parts)) if parts.len() == 1 => {
                if let StringPart::Text(text) = &parts[0] {
                    Some(text.clone())
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// The file being compiled, as it is on disk. A chunk named by a virtual key (a template packed into a native
    /// program, see [`crate::templates`]) is still compiled from the folder `source_dir` names.
    fn template_on_disk(&self) -> PathBuf {
        let name = Path::new(&self.chunk.filename).file_name().unwrap_or_default();
        self.source_dir.as_deref().map_or_else(|| PathBuf::from(&self.chunk.filename), |dir| dir.join(name))
    }

    /// Compiles a literal `include` into this chunk, resolved at build time by the one resolver
    /// ([`matchbox_vm::paths::resolve_include`]) with the mappings the program runs with.
    ///
    /// Returns `false` when the file is not a template (the JVM writes such a file to the output) or the build finds
    /// no file: the caller then emits the run time `include` call, which resolves the same path the same way and
    /// reports `Include file not found` when it still finds nothing.
    fn compile_include_file(&mut self, include_path: &str) -> Result<bool> {
        self.source_dependencies.store(true, Ordering::Relaxed);
        let mappings: Vec<matchbox_vm::paths::PathMapping> = self
            .mappings
            .iter()
            .map(|m| matchbox_vm::paths::PathMapping::new(&m.name, m.path.clone(), m.external))
            .collect();
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let template = self.template_on_disk();
        // A file the build cannot see (an `onMissingMapping` interceptor may know it) is the run time's to find.
        let Ok(target) = matchbox_vm::paths::resolve_include(&mappings, &cwd, Some(&template), include_path, &|_| false, &mut |_| None) else {
            return Ok(false);
        };
        if !target.is_template {
            return Ok(false);
        }
        let file_path = target.path;

        let source = fs::read_to_string(&file_path)?;
        let source_path = file_path.to_string_lossy().to_string();
        let source_path_text = source_path.clone();
        let ast = if file_path.extension().and_then(|s| s.to_str()) == Some("bxm") {
            parser::parse_bxm(&source, Some(&source_path))?
        } else {
            parser::parse(&source, Some(&source_path))?
        };

        let prev_source_dir = self.source_dir.clone();
        let prev_filename = self.chunk.filename.clone();
        let prev_line = self.current_line;
        self.source_dir = file_path.parent().map(|p| p.to_path_buf());
        self.chunk.filename = source_path;

        // BoxLang announces `preTemplateInvoke` and `postTemplateInvoke` around every template it runs.
        let line = self.current_line;
        let event = |phase: &str| {
            let literal = |text: &str| Expression::new(ExpressionKind::Literal(Literal::String(vec![crate::ast::StringPart::Text(text.to_string())])), line);
            Statement::new(
                StatementKind::Expression(Expression::new(
                    ExpressionKind::FunctionCall {
                        base: Box::new(Expression::new(ExpressionKind::Identifier("__bxTemplateEvent".into()), line)),
                        args: vec![literal(phase), literal(&source_path_text)]
                            .into_iter()
                            .map(|value| crate::ast::Argument { name: None, value })
                            .collect(),
                    },
                    line,
                )),
                line,
            )
        };
        let result = (|| {
            self.compile_statement(&event("pre"), false)?;
            for (i, stmt) in ast.iter().enumerate() {
                let is_last = i == ast.len() - 1;
                self.compile_statement(stmt, is_last)?;
            }
            self.compile_statement(&event("post"), false)?;
            Ok(())
        })();

        self.source_dir = prev_source_dir;
        self.chunk.filename = prev_filename;
        self.current_line = prev_line;
        result.map(|()| true)
    }

    fn compile_range(
        &mut self,
        expr: &Expression,
        left: &Expression,
        right: &Expression,
        left_exclusive: bool,
        right_exclusive: bool,
    ) {
        self.compile_expression(left).unwrap();
        self.compile_expression(right).unwrap();
        let left_excl_idx = self.chunk.add_constant(Constant::Boolean(left_exclusive));
        self.chunk.emit1(op::CONSTANT, left_excl_idx, expr.line);
        let right_excl_idx = self.chunk.add_constant(Constant::Boolean(right_exclusive));
        self.chunk.emit1(op::CONSTANT, right_excl_idx, expr.line);
        self.chunk.emit0(op::RANGE, expr.line);
    }

    fn compile_expression_as_statement(&mut self, expr: &Expression) -> Result<()> {
        match &expr.kind {
            ExpressionKind::Assignment { target, value } => {
                match target {
                    crate::ast::AssignmentTarget::Identifier(name) => {
                        let lower_name = name.to_lowercase();
                        if lower_name == "variables" {
                            bail!("Cannot assign to the 'variables' scope directly");
                        }
                        self.compile_expression(value)?;
                        if let Some(slot) = self.resolve_local(&name) {
                            self.chunk.emit1(op::SET_LOCAL_POP, slot as u32, expr.line);
                        } else if self.is_class || self.is_function {
                            let name_idx = self.chunk.add_constant(Constant::String(
                                BoxString::new(lower_name.as_str()),
                            ));
                            self.chunk
                                .emit1(op::SET_PRIVATE, name_idx as u32, expr.line);
                            self.chunk.emit0(op::POP, expr.line as u32);
                        } else {
                            let name_idx = self.chunk.add_constant(Constant::String(
                                BoxString::new(lower_name.as_str()),
                            ));
                            self.chunk
                                .emit1(op::SET_GLOBAL_POP, name_idx as u32, expr.line);
                        }
                    }
                    crate::ast::AssignmentTarget::Member { base, member } => {
                        self.compile_assignment_base(base)?;
                        self.compile_expression(value)?;
                        let name_idx = self
                            .chunk
                            .add_constant(Constant::String(BoxString::new(member.as_str())));
                        self.chunk.emit1(op::SET_MEMBER, name_idx as u32, expr.line);
                        self.chunk.emit0(op::POP, expr.line as u32);
                    }
                    crate::ast::AssignmentTarget::Index { base, index } => {
                        self.compile_index_assignment_base(base, index)?;
                        self.compile_expression(index)?;
                        self.compile_expression(value)?;
                        self.chunk.emit0(op::SET_INDEX, expr.line);
                        self.chunk.emit0(op::POP, expr.line as u32);
                    }
                }
                Ok(())
            }
            ExpressionKind::Postfix { base, operator } => {
                match &base.kind {
                    ExpressionKind::Identifier(name) => {
                        if let Some(slot) = self.resolve_local(&name) {
                            if *operator == "++" {
                                self.chunk.emit1(op::INC_LOCAL, slot as u32, expr.line);
                            } else {
                                self.compile_expression(base)?;
                                self.chunk.emit0(op::DEC, expr.line);
                                self.chunk.emit1(op::SET_LOCAL_POP, slot as u32, expr.line);
                            }
                        } else if !self.is_class && !self.is_function {
                            let name_idx = self
                                .chunk
                                .add_constant(Constant::String(BoxString::new(name.as_str())));
                            if *operator == "++" {
                                self.chunk.emit1(op::INC_GLOBAL, name_idx as u32, expr.line);
                            } else {
                                self.compile_expression(base)?;
                                self.chunk.emit0(op::DEC, expr.line);
                                self.chunk
                                    .emit1(op::SET_GLOBAL_POP, name_idx as u32, expr.line);
                            }
                        } else {
                            self.compile_expression(expr)?;
                            self.chunk.emit0(op::POP, expr.line as u32);
                        }
                    }
                    ExpressionKind::MemberAccess {
                        base: member_base,
                        member,
                    } => {
                        if *operator == "++" && !is_variables_scope(member_base) {
                            self.compile_expression(member_base)?;
                            let name_idx = self
                                .chunk
                                .add_constant(Constant::String(BoxString::new(member.as_str())));
                            self.chunk.emit1(op::INC_MEMBER, name_idx as u32, expr.line);
                            self.chunk.emit0(op::POP, expr.line as u32); // INC_MEMBER pushes NEW value, we pop it
                        } else {
                            self.compile_expression(expr)?;
                            self.chunk.emit0(op::POP, expr.line as u32);
                        }
                    }
                    _ => {
                        self.compile_expression(expr)?;
                        self.chunk.emit0(op::POP, expr.line as u32);
                    }
                }
                Ok(())
            }
            ExpressionKind::Prefix { operator, target } => {
                match target {
                    crate::ast::AssignmentTarget::Identifier(name) => {
                        if let Some(slot) = self.resolve_local(&name) {
                            if *operator == "++" {
                                self.chunk.emit1(op::INC_LOCAL, slot as u32, expr.line);
                            } else {
                                self.compile_expression(&Expression::new(
                                    ExpressionKind::Identifier(name.clone()),
                                    expr.line,
                                ))?;
                                self.chunk.emit0(op::DEC, expr.line);
                                self.chunk.emit1(op::SET_LOCAL_POP, slot as u32, expr.line);
                            }
                        } else if !self.is_class && !self.is_function {
                            let name_idx = self
                                .chunk
                                .add_constant(Constant::String(BoxString::new(name.as_str())));
                            if *operator == "++" {
                                self.chunk.emit1(op::INC_GLOBAL, name_idx as u32, expr.line);
                            } else {
                                self.compile_expression(&Expression::new(
                                    ExpressionKind::Identifier(name.clone()),
                                    expr.line,
                                ))?;
                                self.chunk.emit0(op::DEC, expr.line);
                                self.chunk
                                    .emit1(op::SET_GLOBAL_POP, name_idx as u32, expr.line);
                            }
                        } else {
                            self.compile_expression(expr)?;
                            self.chunk.emit0(op::POP, expr.line as u32);
                        }
                    }
                    crate::ast::AssignmentTarget::Member {
                        base: member_base,
                        member,
                    } => {
                        if *operator == "++" && !is_variables_scope(member_base) {
                            self.compile_expression(member_base)?;
                            let name_idx = self
                                .chunk
                                .add_constant(Constant::String(BoxString::new(member.as_str())));
                            self.chunk.emit1(op::INC_MEMBER, name_idx as u32, expr.line);
                            self.chunk.emit0(op::POP, expr.line as u32);
                        } else {
                            self.compile_expression(expr)?;
                            self.chunk.emit0(op::POP, expr.line as u32);
                        }
                    }
                    _ => {
                        self.compile_expression(expr)?;
                        self.chunk.emit0(op::POP, expr.line as u32);
                    }
                }
                Ok(())
            }
            _ => {
                self.compile_expression(expr)?;
                self.chunk.emit0(op::POP, expr.line as u32);
                Ok(())
            }
        }
    }

    /// Store the newest local (the iteration value) into the script `variables` scope.
    fn publish_script_loop_variable(&mut self, name: &str, line: u32) {
        if name.is_empty() {
            return;
        }
        let slot = (self.locals.len() - 1) as u32;
        let name_idx = self
            .chunk
            .add_constant(Constant::String(BoxString::new(name)));
        self.chunk.emit1(op::GET_LOCAL, slot, line);
        self.chunk.emit1(op::SET_GLOBAL_POP, name_idx as u32, line);
    }

    fn add_local(&mut self, name: String) {
        if self.is_function && !name.is_empty() {
            let key = self.chunk.add_constant(Constant::String(BoxString::new(&name)));
            self.chunk.emit2(op::BIND_LOCAL, self.locals.len() as u32, key, self.current_line);
        }
        self.locals.push(Local {
            name: name.to_lowercase(),
            depth: self.scope_depth,
        });
    }

    fn begin_scope(&mut self) {
        self.scope_depth += 1;
    }

    fn end_scope(&mut self) {
        self.scope_depth -= 1;
        while let Some(local) = self.locals.last() {
            if local.depth > self.scope_depth {
                self.locals.pop();
                self.chunk.emit0(op::POP, self.current_line);
            } else {
                break;
            }
        }
    }

    /// Emits a class named in code: its value, or the read of the global that holds a late class.
    fn emit_used_class(&mut self, class: UsedClass, line: u32) {
        match class {
            UsedClass::Loaded(class) => self.emit_loaded_class(class, line),
            UsedClass::Late(global) => self.emit_global(&global, line),
        }
    }

    /// Emits the read of a global.
    fn emit_global(&mut self, name: &str, line: u32) {
        let name = self.chunk.add_constant(Constant::String(BoxString::new(name)));
        self.chunk.emit1(op::GET_GLOBAL, name, line);
    }

    /// Emits a source class value after installing its resolved parent classes and the late classes its code reads.
    fn emit_loaded_class(&mut self, class: Constant, line: u32) {
        let mut definitions = std::mem::take(&mut self.pending_parent_defs);
        definitions.extend(late_definitions(std::mem::take(&mut self.pending_late)));
        for (name, parent) in definitions {
            let parent = self.chunk.add_constant(parent);
            self.chunk.emit1(op::CONSTANT, parent, line);
            let name = self.chunk.add_constant(Constant::String(BoxString::new(name.as_str())));
            self.chunk.emit1(op::DEFINE_GLOBAL, name, line);
        }
        let class = self.chunk.add_constant(class);
        self.chunk.emit1(op::CONSTANT, class, line);
    }

    fn compile_class_reference(&mut self, path: &str, line: u32) {
        let callback = self.chunk.add_constant(Constant::String(BoxString::new("__mb_resolve_class")));
        self.chunk.emit1(op::GET_GLOBAL, callback, line);
        let name = self.chunk.add_constant(Constant::String(BoxString::new(path)));
        self.chunk.emit1(op::CONSTANT, name, line);
        self.chunk.emit1(op::CALL, 1, line);
    }

    /// Expand a BoxLang source package into ordinary import bindings. Only direct
    /// children participate; explicit imports always take precedence. The resulting
    /// paths are embedded in the compiled callers, not enumerated again at run time.
    fn import_box_package(&mut self, package: &str) -> Result<()> {
        let package = package.strip_prefix("bx:").unwrap_or(package);
        if package.contains(':') { bail!("Wildcard imports require a BoxLang source package: {package}"); }
        self.source_dependencies.store(true, Ordering::Relaxed);
        let relative = PathBuf::from(package.replace('.', "/"));
        let mut directories = vec![relative.clone()];
        // Include mappings of the package itself as well as mappings of its ancestors.
        directories.extend(crate::mappings::candidates(&self.mappings, &format!("{package}.*"))
            .into_iter().filter_map(|candidate| candidate.parent().map(Path::to_owned)));
        if let Some(root) = &self.root_dir { directories.push(root.join(relative)); }
        let mut found = false;
        for directory in directories.into_iter().filter(|path| path.is_dir()) {
            found = true;
            for entry in fs::read_dir(directory)? {
                let path = entry?.path();
                if !matches!(path.extension().and_then(|ext| ext.to_str()), Some("bx" | "bxs")) || !path.is_file() { continue; }
                if let Some(name) = path.file_stem().and_then(|stem| stem.to_str()) {
                    self.imports.entry(name.to_lowercase()).or_insert_with(|| format!("{package}.{name}"));
                }
            }
        }
        if !found { bail!("Cannot locate BoxLang source package {package} for wildcard import"); }
        Ok(())
    }

    fn is_runtime_module_class(&self, path: &str) -> bool {
        let path = if path.to_ascii_lowercase().starts_with("bx:") { &path[3..] } else { path };
        // `Class@module` is looked up in the module at run time, like `bxModules.<module>.Class`
        self.runtime_module_classes && !path.contains(':') && path.contains('@')
            || self.runtime_module_classes && !path.contains(':') && path.contains('.')
            && (path.to_ascii_lowercase().starts_with("bxmodules.") || self.resolve_source_file(path).is_err())
    }

    /// Finds the file for a dotted class path. The path is made absolute here, at compile time, so a
    /// native binary reports the same template path (`getCurrentTemplatePath()`) wherever it is run.
    fn resolve_source_file(&self, dotted_path: &str) -> Result<PathBuf> {
        let found = self.find_source_file(dotted_path)?;
        Ok(std::path::absolute(&found).unwrap_or(found))
    }

    /// The lookup behind [`Self::resolve_source_file`]: working directory, sibling of the current file,
    /// mappings, then the entry script's directory. The result may be relative.
    fn find_source_file(&self, dotted_path: &str) -> Result<PathBuf> {
        self.source_dependencies.store(true, Ordering::Relaxed);
        let base_path = Path::new(&dotted_path.replace('.', "/")).to_path_buf();
        let plain = base_path.components().count() == 1;
        // A dotted path tries `.bxs` first and falls back to `.bx` for BoxLang compatibility. A plain name is a class
        // of the folder, so a class file comes first: where file names ignore case, `T.bxs` would otherwise be the
        // script `t.bxs` that asks for `new T()`.
        let extensions: [&str; 2] = if plain { ["bx", "bxs"] } else { ["bxs", "bx"] };
        let existing = |base: &Path| extensions.iter().map(|extension| base.with_extension(extension)).find(|file| file.exists());

        if let Some(found) = existing(&base_path) {
            return Ok(found);
        }

        // If the path is a simple name (single component) and source_dir is set,
        // try resolving relative to that directory (e.g. sibling interfaces).
        if plain {
            if let Some(found) = self.source_dir.as_ref().and_then(|dir| existing(&dir.join(&base_path))) {
                return Ok(found);
            }
        }

        // Mappings (BoxLang order: relative path, then mappings).
        for base in crate::mappings::candidates(&self.mappings, dotted_path) {
            if let Some(found) = existing(&base) {
                return Ok(found);
            }
        }

        // Class paths of the Application.bx (`this.classPaths`, `this.customComponentPaths`).
        for base in crate::mappings::class_path_candidates(&self.class_paths, dotted_path) {
            if let Some(found) = existing(&base) {
                return Ok(found);
            }
        }

        // Not found relative to the working directory: try the entry script's directory.
        if let Some(found) = self.root_dir.as_ref().and_then(|root| existing(&root.join(&base_path))) {
            return Ok(found);
        }

        bail!(
            "Source file not found: {} (tried .bxs and .bx)",
            base_path.display()
        )
    }

    /// Names the class or interface of a file after the file, as BoxLang does.
    ///
    /// A `.bx` file with one class has no class name in it: in `class singleton { }` the word is an annotation. In
    /// any other file, and in one that declares several classes, a written name stays the name.
    fn infer_class_name_from_filename(ast: &mut [Statement], filename: &str) {
        let path = Path::new(filename);
        let stem = path.file_stem().and_then(|stem| stem.to_str()).unwrap_or(filename);
        let classes = ast.iter().filter(|statement| matches!(statement.kind, StatementKind::ClassDecl { .. })).count();
        let is_class_file = classes == 1 && path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("bx"));
        for statement in ast.iter_mut() {
            match &mut statement.kind {
                StatementKind::ClassDecl { name, attributes, .. } if is_class_file && !name.is_empty() => {
                    attributes.insert(0, Attribute { name: std::mem::replace(name, stem.to_string()), args: Vec::new() });
                }
                StatementKind::ClassDecl { name, .. } | StatementKind::InterfaceDecl { name, .. } if name.is_empty() => {
                    *name = stem.to_string();
                }
                _ => {}
            }
        }
    }

    /// Emit binding bytecode for a `js:` import into the current chunk.
    /// `path` is the full import path (e.g. "js:TextEncoder"), `alias` is the
    /// desired global name (e.g. "TextEncoder").
    fn emit_js_import_binding(&mut self, path: &str, alias: &str) {
        let js_path = &path[3..];
        let segments: Vec<&str> = js_path.split('.').collect();

        let js_global = self
            .chunk
            .add_constant(Constant::String(BoxString::new("js")));
        self.chunk
            .emit1(op::GET_GLOBAL, js_global, self.current_line);

        for segment in segments {
            let idx = self
                .chunk
                .add_constant(Constant::String(BoxString::new(segment)));
            self.chunk.emit1(op::MEMBER, idx, self.current_line);
        }

        let alias_idx = self
            .chunk
            .add_constant(Constant::String(BoxString::new(alias)));
        self.chunk
            .emit1(op::SET_GLOBAL_POP, alias_idx, self.current_line);
    }

    /// Propagate any `js:` imports discovered by a sub-compiler back into
    /// this compiler so the binding bytecode is emitted in the chunk that
    /// will actually be executed by the VM.
    fn propagate_js_imports(&mut self, sub_imports: &HashMap<String, String>) {
        for (alias, path) in sub_imports {
            if path.to_lowercase().starts_with("js:") && !self.imports.contains_key(alias) {
                let dotted_path = &path[3..];
                let original_alias = dotted_path.split('.').last().unwrap();
                self.emit_js_import_binding(path, original_alias);
                self.imports.insert(alias.clone(), path.clone());
            }
        }
    }

    /// Loads a class that code names (`new`, a class reference). One that is still being compiled is late.
    ///
    /// # Errors
    /// Fails when the file cannot be found or does not compile.
    fn load_used_class(&mut self, class_path: &str) -> Result<UsedClass> {
        let file = self.resolve_source_file(class_path)?;
        let file = fs::canonicalize(&file).unwrap_or(file);
        if is_loading(&file) {
            let global = late_global(&file);
            note_late(&[LateClass { file, global: global.clone() }]);
            return Ok(UsedClass::Late(global));
        }
        Ok(UsedClass::Loaded(self.load_class_from_path(class_path)?))
    }

    /// Loads a class file, compiling it once per compile.
    ///
    /// # Errors
    /// Fails when the file cannot be found, does not compile, or is still being compiled.
    fn load_class_from_path(&mut self, class_path: &str) -> Result<Constant> {
        let file_path = self.resolve_source_file(class_path)?;
        let key = cache_key("class", &file_path, &self.imports);
        if let Some(hit) = cached_file(&key) {
            self.propagate_js_imports(&hit.imports);
            self.pending_parent_defs.extend(hit.parent_defs);
            note_late(&hit.late);
            self.pending_late.extend(hit.late);
            return Ok(hit.constant);
        }
        let canonical = fs::canonicalize(&file_path).unwrap_or_else(|_| file_path.clone());
        if is_loading(&canonical) {
            bail!("Circular class reference: {} is still being compiled", canonical.display());
        }
        FILE_CACHE.with(|cache| {
            if let Some(cache) = cache.borrow_mut().as_mut() {
                cache.loading.push(LoadingFile { path: canonical.clone(), late: Vec::new() });
            }
        });
        let before = self.pending_parent_defs.len();
        let loaded = self.compile_class_file(class_path, &file_path);
        let late = FILE_CACHE.with(|cache| {
            cache.borrow_mut().as_mut().and_then(|cache| cache.loading.pop()).map(|file| file.late).unwrap_or_default()
        });
        let (constant, imports) = loaded?;
        note_late(&late);
        self.pending_late.extend(late.iter().cloned());
        let file = CachedFile { constant: constant.clone(), parent_defs: self.pending_parent_defs[before..].to_vec(), imports, late };
        FILE_CACHE.with(|cache| {
            if let Some(cache) = cache.borrow_mut().as_mut() {
                cache.finished.insert(canonical, file.clone());
            }
        });
        remember_file(key, file);
        Ok(constant)
    }

    /// Compiles a class file; returns its class and its imports after compiling.
    ///
    /// # Arguments
    /// * `self` - The compiler that owns the chunk and cache.
    /// * `class_path` - The class name as written in the source, used in error messages.
    /// * `file_path` - The resolved path of the class file to compile.
    ///
    /// # Returns
    /// The class constant and the import bindings collected while compiling that file.
    ///
    /// # Errors
    /// Fails when the file cannot be read or parsed, contains no class, or inherits from itself.
    fn compile_class_file(&mut self, class_path: &str, file_path: &Path) -> Result<(Constant, HashMap<String, String>)> {
        let file_path = file_path.to_path_buf();
        let source = fs::read_to_string(&file_path)?;
        let mut ast = crate::parser::parse(&source, file_path.to_str())
            .map_err(|e| anyhow::anyhow!("Parse Error in {}: {}", class_path, e))?;

        let filename = file_path.to_str().unwrap_or(class_path);
        Self::infer_class_name_from_filename(&mut ast, filename);
        record_loaded_source(&ast);
        let mut sub_compiler = Compiler::with_chunk(Chunk::new(filename));
        sub_compiler.imports = self.imports.clone();
        sub_compiler.runtime_module_classes = self.runtime_module_classes;
        sub_compiler.source_dir = file_path.parent().map(|p| p.to_path_buf());
        sub_compiler.root_dir = self.root_dir.clone();
        sub_compiler.is_class = true;
        sub_compiler.current_line = self.current_line;
        sub_compiler.class_has_init_map = self.class_has_init_map.clone();

        // Collect method names from the loaded class AST so unqualified calls resolve.
        for stmt in &ast {
            if let StatementKind::ClassDecl { members, .. } = &stmt.kind {
                for member in members.iter() {
                    if let ClassMember::Statement(inner_stmt) = member {
                        if let StatementKind::FunctionDecl {
                            name: func_name, ..
                        } = &inner_stmt.kind
                        {
                            sub_compiler.class_methods.insert(func_name.to_lowercase());
                        }
                    }
                }
            }
        }

        let mut chunk = sub_compiler.compile(&ast, &source)?;
        chunk.reconstruct_functions();

        // Capture imports after compile so we get all js: imports discovered.
        let sub_imports = sub_compiler.imports.clone();

        // Pull js: import bindings from the sub-compiler into the parent so
        // they are available when the VM executes the parent chunk.
        self.propagate_js_imports(&sub_imports);

        for constant in chunk.constants() {
            if let Constant::Class(class) = constant {
                // A parent that lives in another file is not part of this chunk, so the VM would
                // never find it by name. Load it too and define it before the child.
                // `extends` is lowercased in the class constant; the file name keeps its case.
                let original_extends = ast.iter().find_map(|stmt| match &stmt.kind {
                    StatementKind::ClassDecl { extends: Some(e), .. } => Some(e.clone()),
                    _ => None,
                });
                if let Some(parent) = class.extends.clone() {
                    let defined_here = chunk.constants().iter().any(|c| {
                        matches!(c, Constant::Class(other) if other.name.eq_ignore_ascii_case(&parent))
                    });
                    let parent_path = sub_compiler
                        .imports
                        .get(&parent)
                        .map(|path| path.trim_start_matches("bx:").to_string())
                        .unwrap_or_else(|| original_extends.clone().unwrap_or_else(|| parent.clone()));
                    if let Ok(parent_file) = sub_compiler.resolve_source_file(&parent_path) {
                        let canonical = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
                        let (this_file, parent_file) = (canonical(&file_path), canonical(&parent_file));
                        let extends_itself = parent_file == this_file && (!defined_here || class.name.eq_ignore_ascii_case(&parent));
                        // A parent that is still being compiled creates this class, or inherits from it.
                        let late_parent = !defined_here && is_loading(&parent_file);
                        if extends_itself || (late_parent && sub_compiler.inherits_from(&parent_file, &this_file)) {
                            bail!("Circular inheritance: {} extends {}, which extends it back", file_path.display(), parent_file.display());
                        }
                        if late_parent {
                            // It is defined later.
                            note_late(&[LateClass { file: parent_file, global: parent }]);
                        } else if !defined_here {
                            match sub_compiler.load_class_from_path(&parent_path) {
                                Ok(parent_val) => {
                                    self.pending_parent_defs.append(&mut sub_compiler.pending_parent_defs);
                                    self.pending_parent_defs.push((parent, parent_val));
                                }
                                // a cycle further up the chain is a real error; other failures
                                // (a parent that is not a file, a module class) are left to run time
                                Err(error) if error.to_string().starts_with("Circular inheritance") => return Err(error),
                                Err(_) => {}
                            }
                        }
                    }
                }
                return Ok((constant.clone(), sub_imports));
            }
        }

        bail!("No class declaration found in {}", file_path.display());
    }

    /// Whether the class in `file` has the class in `ancestor` among its parents, read from the source files.
    ///
    /// It works for classes that are still being compiled. A file that cannot be read or parsed ends the search;
    /// compiling that file reports why.
    fn inherits_from(&self, file: &Path, ancestor: &Path) -> bool {
        let mut seen = HashSet::new();
        let mut current = file.to_path_buf();
        while seen.insert(current.clone()) {
            let Ok(source) = fs::read_to_string(&current) else { return false };
            let Ok(ast) = crate::parser::parse(&source, current.to_str()) else { return false };
            let Some(parent) = ast.iter().find_map(|statement| match &statement.kind {
                StatementKind::ClassDecl { extends, .. } => extends.clone(),
                _ => None,
            }) else {
                return false;
            };
            let imported = ast.iter().find_map(|statement| match &statement.kind {
                StatementKind::Import { path, alias } => {
                    let name = alias.as_deref().or_else(|| path.rsplit(['.', ':']).next()).unwrap_or(path);
                    name.eq_ignore_ascii_case(&parent).then(|| path.trim_start_matches("bx:").to_string())
                }
                _ => None,
            });
            let mut resolver = self.child_compiler(Chunk::new(current.to_str().unwrap_or_default()));
            resolver.source_dir = current.parent().map(Path::to_path_buf);
            let Ok(parent_file) = resolver.resolve_source_file(&imported.unwrap_or(parent)) else { return false };
            current = fs::canonicalize(&parent_file).unwrap_or(parent_file);
            if current == ancestor {
                return true;
            }
        }
        false
    }

    /// Resolves an interface name through imports, this chunk's constants or a source file.
    ///
    /// # Arguments
    /// * `self` - The compiler whose imports and constants are searched.
    /// * `name` - The interface name as written in an `implements` or `extends` clause.
    ///
    /// # Returns
    /// The shared interface definition, reused from this chunk or loaded from its source file.
    ///
    /// # Errors
    /// Fails when an imported interface file cannot be read, parsed or resolved.
    fn resolve_interface(&mut self, name: &str) -> Result<Shared<BxInterface>> {
        let path = if let Some(path) = self.imports.get(&name.to_lowercase()) {
            path.clone()
        } else if let Some(interface) = self.chunk.constants.iter().find_map(|constant| match constant {
            Constant::Interface(interface) if interface.name.eq_ignore_ascii_case(name) => Some(interface.clone()),
            _ => None,
        }) { return Ok(interface); } else { name.to_owned() };
        self.load_interface_from_path(&path)
    }

    /// Loads an interface from a file once per cache scope, reusing a cached compile when possible.
    ///
    /// # Arguments
    /// * `self` - The compiler that owns the cache and interface stack.
    /// * `iface_path` - The import or path that names the interface source file.
    ///
    /// # Returns
    /// The shared interface constant from the cache or from a fresh compile of that file.
    ///
    /// # Errors
    /// Fails on a circular interface inheritance chain, a missing or unparsable file, or a file
    /// that does not declare an interface.
    fn load_interface_from_path(&mut self, iface_path: &str) -> Result<Shared<BxInterface>> {
        let file_path = self.resolve_source_file(iface_path)?;
        let canonical = file_path.canonicalize()?;
        if self.interface_stack.contains(&canonical) { bail!("Circular interface inheritance at {}", file_path.display()); }
        let key = cache_key("interface", &file_path, &self.imports);
        if let Some(hit) = cached_file(&key) {
            self.propagate_js_imports(&hit.imports);
            return match hit.constant {
                Constant::Interface(iface) => Ok(iface),
                _ => bail!("No interface declaration found in {}", file_path.display()),
            };
        }
        let (constant, imports) = self.compile_interface_file(iface_path, &file_path)?;
        remember_file(key, CachedFile { constant: constant.clone(), parent_defs: Vec::new(), imports, late: Vec::new() });
        match constant {
            Constant::Interface(iface) => Ok(iface),
            _ => bail!("No interface declaration found in {}", file_path.display()),
        }
    }

    /// Compiles an interface file; returns its constant and its imports after compiling.
    ///
    /// # Arguments
    /// * `self` - The compiler that owns the chunk and cache.
    /// * `iface_path` - The interface name as written in the source, used in error messages.
    /// * `file_path` - The resolved path of the interface file to compile.
    ///
    /// # Returns
    /// The interface constant and the import bindings collected while compiling that file.
    ///
    /// # Errors
    /// Fails when the file cannot be read or parsed, or contains no interface declaration.
    fn compile_interface_file(&mut self, iface_path: &str, file_path: &Path) -> Result<(Constant, HashMap<String, String>)> {
        let file_path = file_path.to_path_buf();
        let canonical = file_path.canonicalize()?;
        let source = fs::read_to_string(&file_path)?;
        let ast = crate::parser::parse(&source, file_path.to_str())
            .map_err(|e| anyhow::anyhow!("Parse Error in {}: {}", iface_path, e))?;

        record_loaded_source(&ast);
        let filename = file_path.to_str().unwrap_or(iface_path);
        let mut sub_compiler = Compiler::with_chunk(Chunk::new(filename));
        sub_compiler.imports = self.imports.clone();
        sub_compiler.runtime_module_classes = self.runtime_module_classes;
        sub_compiler.source_dir = file_path.parent().map(|p| p.to_path_buf());
        sub_compiler.root_dir = self.root_dir.clone();
        sub_compiler.is_class = true;
        sub_compiler.current_line = self.current_line;
        sub_compiler.class_has_init_map = self.class_has_init_map.clone();
        sub_compiler.interface_stack = self.interface_stack.clone();
        sub_compiler.interface_stack.push(canonical);

        let mut chunk = sub_compiler.compile(&ast, &source)?;
        chunk.reconstruct_functions();

        // Capture imports after compile so we get all js: imports discovered.
        let sub_imports = sub_compiler.imports.clone();

        // Pull js: import bindings from the sub-compiler into the parent.
        self.propagate_js_imports(&sub_imports);

        for constant in chunk.constants() {
            if let Constant::Interface(_) = constant {
                return Ok((constant.clone(), sub_imports));
            }
        }

        bail!("No interface declaration found in {}", file_path.display());
    }
}

/// Receiver prefixes the VM member table maps `x.name()` onto (`array` + `sort` = `arraysort`).
const MEMBER_BIF_PREFIXES: &[&str] = &[
    "array", "struct", "string", "list", "date", "query", "boxset", "future", "number",
];

/// Appends to `out` the function declarations in `stmts` and in the blocks inside them (`if`,
/// loops, `switch`, `try`, bare blocks), in source order. It does not enter a function's own body.
fn collect_function_declarations<'a>(stmts: &'a [Statement], out: &mut Vec<&'a Statement>) {
    for stmt in stmts {
        match &stmt.kind {
            StatementKind::FunctionDecl { .. } => out.push(stmt),
            StatementKind::ForLoop { body, .. }
            | StatementKind::ForClassic { body, .. }
            | StatementKind::WhileLoop { body, .. }
            | StatementKind::DoWhile { body, .. }
            | StatementKind::Labeled { body, .. }
            | StatementKind::Block(body) => collect_function_declarations(body, out),
            StatementKind::If { then_branch, else_branch, .. } => {
                collect_function_declarations(then_branch, out);
                if let Some(branch) = else_branch {
                    collect_function_declarations(branch, out);
                }
            }
            StatementKind::Switch { cases, default_case, .. } => {
                for case in cases {
                    collect_function_declarations(&case.body, out);
                }
                if let Some(body) = default_case {
                    collect_function_declarations(body, out);
                }
            }
            StatementKind::TryCatch { try_branch, catches, finally_branch } => {
                collect_function_declarations(try_branch, out);
                for catch in catches {
                    collect_function_declarations(&catch.body, out);
                }
                if let Some(body) = finally_branch {
                    collect_function_declarations(body, out);
                }
            }
            _ => {}
        }
    }
}

/// Prelude functions a member call `.name` can resolve to at runtime. The receiver type is
/// unknown at compile time, so every plausible BIF is kept by tree-shaking.
pub fn member_function_candidates(member: &str) -> Vec<String> {
    let member = member.to_lowercase();
    let mut candidates: Vec<String> = MEMBER_BIF_PREFIXES
        .iter()
        .map(|prefix| format!("{prefix}{member}"))
        .collect();
    // Members whose BIF does not follow the `<type><member>` naming.
    match member.as_str() {
        "join" => candidates.push("arraytolist".to_string()),
        "isdefined" => candidates.push("arrayindexexists".to_string()),
        // Java-style member methods implemented as prelude helpers.
        "get" | "getraw" => {
            candidates.extend(["__bxstructget", "__bxarrayget"].map(String::from))
        }
        "getordefault" => candidates.push("__bxstructgetordefault".to_string()),
        "put" => candidates.push("__bxstructput".to_string()),
        "putifabsent" => candidates.push("__bxstructputifabsent".to_string()),
        "tryputifabsent" => candidates.push("__bxstructtryputifabsent".to_string()),
        "putall" => candidates.push("__bxstructputall".to_string()),
        "remove" => candidates.extend(["__bxstructremove", "__bxarrayremove"].map(String::from)),
        "containsvalue" => candidates.push("__bxstructcontainsvalue".to_string()),
        "gettype" => candidates.push("__bxstructgettype".to_string()),
        "getlockname" => candidates.push("__bxscopelockname".to_string()),
        "getboxtypename" => {
            candidates.extend(["__bxstructtypename", "__bxarraytypename"].map(String::from))
        }
        "issoftreferenced" => candidates.push("__bxstructissoftreferenced".to_string()),
        "getasstring" | "getasnumber" | "getasboolean" | "getasarray" | "getasstruct"
        | "getasquery" | "getasdatetime" => candidates.push(format!("__bxstruct{member}")),
        "getfirst" => candidates.push("arrayfirst".to_string()),
        "getlast" => candidates.push("arraylast".to_string()),
        "findindex" => candidates.push("arrayfind".to_string()),
        "values" => candidates.push("structvaluearray".to_string()),
        "getkeys" | "getkeysasstrings" => candidates.push("structkeyarray".to_string()),
        "containskey" => candidates.push("structkeyexists".to_string()),
        "size" => candidates.push("structcount".to_string()),
        "addall" => candidates.extend(["__bxstructputall", "__bxarrayaddall"].map(String::from)),
        "add" | "removeat" | "removefirst" | "removelast" | "removeduplicates" | "reversed"
        | "removeif" | "sublist" | "setat" | "removeall" | "retainall" => {
            candidates.push(format!("__bxarray{member}"))
        }
        "getat" => candidates.push("__bxarraygetat".to_string()),
        "indexof" => candidates.push("__bxarrayindexof".to_string()),
        "lastindexof" => candidates.push("__bxarraylastindexof".to_string()),
        "addfirst" => candidates.push("__bxarrayaddfirst".to_string()),
        "addlast" => candidates.push("__bxarrayaddlast".to_string()),
        "containsall" => candidates.push("__bxarraycontainsall".to_string()),
        _ => {}
    }
    candidates.push(member);
    candidates
}

pub struct DependencyTracker {
    pub used_symbols: HashSet<String>,
}

impl DependencyTracker {
    pub fn new() -> Self {
        Self {
            used_symbols: HashSet::new(),
        }
    }

    pub fn track_statements(&mut self, stmts: &[Statement]) {
        for stmt in stmts {
            self.track_statement(stmt);
        }
    }

    fn track_statement(&mut self, stmt: &Statement) {
        match &stmt.kind {
            StatementKind::FunctionDecl { body, .. } => {
                self.track_function_body(body);
            }
            StatementKind::ClassDecl { members, .. } => {
                for member in members {
                    match member {
                        ClassMember::Statement(s) => self.track_statement(s),
                        _ => {}
                    }
                }
            }
            StatementKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.track_expression(condition);
                self.track_statements(then_branch);
                if let Some(eb) = else_branch {
                    self.track_statements(eb);
                }
            }
            StatementKind::ForLoop {
                collection, body, ..
            } => {
                self.track_expression(collection);
                self.track_statements(body);
            }
            StatementKind::ForClassic {
                init,
                condition,
                update,
                body,
            } => {
                if let Some(i) = init {
                    self.track_statement(i);
                }
                if let Some(c) = condition {
                    self.track_expression(c);
                }
                if let Some(u) = update {
                    self.track_expression(u);
                }
                self.track_statements(body);
            }
            StatementKind::WhileLoop { condition, body } => {
                self.track_expression(condition);
                self.track_statements(body);
            }
            StatementKind::DoWhile { body, condition } => {
                self.track_statements(body);
                self.track_expression(condition);
            }
            StatementKind::Switch {
                value,
                cases,
                default_case,
            } => {
                self.track_expression(value);
                for switch_case in cases {
                    self.track_expression(&switch_case.value);
                    self.track_statements(&switch_case.body);
                }
                if let Some(def) = default_case {
                    self.track_statements(def);
                }
            }
            StatementKind::Return(expr) => {
                if let Some(e) = expr {
                    self.track_expression(e);
                }
            }
            StatementKind::Throw(expr) => {
                if let Some(e) = expr {
                    self.track_expression(e);
                }
            }
            StatementKind::Labeled { body, .. } => self.track_statements(body),
            StatementKind::Block(body) | StatementKind::StaticInitializer(body) => self.track_statements(body),
            StatementKind::Break(_) | StatementKind::Continue(_) | StatementKind::Rethrow => {}
            StatementKind::Assert { condition, message } => {
                self.track_expression(condition);
                if let Some(m) = message {
                    self.track_expression(m);
                }
            }
            StatementKind::Param { default, .. } => {
                if let Some(d) = default {
                    self.track_expression(d);
                }
            }
            StatementKind::Not(expr)
            | StatementKind::Include(expr)
            | StatementKind::BufferOutput(expr) => {
                self.track_expression(expr);
            }
            StatementKind::Destructure {
                source,
                bindings: _,
                rest,
                ..
            } => {
                self.track_expression(source);
                if rest.is_some() {
                    self.used_symbols.insert("_destructurearrayrest".to_string());
                    self.used_symbols.insert("_destructureobjectrest".to_string());
                }
            }
            StatementKind::FinalDecl { value, .. } | StatementKind::VariableDecl { value, .. } => {
                self.track_expression(value);
            }
            StatementKind::Expression(expr) => {
                self.track_expression(expr);
            }
            StatementKind::Component { name, attributes, body } => {
                if name.eq_ignore_ascii_case("schedule") {
                    self.used_symbols.insert("__bxschedulecomponent".to_string());
                }
                for (key, value) in attributes { self.track_expression(key); self.track_expression(value); }
                if let Some(body) = body { self.track_statements(body); }
            }
            StatementKind::TryCatch {
                try_branch,
                catches,
                finally_branch,
            } => {
                self.track_statements(try_branch);
                for catch in catches {
                    self.track_statements(&catch.body);
                }
                if let Some(fb) = finally_branch {
                    self.track_statements(fb);
                }
            }
            _ => {}
        }
    }

    pub fn track_expression(&mut self, expr: &Expression) {
        match &expr.kind {
            ExpressionKind::DynamicNew { class_name, args } => {
                self.track_expression(class_name);
                for arg in args { self.track_expression(&arg.value); }
            }
            ExpressionKind::FunctionCall { base, args } => {
                if let ExpressionKind::Identifier(name) = &base.kind {
                    self.used_symbols.insert(name.to_lowercase());
                    // The loops behind the handlers of a socket are prelude functions that only the socket runs.
                    if name.eq_ignore_ascii_case("socketnew") {
                        self.used_symbols.extend(
                            ["__bxsocketpump", "__bxsocketaccepting", "__bxsocketclosed"].map(String::from),
                        );
                    }
                } else {
                    self.track_expression(base);
                }
                for arg in args {
                    self.track_expression(&arg.value);
                }
            }
            ExpressionKind::Binary { left, right, .. } => {
                self.track_expression(left);
                self.track_expression(right);
            }
            ExpressionKind::UnaryNot(inner) => {
                self.track_expression(inner);
            }
            ExpressionKind::Ternary {
                condition,
                then_expr,
                else_expr,
            } => {
                self.track_expression(condition);
                self.track_expression(then_expr);
                self.track_expression(else_expr);
            }
            ExpressionKind::Elvis { left, right } => {
                self.track_expression(left);
                self.track_expression(right);
            }
            ExpressionKind::Assignment { value, .. } => {
                self.track_expression(value);
            }
            ExpressionKind::MemberAccess { base, member }
            | ExpressionKind::SafeMemberAccess { base, member } => {
                self.used_symbols.extend(member_function_candidates(member));
                self.track_expression(base);
            }
            ExpressionKind::ArrayAccess { base, index } => {
                self.track_expression(base);
                self.track_expression(index);
            }
            ExpressionKind::Literal(lit) => match lit {
                Literal::Array(items) => {
                    for item in items {
                        self.track_expression(item);
                    }
                }
                Literal::Struct(members) | Literal::OrderedStruct(members) => {
                    for (k, v) in members {
                        self.track_expression(k);
                        self.track_expression(v);
                    }
                }
                Literal::Function { body, .. } => {
                    self.track_function_body(body);
                }
                _ => {}
            },
            ExpressionKind::Identifier(name) => {
                self.used_symbols.insert(name.to_lowercase());
            }
            ExpressionKind::Spread(expr) => {
                self.track_expression(expr);
            }
            ExpressionKind::Postfix { base, .. } => {
                self.track_expression(base);
            }
            ExpressionKind::Prefix { target, .. } => match target {
                crate::ast::AssignmentTarget::Identifier(name) => {
                    self.used_symbols.insert(name.to_lowercase());
                }
                crate::ast::AssignmentTarget::Member { base, .. } => {
                    self.track_expression(base);
                }
                crate::ast::AssignmentTarget::Index { base, index } => {
                    self.track_expression(base);
                    self.track_expression(index);
                }
            },
            _ => {}
        }
    }

    fn track_function_body(&mut self, body: &FunctionBody) {
        match body {
            FunctionBody::Block(stmts) | FunctionBody::Component(stmts) => self.track_statements(stmts),
            FunctionBody::Expression(expr) => self.track_expression(expr),
            _ => {}
        }
    }
}

/// The `variables` scope is not a struct or instance value, so it cannot use the
/// fused member increment and goes through the generic member get/set path.
fn is_variables_scope(expr: &Expression) -> bool {
    matches!(&expr.kind, ExpressionKind::Identifier(name) if name.eq_ignore_ascii_case("variables"))
}
