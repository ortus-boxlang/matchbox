pub mod compiler;
pub mod include;
pub mod mappings;
pub mod templates;
pub use matchbox_parser::{ast, cst, inspect, parser, tokenizer};
#[cfg(all(feature = "qoq", not(target_arch = "wasm32")))]
pub use matchbox_vm::qoq;

pub const PRELUDE_SOURCE: &str = include_str!("prelude.bxs");

use crate::ast::{Statement, StatementKind};
use std::collections::{HashMap, HashSet};

/// Compile `ast` to bytecode, optionally tree-shaking the built-in prelude and any module BIFs.
///
/// # Parameters
/// - `runtime_module_classes` — defer module class creation/import references to the application
///   VM. Descriptor mappings are evaluated only at execution; package classes are embedded separately.
/// - `extra_preludes` — raw source text of each `bifs/*.bxs` file found in loaded modules.
///   These are tree-shaken together with the built-in prelude; module functions shadow built-ins
///   on name collision.
pub fn compile_with_treeshaking(
    filename: &str,
    ast: &[Statement],
    source: &str,
    extra_keep_symbols: Vec<String>,
    no_shaking: bool,
    no_std_lib: bool,
    runtime_module_classes: bool,
    extra_preludes: &[String],
) -> anyhow::Result<matchbox_vm::Chunk> {
    // Parse all module bif sources up front.
    let mut module_prelude_stmts: Vec<Statement> = Vec::new();
    for src in extra_preludes {
        let stmts = parser::parse(src, Some("module_prelude"))?;
        module_prelude_stmts.extend(stmts);
    }

    // Class and interface files are loaded while compiling, so a first compile of the program
    // finds them; their code has to be tracked too or a prelude function they alone use would be
    // shaken out (`Variable 'arraysort' not found`).
    // Both compiles below share one cache, so each class file is compiled once.
    let _cache = compiler::CacheScope::open();
    let tracked_ast: Vec<Statement> = if no_shaking {
        ast.to_vec()
    } else {
        compiler::clear_loaded_sources();
        // The discovery pass must defer the same class names as code generation.
        // Otherwise even a method that constructs another instance of its own
        // packaged class recursively recompiles that file during discovery.
        let mut discovery = compiler::Compiler::new(filename);
        discovery.runtime_module_classes = runtime_module_classes;
        let _ = discovery.compile(ast, source);
        let mut all = ast.to_vec();
        for loaded in compiler::take_loaded_sources() {
            all.extend(loaded);
        }
        all
    };

    // `getFunctionList()` lists the functions written in BoxLang too, so a program that mentions it keeps them all.
    let lists_functions = !no_shaking && {
        let mut tracker = compiler::DependencyTracker::new();
        tracker.track_statements(&tracked_ast);
        tracker.used_symbols.contains("getfunctionlist")
    };
    let no_shaking_pool = no_shaking || lists_functions;

    let final_prelude_stmts = if no_std_lib {
        // Built-in prelude excluded, but module bifs are still injected.
        if no_shaking_pool {
            module_prelude_stmts
        } else {
            tree_shake_stmts(&module_prelude_stmts, &tracked_ast, extra_keep_symbols)
        }
    } else {
        // Parse the built-in prelude.
        let prelude_ast = parser::parse(PRELUDE_SOURCE, Some("prelude.bxs"))?;

        if no_shaking_pool {
            // All built-in + all module bifs, no shaking.
            let mut all = prelude_ast;
            all.extend(module_prelude_stmts);
            all
        } else {
            // Merge: module bifs are appended after built-ins so that on name collision the
            // module function's entry overwrites the built-in one in the pool map.
            let mut merged = prelude_ast;
            merged.extend(module_prelude_stmts);
            tree_shake_stmts(&merged, &tracked_ast, extra_keep_symbols)
        }
    };

    // Tag the built-ins written in BoxLang, so the VM announces them as BIFs like BoxLang's Java ones.
    let final_prelude_stmts: Vec<Statement> = final_prelude_stmts
        .into_iter()
        .map(|mut stmt| {
            if let StatementKind::FunctionDecl { modifiers, .. } = &mut stmt.kind {
                modifiers.annotations.push(crate::ast::Attribute { name: BUILTIN_ATTRIBUTE.into(), args: Vec::new() });
            }
            stmt
        })
        .collect();

    // Tell the VM which functions are the built-ins written in BoxLang, so `getFunctionList()` can list them and
    // leave the program's own functions out.
    let builtin_names = lists_functions.then(|| builtin_function_names_statement(&final_prelude_stmts));

    // Combine prelude and user code.
    let mut combined_ast = final_prelude_stmts;
    combined_ast.extend(builtin_names);
    let prelude_len = combined_ast.len();
    combined_ast.extend_from_slice(ast);

    if std::env::var("MATCHBOX_DEBUG").is_ok() {
        println!("Tree-shaking: included {} prelude functions", prelude_len);
    }

    let mut compiler = compiler::Compiler::new(filename);
    compiler.runtime_module_classes = runtime_module_classes;
    let mut chunk = compiler.compile(&combined_ast, source)?;
    chunk.reconstruct_functions();
    Ok(chunk)
}

/// The attribute the compiler puts on every function of the prelude, so that the function it compiles is a built-in.
pub(crate) const BUILTIN_ATTRIBUTE: &str = "matchbox-builtin";

/// `__mb_prelude_functions = [ "name", ... ];`: the names of the built-in functions written in BoxLang that the
/// program carries. Only a program that mentions `getFunctionList` has it.
fn builtin_function_names_statement(stmts: &[Statement]) -> Statement {
    use crate::ast::{AssignmentTarget, Expression, ExpressionKind, Literal, StringPart};
    let names = stmts
        .iter()
        .filter_map(|stmt| match &stmt.kind {
            StatementKind::FunctionDecl { name, .. } => Some(Expression::new(
                ExpressionKind::Literal(Literal::String(vec![StringPart::Text(name.clone())])),
                stmt.line,
            )),
            _ => None,
        })
        .collect();
    let list = Expression::new(ExpressionKind::Literal(Literal::Array(names)), 1);
    let assignment = Expression::new(
        ExpressionKind::Assignment {
            target: AssignmentTarget::Identifier("__mb_prelude_functions".into()),
            value: Box::new(list),
        },
        1,
    );
    Statement::new(StatementKind::Expression(assignment), 1)
}

/// Native BIFs that call prelude functions, with the functions each needs. Tree shaking keeps those functions
/// whenever the program uses the BIF, because the native code reaches them by name.
const NATIVE_PRELUDE_DEPENDENCIES: &[(&str, &[&str])] = &[("http", &["__bxhttpsendasync"])];

/// Tree-shake a pool of prelude/module statements against the user AST.
///
/// Builds a name → statement map from `pool` (last entry wins on collision), then transitively
/// pulls in every function reachable from symbols used in `user_ast` or forced via
/// `extra_keep_symbols` / `@matchbox-keep` attributes.
fn tree_shake_stmts(
    pool: &[Statement],
    user_ast: &[Statement],
    extra_keep_symbols: Vec<String>,
) -> Vec<Statement> {
    // Last definition for a given name wins (module bifs shadow built-ins because they're
    // appended after built-ins in the merged pool).
    let mut pool_map: HashMap<String, Statement> = HashMap::new();
    let mut forced: Vec<String> = extra_keep_symbols
        .into_iter()
        .map(|s| s.to_lowercase())
        .collect();

    for stmt in pool {
        if let StatementKind::FunctionDecl {
            name, modifiers, ..
        } = &stmt.kind
        {
            pool_map.insert(name.to_lowercase(), stmt.clone());
            for attr in &modifiers.annotations {
                if attr.name.to_lowercase() == "matchbox-keep" {
                    forced.push(name.to_lowercase());
                }
            }
        }
    }

    // Also honour @matchbox-keep on user-defined functions.
    for stmt in user_ast {
        if let StatementKind::FunctionDecl {
            name, modifiers, ..
        } = &stmt.kind
        {
            for attr in &modifiers.annotations {
                if attr.name.to_lowercase() == "matchbox-keep" {
                    forced.push(name.to_lowercase());
                }
            }
        }
    }

    let mut tracker = compiler::DependencyTracker::new();
    tracker.track_statements(user_ast);

    let mut result: Vec<Statement> = Vec::new();
    let mut processed: HashSet<String> = HashSet::new();
    let mut to_process: Vec<String> = tracker.used_symbols.into_iter().collect();
    to_process.extend(forced);

    while let Some(symbol) = to_process.pop() {
        if processed.contains(&symbol) {
            continue;
        }
        processed.insert(symbol.clone());
        if let Some((_, needed)) = NATIVE_PRELUDE_DEPENDENCIES.iter().find(|(bif, _)| *bif == symbol) {
            to_process.extend(needed.iter().map(|name| (*name).to_string()));
        }
        if let Some(stmt) = pool_map.get(&symbol) {
            result.push(stmt.clone());
            let mut sub = compiler::DependencyTracker::new();
            sub.track_statements(&[stmt.clone()]);
            for sub_sym in sub.used_symbols {
                if !processed.contains(&sub_sym) {
                    to_process.push(sub_sym);
                }
            }
        }
    }

    result
}
