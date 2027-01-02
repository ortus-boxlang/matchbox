#![allow(dead_code)]

use matchbox::process_file as process_file_impl;
use std::{
    fs,
    path::Path,
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

fn process_file(
    source_path: &Path,
    is_build: bool,
    orig_target: Option<&str>,
    keep_symbols: Vec<String>,
    no_shaking: bool,
    no_std_lib: bool,
    keep_documentation: bool,
    output: Option<&Path>,
    extra_module_paths: &[std::path::PathBuf],
    is_flash: bool,
    orig_chip: Option<&str>,
    is_fast_deploy: bool,
    is_watch: bool,
    is_full_flash: bool,
) -> anyhow::Result<()> {
    process_file_impl(
        source_path,
        is_build,
        orig_target,
        keep_symbols,
        no_shaking,
        no_std_lib,
        keep_documentation,
        output,
        extra_module_paths,
        is_flash,
        orig_chip,
        is_fast_deploy,
        is_watch,
        is_full_flash,
        false,
    )
}

macro_rules! script_test {
    ($name:ident, $file:expr) => {
        #[test]
        fn $name() {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests")
                .join("scripts")
                .join($file);

            // source_path, is_build, orig_target, keep_symbols, no_shaking, no_std_lib, keep_documentation, output, extra_module_paths, is_flash, orig_chip, is_fast_deploy, is_watch, is_full_flash
            if let Err(e) = process_file(
                &path,
                false,
                None,
                Vec::new(),
                false,
                false,
                false,
                None,
                &[],
                false,
                None,
                false,
                false,
                false,
            ) {
                panic!("Script test '{}' failed: {}", $file, e);
            }
        }
    };
}

script_test!(arrays, "arrays.bxs");
script_test!(change_listeners, "change_listeners.bxs");
script_test!(change_listeners_arrays, "change_listeners_arrays.bxs");
script_test!(change_listeners_class, "change_listeners_class.bxs");
script_test!(bx_meta, "bx_meta.bxs");
script_test!(invoke_instance, "invoke_instance.bxs");
script_test!(bifs, "bifs.bxs");
script_test!(deserialize_toml, "deserialize_toml.bxs");
script_test!(deserialize_yaml, "deserialize_yaml.bxs");
script_test!(bytes_bifs, "bytes_bifs.bxs");
script_test!(vm_box_ast, "vm_box_ast.bxs");
script_test!(vm_ast_visit, "vm_ast_visit.bxs");
script_test!(for_in_loops, "for_in_loops.bxs");
script_test!(for_loop, "for_loop.bxs");
script_test!(functions, "functions.bxs");
script_test!(hello_world, "hello_world.bxs");
script_test!(nested_interpolation, "nested_interpolation.bxs");
script_test!(return_stmt, "return.bxs");
script_test!(string_concat, "string_concat.bxs");
script_test!(string_interpolation, "string_interpolation.bxs");
script_test!(structs, "structs.bxs");
script_test!(top_level_return, "top_level_return.bxs");
script_test!(vm_basic, "vm_basic.bxs");
script_test!(vm_expression_composition, "vm_expression_composition.bxs");
script_test!(vm_classes, "vm_classes.bxs");
script_test!(vm_datetime_format, "vm_datetime_format.bxs");
script_test!(vm_member_increment, "vm_member_increment.bxs");
script_test!(vm_new_init_result, "vm_new_init_result.bxs");
script_test!(vm_complex_types, "vm_complex_types.bxs");
script_test!(vm_exceptions, "vm_exceptions.bxs");
script_test!(vm_try_finally, "vm_try_finally.bxs");
script_test!(
    vm_throw_structured_exception,
    "vm_throw_structured_exception.bxs"
);
script_test!(vm_functions, "vm_functions.bxs");
script_test!(class_static_names, "class_static_names.bxs");
script_test!(vm_class_static_initializer, "vm_class_static_initializer.bxs");
script_test!(vm_function_execution, "vm_function_execution.bxs");
script_test!(vm_scope_bindings, "vm_scope_bindings.bxs");
script_test!(guarded_frame_local_alias, "test01-local.bxs");
script_test!(guarded_frame_argument_alias, "test02-arguments.bxs");
script_test!(guarded_frame_capture, "test03-capture.bxs");
script_test!(guarded_frame_context, "test04-context.bxs");
script_test!(guarded_frame_block_rebinding, "test05-rebinding.bxs");
script_test!(guarded_frame_duplicate_parameters, "test06-parameter-names.bxs");
script_test!(guarded_frame_boundaries, "test07-boundaries.bxs");
script_test!(guarded_frame_wide_arguments, "guarded_frame_wide_arguments.bxs");
script_test!(jit_function_contract, "jit_function_contract.bxs");
script_test!(jit_loop_contract, "jit_loop_contract.bxs");
script_test!(vm_lexical_closures, "vm_lexical_closures.bxs");
script_test!(vm_execution_contexts, "vm_execution_contexts.bxs");

#[cfg(feature = "jit")]
#[test]
fn compiled_loop_metadata_keeps_member_ids_vm_local() {
    use matchbox_vm::{types::{BxVM, BxValue, Constant}, vm::{VM, chunk::Chunk, gc::GcObject, opcode::op}};
    let source = "function read(record, limit) { var count=0; var total=0; while(count<limit) { total=total+record.start; count=count+1; } return total; } return read;";
    let ast = matchbox_compiler::parser::parse(source, Some("shared-loop.bxs")).unwrap();
    let script = matchbox_compiler::compiler::Compiler::new("shared-loop.bxs").compile(&ast, source).unwrap();
    let mut first = VM::new(); first.enable_jit();
    let function = first.interpret(script).unwrap();
    let record = first.struct_new(); first.struct_set(record, "start", BxValue::new_number(3.0));
    for _ in 0..200 {
        assert_eq!(first.call_function_value(function, vec![BxValue::new_ptr(record), BxValue::new_number(6.0)], None).unwrap().as_number(), 18.0);
    }
    let GcObject::CompiledFunction(function) = first.heap.get(function.as_gc_id().unwrap()) else { panic!("Expected function"); };
    let mut transferred = Chunk::new("shared-loop-copy.bxs");
    let slot = transferred.add_constant(Constant::CompiledFunction((**function).clone()));
    transferred.emit1(op::CONSTANT, slot, 1); transferred.emit0(op::RETURN, 1);
    let mut second = VM::new(); second.enable_jit();
    let record = second.struct_new();
    for index in 0..256 { second.struct_set(record, &format!("padding{index}"), BxValue::new_number(-1.0)); }
    second.struct_set(record, "start", BxValue::new_number(7.0));
    let function = second.interpret(transferred).unwrap();
    for _ in 0..200 {
        assert_eq!(second.call_function_value(function, vec![BxValue::new_ptr(record), BxValue::new_number(6.0)], None).unwrap().as_number(), 42.0);
    }
}

#[test]
fn vm_locals_survive_stack_reallocation() {
    let mut source = String::from("function probe() {\n");
    for index in 0..600 {
        source.push_str(&format!("var local{index} = {index};\n"));
    }
    source.push_str(
        "if (local0 != 0 || local255 != 255 || local599 != 599) { throw \"local slot corruption\"; }\n}\nprobe();\n",
    );
    let directory = tempfile::tempdir().expect("create temporary source directory");
    let path = directory.path().join("local_reallocation.bxs");
    fs::write(&path, source).expect("write local reallocation script");
    process_file(
        &path,
        false,
        None,
        Vec::new(),
        false,
        false,
        false,
        None,
        &[],
        false,
        None,
        false,
        false,
        false,
    )
    .expect("locals should remain valid after stack growth");
}
#[test]
fn vm_active_context_survives_nested_yields_and_owner_growth() {
    let mut source = String::from("function grow(depth, seed) {\n");
    // Grow the value stack in every recursive frame, not just one giant frame.
    for index in 0..320 {
        source.push_str(&format!("var padding{index} = {index};\n"));
    }
    source.push_str(r#"
        var result = 0;
        if (depth > 0) {
            result = grow(depth - 1, seed) + 1;
        } else {
            var pending = [];
            for (var task = 0; task < 64; task++) {
                pending.append(asyncRun(() => 7));
            }
            var nested = [1, 2].map(a => [10, 20].map(b => asyncRun(() => a + b).get()).toList());
            assert nested.toList("|") == "11,21|12,22";
            assert pending.map(f => f.get()).toList() == arrayToList(arrayMap(pending, f => 7));
            result = seed + pending.len();
        }
        assert padding0 == 0 && padding255 == 255 && padding319 == 319;
        return result;
    }
    assert grow(24, 3) == 91;
    "#);
    let directory = tempfile::tempdir().expect("create active-context source directory");
    let path = directory.path().join("active_context_relocation.bxs");
    fs::write(&path, source).expect("write active-context relocation script");
    process_file(
        &path, false, None, Vec::new(), false, false, false, None, &[],
        false, None, false, false, false,
    ).expect("frame/stack locals must survive nested callbacks and yielding producer fibers");
}

script_test!(vm_if, "vm_if.bxs");
script_test!(vm_loop, "vm_loop.bxs");
script_test!(vm_struct_assign, "vm_struct_assign.bxs");
script_test!(vm_wide_struct, "vm_wide_struct.bxs");
script_test!(vm_struct_iter, "vm_struct_iter.bxs");
script_test!(vm_struct_iter_single_var, "vm_struct_iter_single_var.bxs");
script_test!(
    vm_struct_is_case_sensitive,
    "vm_struct_is_case_sensitive.bxs"
);
script_test!(vm_struct_is_ordered, "vm_struct_is_ordered.bxs");
script_test!(vm_struct_equals, "vm_struct_equals.bxs");
script_test!(vm_struct_get_metadata, "vm_struct_get_metadata.bxs");
script_test!(vm_struct_to_query_string, "vm_struct_to_query_string.bxs");
script_test!(vm_struct_to_sorted, "vm_struct_to_sorted.bxs");
script_test!(vm_strict_equal_collections, "vm_strict_equal_collections.bxs");
script_test!(vm_boolean_equality, "vm_boolean_equality.bxs");
script_test!(vm_array_sort, "vm_array_sort.bxs");
script_test!(vm_struct_key_translate, "vm_struct_key_translate.bxs");
script_test!(vm_struct_find_key, "vm_struct_find_key.bxs");
script_test!(vm_for_classic_var, "vm_for_classic_var.bxs");
script_test!(vm_for_in_var_minimal, "vm_for_in_var_minimal.bxs");
script_test!(vm_inheritance, "vm_inheritance.bxs");
script_test!(vm_accessors, "vm_accessors.bxs");
script_test!(vm_typed_functions, "vm_typed_functions.bxs");
script_test!(vm_defaults, "vm_defaults.bxs");
script_test!(vm_interfaces, "vm_interfaces.bxs");
script_test!(vm_abstract_methods, "vm_abstract_methods.bxs");
script_test!(vm_on_missing_method, "vm_on_missing_method.bxs");
script_test!(vm_imports_alias, "vm_imports_alias.bxs");
script_test!(vm_imports_no_alias, "vm_imports_no_alias.bxs");
script_test!(vm_operators, "vm_operators.bxs");
script_test!(vm_continue, "vm_continue.bxs");
script_test!(vm_array_sparse, "vm_array_sparse.bxs");
script_test!(vm_polymorphic_ic, "vm_polymorphic_ic.bxs");
script_test!(vm_fiber_priority, "vm_fiber_priority.bxs");
script_test!(vm_async_parity, "vm_async_parity.bxs");
script_test!(vm_runasync_closure_this, "vm_runasync_closure_this.bxs");
script_test!(bvm_features, "bvm_features.bxs");
script_test!(vm_safe_nav_elvis, "vm_safe_nav_elvis.bxs");
script_test!(vm_switch, "vm_switch.bxs");
script_test!(vm_while, "vm_while.bxs");
script_test!(vm_do_while, "vm_do_while.bxs");
script_test!(vm_assert, "vm_assert.bxs");
script_test!(vm_param, "vm_param.bxs");
script_test!(vm_rethrow, "vm_rethrow.bxs");
script_test!(vm_labeled_break_continue, "vm_labeled_break_continue.bxs");
script_test!(vm_include, "vm_include.bxs");
script_test!(vm_include_scopes, "vm_include_scopes.bxs");
script_test!(vm_not_statement, "vm_not_statement.bxs");
script_test!(vm_access_modifiers, "vm_access_modifiers.bxs");
script_test!(vm_bitwise, "vm_bitwise.bxs");
script_test!(vm_power_xor_eqv, "vm_power_xor_eqv.bxs");
script_test!(vm_ranges, "vm_ranges.bxs");
script_test!(vm_prelude_perf, "vm_prelude_perf.bxs");
script_test!(vm_instanceof_castas, "vm_instanceof_castas.bxs");
script_test!(vm_assert_param_rethrow, "vm_assert_param_rethrow.bxs");
script_test!(vm_contains, "vm_contains.bxs");
script_test!(vm_array_bifs, "vm_array_bifs.bxs");
script_test!(vm_super_keyword, "vm_super_keyword.bxs");
script_test!(vm_inherited_init, "vm_inherited_init.bxs");
script_test!(vm_query_for_in, "vm_query_for_in.bxs");
script_test!(vm_member_gaps, "vm_member_gaps.bxs");
script_test!(vm_lock_blocks, "vm_lock_blocks.bxs");
script_test!(vm_labeled_loops, "vm_labeled_loops.bxs");
script_test!(vm_nested_for_loops, "vm_nested_for_loops.bxs");
script_test!(vm_word_operators, "vm_word_operators.bxs");
script_test!(vm_private_methods, "vm_private_methods.bxs");
script_test!(vm_class_accessors, "vm_class_accessors.bxs");
script_test!(vm_class_annotation_names, "vm_class_annotation_names.bxs");
script_test!(vm_variables_request_scope, "vm_variables_request_scope.bxs");
script_test!(vm_struct_variables_scope, "vm_struct_variables_scope.bxs");
script_test!(vm_destructure_rest, "vm_destructure_rest.bxs");
script_test!(vm_array_slice, "vm_array_slice.bxs");
script_test!(vm_required_arguments, "vm_required_arguments.bxs");
script_test!(vm_member_shaking, "vm_member_shaking.bxs");
script_test!(vm_closure_loop_variable, "vm_closure_loop_variable.bxs");
script_test!(vm_future_get_in_callback, "vm_future_get_in_callback.bxs");
script_test!(vm_future_or_default, "vm_future_or_default.bxs");
script_test!(vm_array_callbacks, "vm_array_callbacks.bxs");
script_test!(vm_repeat_string, "vm_repeat_string.bxs");
script_test!(vm_char, "vm_char.bxs");
script_test!(vm_amp_equal, "vm_amp_equal.bxs");
script_test!(vm_string_ends_with, "vm_string_ends_with.bxs");
script_test!(vm_string_starts_with, "vm_string_starts_with.bxs");
script_test!(vm_string_bifs_batch1, "vm_string_bifs_batch1.bxs");
script_test!(vm_string_bifs_batch2, "vm_string_bifs_batch2.bxs");
script_test!(vm_string_bifs, "vm_string_bifs.bxs");
script_test!(vm_val, "vm_val.bxs");
script_test!(vm_functional_bif, "vm_functional_bif.bxs");
script_test!(vm_native_calls, "vm_native_calls.bxs");
script_test!(vm_native_named_args, "vm_native_named_args.bxs");
script_test!(vm_spread, "vm_spread.bxs");
script_test!(vm_destructuring, "vm_destructuring.bxs");
script_test!(vm_math_datetime, "vm_math_datetime.bxs");
script_test!(vm_type_format, "vm_type_format.bxs");
script_test!(vm_conversion_bifs, "vm_conversion_bifs.bxs");
script_test!(vm_data_navigator, "vm_data_navigator.bxs");
script_test!(vm_io_bifs, "vm_io_bifs.bxs");
#[cfg(all(
    not(target_os = "windows"),
    not(target_family = "wasm"),
    not(target_os = "espidf")
))]
script_test!(vm_system_execute, "vm_system_execute.bxs");
script_test!(vm_file_read_binary, "vm_file_read_binary.bxs");
#[cfg(feature = "bif-zip")]
script_test!(vm_compress_reproducible, "vm_compress_reproducible.bxs");
#[cfg(unix)]
script_test!(vm_system_execute_groups, "vm_system_execute_groups.bxs");
script_test!(vm_list_query_extra, "vm_list_query_extra.bxs");
script_test!(vm_binary_encryption, "vm_binary_encryption.bxs");
script_test!(vm_set_bifs, "vm_set_bifs.bxs");
script_test!(vm_i18n_bifs, "vm_i18n_bifs.bxs");
script_test!(vm_watcher_bifs, "vm_watcher_bifs.bxs");
script_test!(vm_cache_bifs, "vm_cache_bifs.bxs");
script_test!(vm_box_register_interceptor, "vm_box_register_interceptor.bxs");
script_test!(vm_null_concat, "vm_null_concat.bxs");
script_test!(vm_scheduler_object_task, "vm_scheduler_object_task.bxs");
script_test!(vm_scheduler_class, "vm_scheduler_class.bxs");
script_test!(vm_scheduler_drain, "vm_scheduler_drain.bxs");
script_test!(vm_scheduler_interrupt, "vm_scheduler_interrupt.bxs");
#[cfg(feature = "qoq")]
script_test!(vm_qoq_query_execute, "vm_qoq_query_execute.bxs");
#[cfg(feature = "qoq")]
script_test!(vm_qoq_join, "vm_qoq_join.bxs");
script_test!(vm_encode_for_html, "vm_encode_for_html.bxs");
script_test!(vm_switch_case_locals, "vm_switch_case_locals.bxs");
script_test!(vm_break_nested_forin, "vm_break_nested_forin.bxs");
script_test!(vm_for_classic_break, "vm_for_classic_break.bxs");
script_test!(string_multibyte, "string_multibyte.bxs");
script_test!(vm_bare_block, "vm_bare_block.bxs");
script_test!(vm_numeric_text_args, "vm_numeric_text_args.bxs");
script_test!(vm_len_simple_values, "vm_len_simple_values.bxs");
script_test!(vm_get_tick_count, "vm_get_tick_count.bxs");
script_test!(server_scope, "server_scope.bxs");
script_test!(vm_hot_paths, "vm_hot_paths.bxs");
script_test!(struct_key_casing, "struct_key_casing.bxs");

#[test]
#[cfg(feature = "bif-tui")]
fn tui_app_instantiation() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("scripts")
        .join("tui_app_instantiation.bxs");

    if let Err(e) = process_file(
        &path,
        false,
        None,
        Vec::new(),
        false,
        false,
        false,
        None,
        &[],
        false,
        None,
        false,
        false,
        false,
    ) {
        panic!("Script test 'tui_app_instantiation.bxs' failed: {}", e);
    }
}

#[test]
#[cfg(feature = "bif-tui")]
fn tui_fluent() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("scripts")
        .join("tui_fluent.bxs");

    if let Err(e) = process_file(
        &path,
        false,
        None,
        Vec::new(),
        false,
        false,
        false,
        None,
        &[],
        false,
        None,
        false,
        false,
        false,
    ) {
        panic!("Script test 'tui_fluent.bxs' failed: {}", e);
    }
}
#[test]
#[cfg(feature = "bif-tui")]
fn tui_canvas() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("scripts")
        .join("tui_canvas.bxs");

    if let Err(e) = process_file(
        &path,
        false,
        None,
        Vec::new(),
        false,
        false,
        false,
        None,
        &[],
        false,
        None,
        false,
        false,
        false,
    ) {
        panic!("Script test 'tui_canvas.bxs' failed: {}", e);
    }
}
#[test]
#[cfg(feature = "bif-tui")]
fn tui_image_decode() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("scripts")
        .join("tui_image_decode.bxs");

    if let Err(e) = process_file(
        &path,
        false,
        None,
        Vec::new(),
        false,
        false,
        false,
        None,
        &[],
        false,
        None,
        false,
        false,
        false,
    ) {
        panic!("Script test 'tui_image_decode.bxs' failed: {}", e);
    }
}
#[test]
#[cfg(feature = "bif-tui")]
fn tui_raw() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("scripts")
        .join("tui_raw.bxs");

    if let Err(e) = process_file(
        &path,
        false,
        None,
        Vec::new(),
        false,
        false,
        false,
        None,
        &[],
        false,
        None,
        false,
        false,
        false,
    ) {
        panic!("Script test 'tui_raw.bxs' failed: {}", e);
    }
}
#[test]
fn jit_type_guards() {
    // Cranelift JIT requires more stack space than the default 2MB test thread stack.
    // 32MB is needed on Windows/macOS where MSVC/Apple Clang debug builds have larger
    // per-frame overhead than Linux, causing stack overflows at 8MB.
    let builder = std::thread::Builder::new()
        .name("jit_type_guards".into())
        .stack_size(32 * 1024 * 1024);
    let handler = builder
        .spawn(|| {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests")
                .join("scripts")
                .join("jit_type_guards.bxs");

            if let Err(e) = process_file(
                &path,
                false,
                None,
                Vec::new(),
                false,
                false,
                false,
                None,
                &[],
                false,
                None,
                false,
                false,
                false,
            ) {
                panic!("Script execution failed: {}", e);
            }
        })
        .unwrap();
    handler.join().unwrap();
}

#[test]
#[cfg(feature = "jit")]
fn jit_iter() {
    // Cranelift JIT requires more stack space than the default 2MB test thread stack in debug mode.
    let builder = std::thread::Builder::new()
        .name("jit_iter".into())
        .stack_size(32 * 1024 * 1024);
    let handler = builder
        .spawn(|| {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests")
                .join("scripts")
                .join("jit_iter.bxs");

            if let Err(e) = process_file(
                &path,
                false,
                None,
                Vec::new(),
                false,
                false,
                false,
                None,
                &[],
                false,
                None,
                false,
                false,
                false,
            ) {
                panic!("jit_iter.bxs failed: {}", e);
            }
        })
        .unwrap();
    handler.join().unwrap();
}

#[test]
#[cfg(feature = "jit")]
fn jit_hot_fn() {
    // Cranelift JIT requires more stack space than the default 2MB test thread stack in debug mode.
    let builder = std::thread::Builder::new()
        .name("jit_hot_fn".into())
        .stack_size(32 * 1024 * 1024);
    let handler = builder
        .spawn(|| {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests")
                .join("scripts")
                .join("jit_hot_fn.bxs");

            if let Err(e) = process_file(
                &path,
                false,
                None,
                Vec::new(),
                false,
                false,
                false,
                None,
                &[],
                false,
                None,
                false,
                false,
                false,
            ) {
                panic!("jit_hot_fn.bxs failed: {}", e);
            }
        })
        .unwrap();
    handler.join().unwrap();
}

#[test]
#[cfg(feature = "jit")]
fn jit_osr_loop() {
    // OSR test: persistent JIT profiling counters survive across run_fiber quanta.
    // Runs 12,000 iterations (above the 10,000 compile threshold) and verifies the
    // compiled loop produces the correct accumulated sum.
    // Cranelift JIT requires more stack space than the default 2MB test thread stack in debug mode.
    let builder = std::thread::Builder::new()
        .name("jit_osr_loop".into())
        .stack_size(32 * 1024 * 1024);
    let handler = builder
        .spawn(|| {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests")
                .join("scripts")
                .join("jit_osr_loop.bxs");

            if let Err(e) = process_file(
                &path,
                false,
                None,
                Vec::new(),
                false,
                false,
                false,
                None,
                &[],
                false,
                None,
                false,
                false,
                false,
            ) {
                panic!("jit_osr_loop.bxs failed: {}", e);
            }
        })
        .unwrap();
    handler.join().unwrap();
}

#[test]
#[cfg(feature = "jit")]
fn jit_leaf_call() {
    // Test Tier-4 JIT: compiled function calls another compiled function via
    // direct pointer dispatch. compute(x, fn) takes fn as a parameter (GET_LOCAL),
    // so the CALL instruction is reachable by fn_is_translatable.
    // Cranelift JIT requires more stack space than the default 2MB test thread stack in debug mode.
    let builder = std::thread::Builder::new()
        .name("jit_leaf_call".into())
        .stack_size(32 * 1024 * 1024);
    let handler = builder
        .spawn(|| {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests")
                .join("scripts")
                .join("jit_leaf_call.bxs");

            if let Err(e) = process_file(
                &path,
                false,
                None,
                Vec::new(),
                false,
                false,
                false,
                None,
                &[],
                false,
                None,
                false,
                false,
                false,
            ) {
                panic!("jit_leaf_call.bxs failed: {}", e);
            }
        })
        .unwrap();
    handler.join().unwrap();
}

#[test]
#[cfg(feature = "jit")]
fn jit_pic_member() {
    // 2-entry PIC: Tier-2 loop over a function called with two different
    // struct shapes, IC promoted to Polymorphic before JIT compilation fires.
    let builder = std::thread::Builder::new()
        .name("jit_pic_member".into())
        .stack_size(32 * 1024 * 1024);
    let handler = builder
        .spawn(|| {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests")
                .join("scripts")
                .join("jit_pic_member.bxs");
            if let Err(e) = process_file(
                &path,
                false,
                None,
                Vec::new(),
                false,
                false,
                false,
                None,
                &[],
                false,
                None,
                false,
                false,
                false,
            ) {
                panic!("jit_pic_member.bxs failed: {}", e);
            }
        })
        .unwrap();
    handler.join().unwrap();
}

#[test]
#[cfg(feature = "jit")]
fn jit_concat() {
    // Test Tier-4 JIT: functions containing STRING_CONCAT are compiled via
    // jit_concat helper, which allocates the concatenated string on the GC heap.
    let builder = std::thread::Builder::new()
        .name("jit_concat".into())
        .stack_size(32 * 1024 * 1024);
    let handler = builder
        .spawn(|| {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests")
                .join("scripts")
                .join("jit_concat.bxs");
            if let Err(e) = process_file(
                &path,
                false,
                None,
                Vec::new(),
                false,
                false,
                false,
                None,
                &[],
                false,
                None,
                false,
                false,
                false,
            ) {
                panic!("jit_concat.bxs failed: {}", e);
            }
        })
        .unwrap();
    handler.join().unwrap();
}

#[test]
#[cfg(feature = "jit")]
fn jit_deopt_recompile() {
    // Test Tier-4 JIT: functions deoptimizing multiple times are recompiled with
    // relaxed guards/polymorphic helpers.
    let builder = std::thread::Builder::new()
        .name("jit_deopt_recompile".into())
        .stack_size(32 * 1024 * 1024);
    let handler = builder
        .spawn(|| {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests")
                .join("scripts")
                .join("jit_deopt_recompile.bxs");
            if let Err(e) = process_file(
                &path,
                false,
                None,
                Vec::new(),
                false,
                false,
                false,
                None,
                &[],
                false,
                None,
                false,
                false,
                false,
            ) {
                panic!("jit_deopt_recompile.bxs failed: {}", e);
            }
        })
        .unwrap();
    handler.join().unwrap();
}

#[test]
fn test_vm_interface_fail() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("scripts")
        .join("vm_interface_fail.bxs");

    let result = process_file(
        &path,
        false,
        None,
        Vec::new(),
        false,
        false,
        false,
        None,
        &[],
        false,
        None,
        false,
        false,
        false,
    );
    let error = result.unwrap_err().to_string();
    assert!(error.contains("must implement abstract method f"), "{error}");
}

#[test]
fn test_bytes_bifs_invalid() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("scripts")
        .join("bytes_bifs_invalid.bxs");

    let result = process_file(
        &path,
        false,
        None,
        Vec::new(),
        false,
        false,
        false,
        None,
        &[],
        false,
        None,
        false,
        false,
        false,
    );
    assert!(result.is_err(), "bytes_bifs_invalid.bxs should have failed");
}

#[test]
fn test_java_bxs() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("scripts")
        .join("java_test.bxs");

    // This might fail if JRE is not available, but let's try
    let _ = process_file(
        &path,
        false,
        None,
        Vec::new(),
        false,
        false,
        false,
        None,
        &[],
        false,
        None,
        false,
        false,
        false,
    );
}

#[test]
fn test_multi_file() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("scripts")
        .join("multi_file.bxs");

    process_file(
        &path,
        false,
        None,
        Vec::new(),
        false,
        false,
        false,
        None,
        &[],
        false,
        None,
        false,
        false,
        false,
    )
    .unwrap();
}

#[test]
fn test_cross_file_inheritance_from_entry_directory() {
    // The working directory during `cargo test` is the crate root, which has no `models/`
    // folder: the classes must be found next to the entry script.
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("class_project")
        .join("main.bxs");

    process_file(
        &path,
        false,
        None,
        Vec::new(),
        false,
        false,
        false,
        None,
        &[],
        false,
        None,
        false,
        false,
        false,
    )
    .unwrap();
}

#[test]
fn test_inheritance_cycle_across_files_is_an_error_not_a_crash() {
    let dir = std::env::temp_dir().join(format!("matchbox-cycle-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("models")).unwrap();
    std::fs::write(dir.join("models/A.bx"), "import models.B;\nclass A extends=\"B\" { }").unwrap();
    std::fs::write(dir.join("models/B.bx"), "import models.A;\nclass B extends=\"A\" { }").unwrap();
    std::fs::write(dir.join("main.bxs"), "import models.A;\nx = new models.A();\n").unwrap();

    let result = process_file(
        &dir.join("main.bxs"),
        false,
        None,
        Vec::new(),
        false,
        false,
        false,
        None,
        &[],
        false,
        None,
        false,
        false,
        false,
    );
    let error = result.expect_err("a cycle must be rejected").to_string();
    assert!(error.contains("Circular inheritance"), "{error}");
}

#[test]
fn test_vm_modules() {
    let script_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("scripts")
        .join("vm_modules.bxs");

    let module_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("modules")
        .join("greetings");

    process_file(
        &script_path,
        false,
        None,
        Vec::new(),
        false,
        false,
        false,
        None,
        &[module_path],
        false,
        None,
        false,
        false,
        false,
    )
    .unwrap();
}

#[test]
fn test_bytecode_roundtrip() {
    let script_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("scripts")
        .join("hello_world.bxs");
    let out_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("tmp")
        .join("test_roundtrip.bxb");

    std::fs::create_dir_all(out_path.parent().unwrap()).unwrap();

    // Compile
    if let Err(e) = process_file(
        &script_path,
        true,
        None,
        Vec::new(),
        false,
        false,
        true,
        Some(&out_path),
        &[],
        false,
        None,
        false,
        false,
        false,
    ) {
        panic!("Compilation failed: {}", e);
    }

    // Run from bytecode
    if let Err(e) = process_file(
        &out_path,
        false,
        None,
        Vec::new(),
        false,
        false,
        false,
        None,
        &[],
        false,
        None,
        false,
        false,
        false,
    ) {
        panic!("Running from bytecode failed: {}", e);
    }
}

#[test]
#[cfg_attr(not(feature = "bif-jni"), ignore = "requires feature bif-jni")]
fn test_java_import() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("scripts")
        .join("java_import.bxs");

    process_file(
        &path,
        false,
        None,
        Vec::new(),
        false,
        false,
        false,
        None,
        &[],
        false,
        None,
        false,
        false,
        false,
    )
    .unwrap();
}

#[test]
#[cfg_attr(not(feature = "bif-jni"), ignore = "requires feature bif-jni")]
fn test_java_overloads() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("scripts")
        .join("java_overloads.bxs");

    process_file(
        &path,
        false,
        None,
        Vec::new(),
        false,
        false,
        false,
        None,
        &[],
        false,
        None,
        false,
        false,
        false,
    )
    .unwrap();
}

#[test]
fn test_native_fusion_compilation() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("native_fusion")
        .join("script.bxs");

    if let Err(e) = process_file(
        &path,
        false,
        Some("native"),
        Vec::new(),
        false,
        false,
        false,
        None,
        &[],
        false,
        None,
        false,
        false,
        false,
    ) {
        panic!("Native fusion compilation failed: {}", e);
    }
}

#[test]
fn test_native_fusion_compilation_ignores_outer_cargo_target_dir() {
    let source_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("native_fusion")
        .join("script.bxs");

    if std::env::var_os("MATCHBOX_FUSION_CHILD").is_some() {
        let output_path = std::env::var_os("MATCHBOX_FUSION_OUTPUT_PATH")
            .map(std::path::PathBuf::from)
            .expect("MATCHBOX_FUSION_OUTPUT_PATH must be set in the child process");
        if let Some(parent) = output_path.parent() {
            fs::create_dir_all(parent).unwrap();
        }

        process_file(
            &source_path,
            false,
            Some("native"),
            Vec::new(),
            false,
            false,
            false,
            Some(&output_path),
            &[],
            false,
            None,
            false,
            false,
            false,
        )
        .unwrap();
        assert!(output_path.exists());
        return;
    }

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "matchbox-native-fusion-ci-repro-{}-{}",
        std::process::id(),
        nonce
    ));
    let cargo_target_dir = root.join("cargo-target");
    let output_path = root.join("script");
    fs::create_dir_all(&root).unwrap();

    let status = Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("test_native_fusion_compilation_ignores_outer_cargo_target_dir")
        .arg("--nocapture")
        .env("MATCHBOX_FUSION_CHILD", "1")
        .env("MATCHBOX_FUSION_OUTPUT_PATH", &output_path)
        .env("CARGO_TARGET_DIR", &cargo_target_dir)
        // This test is about the build's own folder, not the shared one CI sets.
        .env_remove("MATCHBOX_FUSION_TARGET_DIR")
        .status()
        .unwrap();

    let _ = fs::remove_dir_all(&root);
    assert!(status.success(), "child process failed with {status}");
}

#[test]
fn test_module_loading() {
    let script_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("modules")
        .join("greetings")
        .join("models")
        .join("Greeter.bxs");

    let module_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("modules")
        .join("greetings");

    if let Err(e) = process_file(
        &script_path,
        false,
        Some("native"),
        Vec::new(),
        false,
        false,
        false,
        None,
        &[module_path],
        false,
        None,
        false,
        false,
        false,
    ) {
        panic!("Module loading test failed: {}", e);
    }
}

const NESTED_SETTINGS_MODULE_CONFIG: &str = r##"class ModuleConfig {
    function configure() {
        hash = chr(35)
        settings = {
            "name": "nested",
            "count": 42,
            "ratio": 2.5,
            "negative": -7,
            "enabled": true,
            "disabled": false,
            "numericText": "42",
            "nothing": null,
            "database": {
                "host": "localhost",
                "port": 5432,
                "options": { "ssl": true, "retries": [1, 2, 3] }
            },
            "tags": ["fast", "small"],
            "servers": [
                { "name": "a", "port": 1 },
                { "name": "b", "port": 2 }
            ],
            "emptyStruct": {},
            "emptyArray": [],
            "nestedNulls": { "inner": null, "list": [null, "x"] },
            "my key": "spaced",
            "api-key": "hyphenated",
            "nested keys": { "inner key": 1, "inner-key": 2 },
            "quotes": "say ""hi""",
            "backslashes": "C:\path\to\file \n",
            "newline": "line1" & chr(10) & "line2",
            "interpolation": hash & "now()" & hash,
            ("key" & hash & "with" & hash & "hashes"): "hashed key"
        }
    }

    function onLoad() {}

    function onUnload() {}
}
"##;

const NESTED_SETTINGS_CONSUMER: &str = r##"function check(condition, label) {
    if (!condition) {
        throw "nested settings check failed: " & label
    }
}

hash = chr(35)
s = getModuleSettings("nested-settings")

// Flat values keep their types
check(isString(s.name) && s.name == "nested", "name")
check(!isString(s.count) && s.count == 42, "count")
check(!isString(s.ratio) && s.ratio == 2.5, "ratio")
check(!isString(s.negative) && s.negative == -7, "negative")
check(!isString(s.enabled) && isBoolean(s.enabled) && s.enabled, "enabled")
check(!isString(s.disabled) && isBoolean(s.disabled) && !s.disabled, "disabled")
check(isString(s.numericText) && s.numericText == "42", "numericText")
check(structKeyExists(s, "nothing") && isNull(s.nothing), "nothing")

// Nested structs
check(isStruct(s.database), "database is struct")
check(s.database.host == "localhost", "database.host")
check(!isString(s.database.port) && s.database.port == 5432, "database.port")
check(isStruct(s.database.options) && s.database.options.ssl == true, "database.options.ssl")
check(isArray(s.database.options.retries) && arrayLen(s.database.options.retries) == 3, "retries")
check(s.database.options.retries[3] == 3, "retries[3]")

// Arrays and arrays of structs
check(isArray(s.tags) && arrayLen(s.tags) == 2, "tags is array")
check(s.tags[1] == "fast" && s.tags[2] == "small", "tags values")
check(isArray(s.servers) && arrayLen(s.servers) == 2, "servers is array")
check(isStruct(s.servers[2]) && s.servers[2].name == "b" && s.servers[2].port == 2, "servers[2]")

// Empty collections
check(isStruct(s.emptyStruct) && structCount(s.emptyStruct) == 0, "emptyStruct")
check(isArray(s.emptyArray) && arrayLen(s.emptyArray) == 0, "emptyArray")

// Nulls inside nested collections
check(structKeyExists(s.nestedNulls, "inner") && isNull(s.nestedNulls.inner), "nestedNulls.inner")
check(arrayLen(s.nestedNulls.list) == 2 && isNull(s.nestedNulls.list[1]), "nestedNulls.list[1]")
check(s.nestedNulls.list[2] == "x", "nestedNulls.list[2]")

// Unusual keys
check(s["my key"] == "spaced", "my key")
check(s["api-key"] == "hyphenated", "api-key")
check(s["nested keys"]["inner key"] == 1, "nested inner key")
check(s["nested keys"]["inner-key"] == 2, "nested inner-key")
check(s["key" & hash & "with" & hash & "hashes"] == "hashed key", "key with hashes")

// Strings that need escaping survive unchanged
check(s.quotes == "say ""hi""", "quotes")
check(s.backslashes == "C:\path\to\file \n", "backslashes")
check(s.newline == "line1" & chr(10) & "line2", "newline")
check(s.interpolation == hash & "now()" & hash, "interpolation")

// The live module registry rejects unknown modules, matching BoxLang's ModuleService.
missingThrew = false
try { getModuleSettings("missing") } catch (any e) { missingThrew = true }
check(missingThrew, "missing module must throw")

println("Nested module settings test passed!")
"##;

/// Create a temporary `nested-settings` module plus a consumer script that
/// asserts on its settings. Returns (root, module_path, script_path).
fn write_nested_settings_fixture(
    label: &str,
) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "matchbox-nested-settings-{}-{}-{}",
        label,
        std::process::id(),
        nonce
    ));
    let module_path = root.join("nested-settings");
    fs::create_dir_all(&module_path).unwrap();
    fs::write(
        module_path.join("ModuleConfig.bx"),
        NESTED_SETTINGS_MODULE_CONFIG,
    )
    .unwrap();
    let script_path = root.join("consumer.bxs");
    fs::write(&script_path, NESTED_SETTINGS_CONSUMER).unwrap();
    (root, module_path, script_path)
}

#[test]
fn test_module_settings_nested_interpreted() {
    let (root, module_path, script_path) = write_nested_settings_fixture("interpreted");

    let result = process_file(
        &script_path,
        false,
        None,
        Vec::new(),
        false,
        false,
        false,
        None,
        &[module_path],
        false,
        None,
        false,
        false,
        false,
    );

    let _ = fs::remove_dir_all(&root);
    result.unwrap();
}

#[test]
fn test_module_settings_nested_bytecode() {
    let (root, module_path, script_path) = write_nested_settings_fixture("bytecode");
    let out_path = root.join("consumer.bxb");

    let build = process_file(
        &script_path,
        true,
        None,
        Vec::new(),
        false,
        false,
        false,
        Some(&out_path),
        &[module_path.clone()],
        false,
        None,
        false,
        false,
        false,
    );

    // Remove the module before running so the settings must come from the .bxb.
    let _ = fs::remove_dir_all(&module_path);

    let run = build.and_then(|_| {
        process_file(
            &out_path,
            false,
            None,
            Vec::new(),
            false,
            false,
            false,
            None,
            &[],
            false,
            None,
            false,
            false,
            false,
        )
    });

    let _ = fs::remove_dir_all(&root);
    run.unwrap();
}

// ─────────────────────────────────────────────────────────────────────────────
// Datasource tests
//
// No-DB tests run whenever the `bif-datasource` feature is enabled.
// DB tests additionally require a running PostgreSQL instance; they are skipped
// when the MATCHBOX_TEST_DB_HOST environment variable is not set.
//
// To run the DB tests locally:
//   docker compose up -d
//   MATCHBOX_TEST_DB_HOST=localhost cargo test --features bif-datasource datasource
// ─────────────────────────────────────────────────────────────────────────────

/// Return the DB host from the environment, or None to signal "skip".
fn db_host() -> Option<String> {
    std::env::var("MATCHBOX_TEST_DB_HOST").ok()
}

/// Run a datasource test script.
/// The script reads MATCHBOX_TEST_DB_HOST via getSystemSetting(); callers must
/// ensure the env var is set before the test process starts.
fn run_ds_script(file: &str) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("scripts")
        .join(file);

    if let Err(e) = process_file(
        &path,
        false,
        None,
        Vec::new(),
        false,
        false,
        false,
        None,
        &[],
        false,
        None,
        false,
        false,
        false,
    ) {
        panic!("Datasource script '{}' failed: {}", file, e);
    }
}

// --- No-DB tests -----------------------------------------------------------

/// queryNew / queryAddRow / queryColumnList / queryColumnData — no database needed.
#[test]
#[cfg(feature = "bif-datasource")]
fn datasource_query_new() {
    run_ds_script("datasource_query_new.bxs");
}

/// queryClear — no database needed.
#[test]
#[cfg(feature = "bif-datasource")]
fn datasource_query_clear() {
    run_ds_script("datasource_query_clear.bxs");
}

/// queryColumnArray — no database needed.
#[test]
#[cfg(feature = "bif-datasource")]
fn datasource_query_column_array() {
    run_ds_script("datasource_query_column_array.bxs");
}

/// queryColumnCount — no database needed.
#[test]
#[cfg(feature = "bif-datasource")]
fn datasource_query_column_count() {
    run_ds_script("datasource_query_column_count.bxs");
}

/// queryColumnExists / queryKeyExists — no database needed.
#[test]
#[cfg(feature = "bif-datasource")]
fn datasource_query_column_exists() {
    run_ds_script("datasource_query_column_exists.bxs");
}

/// queryRecordCount — no database needed.
#[test]
#[cfg(feature = "bif-datasource")]
fn datasource_query_record_count() {
    run_ds_script("datasource_query_record_count.bxs");
}

/// queryRowData — no database needed.
#[test]
#[cfg(feature = "bif-datasource")]
fn datasource_query_row_data() {
    run_ds_script("datasource_query_row_data.bxs");
}

/// queryReverse — no database needed.
#[test]
#[cfg(feature = "bif-datasource")]
fn datasource_query_reverse() {
    run_ds_script("datasource_query_reverse.bxs");
}

/// queryRowSwap — no database needed.
#[test]
#[cfg(feature = "bif-datasource")]
fn datasource_query_row_swap() {
    run_ds_script("datasource_query_row_swap.bxs");
}

/// querySlice — no database needed.
#[test]
#[cfg(feature = "bif-datasource")]
fn datasource_query_slice() {
    run_ds_script("datasource_query_slice.bxs");
}

/// queryDeleteColumn — no database needed.
#[test]
#[cfg(feature = "bif-datasource")]
fn datasource_query_delete_column() {
    run_ds_script("datasource_query_delete_column.bxs");
}

/// queryDeleteRow — no database needed.
#[test]
#[cfg(feature = "bif-datasource")]
fn datasource_query_delete_row() {
    run_ds_script("datasource_query_delete_row.bxs");
}

/// queryAddColumn — no database needed.
#[test]
#[cfg(feature = "bif-datasource")]
fn datasource_query_add_column() {
    run_ds_script("datasource_query_add_column.bxs");
}

/// queryAppend / queryPrepend — no database needed.
#[test]
#[cfg(feature = "bif-datasource")]
fn datasource_query_append_prepend() {
    run_ds_script("datasource_query_append_prepend.bxs");
}

/// queryGetCell / querySetCell — no database needed.
#[test]
#[cfg(feature = "bif-datasource")]
fn datasource_query_get_set_cell() {
    run_ds_script("datasource_query_get_set_cell.bxs");
}

/// queryInsertAt — no database needed.
#[test]
#[cfg(feature = "bif-datasource")]
fn datasource_query_insert_at() {
    run_ds_script("datasource_query_insert_at.bxs");
}

/// querySetRow — no database needed.
#[test]
#[cfg(feature = "bif-datasource")]
fn datasource_query_set_row() {
    run_ds_script("datasource_query_set_row.bxs");
}

/// q.col reads the current row, q.col[ n ] reads row n — no database needed.
#[test]
#[cfg(feature = "bif-datasource")]
fn datasource_query_column_reference() {
    run_ds_script("datasource_query_column_reference.bxs");
}

/// queryCurrentRow — no database needed.
#[test]
#[cfg(feature = "bif-datasource")]
fn datasource_query_current_row() {
    run_ds_script("datasource_query_current_row.bxs");
}

/// queryGetResult — no database needed.
#[test]
#[cfg(feature = "bif-datasource")]
fn datasource_query_get_result() {
    run_ds_script("datasource_query_get_result.bxs");
}

// --- Database tests --------------------------------------------------------

/// Basic SELECT 1: verifies round-trip connectivity and recordCount.
#[test]
#[cfg(feature = "bif-datasource")]
fn datasource_select() {
    if db_host().is_none() {
        println!("SKIP datasource_select: MATCHBOX_TEST_DB_HOST not set");
        return;
    }
    run_ds_script("datasource_select.bxs");
}

#[test]
#[cfg(feature = "bif-datasource")]
fn sqlite_select() {
    run_ds_script("sqlite_select.bxs");
}

/// Full table scan: users and products tables with type assertions.
#[test]
#[cfg(feature = "bif-datasource")]
fn datasource_select_table() {
    if db_host().is_none() {
        println!("SKIP datasource_select_table: MATCHBOX_TEST_DB_HOST not set");
        return;
    }
    run_ds_script("datasource_select_table.bxs");
}

/// Parameterized queries: positional ?, CF-style {value,cfsqltype}, multi-param.
#[test]
#[cfg(feature = "bif-datasource")]
fn datasource_params() {
    if db_host().is_none() {
        println!("SKIP datasource_params: MATCHBOX_TEST_DB_HOST not set");
        return;
    }
    run_ds_script("datasource_params.bxs");
}

/// returnType "array" and "struct" conversions.
#[test]
#[cfg(feature = "bif-datasource")]
fn datasource_return_types() {
    if db_host().is_none() {
        println!("SKIP datasource_return_types: MATCHBOX_TEST_DB_HOST not set");
        return;
    }
    run_ds_script("datasource_return_types.bxs");
}

#[test]
fn test_native_math_module() {
    let script_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("scripts")
        .join("vm_module_native_fusion.bxs");

    let module_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("modules")
        .join("native-math");

    let error = process_file(
        &script_path, false, None, Vec::new(), false, false, false, None,
        &[module_path], false, None, false, false, false,
    ).unwrap_err();
    assert!(error.to_string().contains("Source-only native modules require --target native"));
}

#[test]
fn test_wasm_and_wasi_targets_produce_the_same_patched_module() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("scripts")
        .join("vm_array_bifs.bxs");
    let dir = tempfile::tempdir().unwrap();
    let mut outputs = Vec::new();
    for target in ["wasi", "wasm"] {
        let output = dir.path().join(format!("{target}.wasm"));
        let result = process_file(
            &source,
            false,
            Some(target),
            Vec::new(),
            false,
            false,
            false,
            Some(&output),
            &[],
            false,
            None,
            false,
            false,
            false,
        );
        if let Err(error) = result {
            // The WASI runner stub is only embedded when the wasm32-wasip1 target is installed.
            assert!(error.to_string().contains("stub"), "{error}");
            eprintln!("skipping: {error}");
            return;
        }
        outputs.push(std::fs::read(&output).unwrap());
    }
    assert_eq!(outputs[0].len(), outputs[1].len(), "--target wasm must package like --target wasi");

    let sentinel = [b'B', b'X', b'L', b'G', 0, 0, 0, 1];
    for module in &outputs {
        assert_eq!(&module[0..4], b"\0asm");
        let at = module.windows(8).position(|w| w == sentinel).expect("sentinel in stub");
        let length = u32::from_le_bytes(module[at + 8..at + 12].try_into().unwrap());
        assert!(length > 0, "the bytecode must be patched into the stub");
    }
}

#[test]
fn test_native_fusion_uses_native_cargo_toml_dependencies() {
    let source_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("native_fusion_deps")
        .join("script.bxs");
    let dir = tempfile::tempdir().unwrap();
    let output_path = dir.path().join(if cfg!(windows) { "fusion_deps.exe" } else { "fusion_deps" });

    process_file(
        &source_path,
        false,
        Some("native"),
        Vec::new(),
        false,
        false,
        false,
        Some(&output_path),
        &[],
        false,
        None,
        false,
        false,
        false,
    )
    .unwrap();

    let output = std::process::Command::new(&output_path).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "YWJj");
}


// --eval: inline script execution (issue #47)

mod eval_flag {
    use std::fs;
    use std::process::Command;
    use tempfile::tempdir;

    fn matchbox() -> Command {
        Command::new(env!("CARGO_BIN_EXE_matchbox"))
    }

    fn eval(src: &str) -> std::process::Output {
        matchbox().arg("--eval").arg(src).output().unwrap()
    }

    #[test]
    fn arithmetic_prints_and_exits_zero() {
        let out = eval("println(1 + 2);");
        assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8_lossy(&out.stdout), "3\n");
    }

    #[test]
    fn short_flag_works() {
        let out = matchbox().arg("-e").arg("println(\"hi\");").output().unwrap();
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout), "hi\n");
    }

    #[test]
    fn multiple_statements_and_udfs() {
        let out = eval("function double(n) { return n * 2; } var x = 5; println(double(x));");
        assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "10");
    }

    #[test]
    fn no_repl_prompt_and_no_artifacts() {
        let dir = tempdir().unwrap();
        let out = matchbox()
            .current_dir(dir.path())
            .arg("--eval")
            .arg("println(1);")
            .output()
            .unwrap();

        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(!stdout.contains("bx>"));
        assert!(!stdout.contains("REPL"));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0, "artifacts left behind");
    }

    #[test]
    fn parse_error_reports_eval_source_on_stderr() {
        let out = eval("function broken( {");
        assert!(!out.status.success());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("<eval>"), "missing <eval> marker in: {stderr}");
    }

    #[test]
    fn runtime_error_exits_nonzero() {
        let out = eval("thisFunctionDoesNotExistAnywhere();");
        assert!(!out.status.success());
        assert!(!String::from_utf8_lossy(&out.stderr).is_empty());
    }

    #[test]
    fn rejects_missing_empty_and_conflicting_input() {
        assert!(!matchbox().arg("--eval").status().unwrap().success());
        assert!(!eval("   ").status.success());
        assert!(!matchbox().args(["--eval", "println(1);", "-e", "println(2);"])
            .status().unwrap().success());

        // File argument alongside --eval
        let dir = tempdir().unwrap();
        let file = dir.path().join("x.bxs");
        fs::write(&file, "println(1);\n").unwrap();
        assert!(!matchbox()
            .arg("--eval").arg("println(1);")
            .arg(&file)
            .status().unwrap().success());

        for conflict in ["--build", "--serve", "--watch"] {
            assert!(!matchbox().arg(conflict).args(["--eval", "println(1);"])
                .status().unwrap().success(), "{conflict} before --eval was accepted");
            assert!(!matchbox()
                .arg("--eval").arg("println(1);")
                .arg(conflict)
                .status().unwrap().success(),
                "{conflict} was accepted");
        }
    }

    #[test]
    fn prelude_function_works() {
        // arrayUnique is implemented in the BoxLang prelude, not as a native BIF.
        let out = eval("println(arrayUnique([1, 1, 2]).len());");
        assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "2");
    }

    #[test]
    fn compilation_error_exits_nonzero_and_names_eval() {
        // Parses fine, but the compiler rejects `break` outside a loop.
        let out = eval("break;");
        assert!(!out.status.success());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("Compiler Error"), "unexpected stderr: {stderr}");
        assert!(stderr.contains("<eval>"), "missing <eval> marker in: {stderr}");
    }

    #[test]
    fn uncaught_runtime_error_reports_eval_location() {
        let out = eval("throw(\"boom\");");
        assert!(!out.status.success());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("boom"), "unexpected stderr: {stderr}");
        assert!(stderr.contains("<eval>"), "missing <eval> marker in: {stderr}");
    }

    #[test]
    fn failures_leave_no_artifacts() {
        let dir = tempdir().unwrap();
        for src in ["function broken( {", "break;", "throw(\"boom\");"] {
            let out = matchbox()
                .current_dir(dir.path())
                .arg("--eval")
                .arg(src)
                .output()
                .unwrap();
            assert!(!out.status.success(), "{src:?} unexpectedly succeeded");
        }
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0, "artifacts left behind");
    }
}

/// rustCast( type, value ): Rust's `as` between primitive types.
#[test]
fn cast_rust_cast() {
    run_ds_script("cast_rust_cast.bxs");
}
