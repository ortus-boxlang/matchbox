# Path resolution

One module, `matchbox_vm::paths`, turns a path into a location. `expandPath()`, `include`, the compiler and the
native runner call it and never resolve a path themselves.

## The order

It follows BoxLang's `FileSystemUtil.expandPath` and `BaseBoxContext.includeTemplate`:

1. The path is trimmed. One leading `//` loses a slash, and every `\` becomes `/`.
2. A path with no leading `/` starts in the folder of the calling template. With no template (ad-hoc source) it
   starts at the root mapping.
3. The longest mapping whose name starts the path wins, compared case-insensitively. `/app` matches `/app/x`, not
   `/appx`.
4. An absolute path that exists is kept (`expandPath` only: `include` passes `forceRelative`, so it never takes this
   step and an absolute-looking path is looked up under the mappings and the root).
5. An `onMissingMapping` interceptor may answer in `resolvedFilePath`.
6. Anything else is taken from the root mapping (`/`), which defaults to the working folder.

`include` then classifies the file by extension. A template (`.bxm`, `.bxs`, `.bx`, `.cfm`, `.cfs`) runs in the
including task. Any other file is read and written to the output. A path with no extension that names no file also
tries `.bxs` and `.bx`. When nothing is found the error is `Include file not found: <resolved path>`.

## Who calls it

| Caller | Function |
| --- | --- |
| `expandPath()` and the native plugin capability | `paths::expand_for_vm` |
| `include path;` at run time (`include_bif`) | `paths::resolve_include_for_vm` |
| `include "literal";` at build time (the compiler) | `paths::resolve_include`, with the mappings the program runs with |

A literal include is inlined when the build finds a template. When the build finds nothing, or a file that is not a
template, the compiler emits the run time call instead, so an `onMissingMapping` interceptor can still answer and
the run time reports the error with the same message.

## The root mapping and native programs

`/` means the same thing in a program run from source and in a native binary: the `/` mapping, or else the working
folder (BoxLang's `${user-dir}`, so `boxlang script.bxs` reads `/x.bxm` from the folder it is started in, not from the
script's folder; verified against BoxLang 1.20: `expandPath( "/" )` is the working folder while `expandPath( "a" )`
and a relative `include` start in the script's folder). `matchbox_vm::templates::root_folder` is the one place that
says so.

A native build keys each packed template from that root (`/app/views/page.bxm`), not from the entry script's folder,
and a native program looks an include up under its own root mapping, so `include "/app/views/page.bxm"` finds the same
template from source and from the binary, from any working folder. A template under no root is keyed by its absolute
path (`key_for`). The entry script's folder is not `/`: an app whose entry script is `examples/app/run.bxs`, built from the folder that holds `examples/`, includes its views by `/examples/app/views/x.bxm` or by a relative path, and `/views/x.bxm` is `Include file not found` in the binary as it is from source. See [native builds](../building-and-deploying/native-builds.md).

## Who serves the packed templates

`matchbox_vm::templates::include_bif` is the one `include` of a program with no compiler, and `Application::run` hands
it the packed store (`use_packed`). Two builds produce that program from the same `Application` envelope: the plain
native runner and the Rust-fusion build (an entry folder with a `native/` module). The fusion program's generated
`main.rs` registers `include_bif` next to the module's own BIFs and carries the envelope, so a fusion program resolves
`include` in the order above and looks the resolved file up in the same packed store, with no second lookup.

`matchbox_vm::templates::include_bif` is the one `include` of a program with no compiler, and
`Application::install_packed` is the one place that hands it the packed store (and the mappings). The native runner
calls it through `Application::run`; the WASI runner (`--target wasi` and `--target wasm`) calls it for the program
patched into its embed region. Both decode the same `Application` envelope, so a WASI program resolves `include` in
the order above and then asks the same store, with no second lookup.

To check by hand: `matchbox --target wasi --output app.wasm app/main.bxs`, then run `app.wasm` with a WASI host from a
folder that does not hold the views (`node --no-warnings run.mjs app.wasm` with `node:wasi`, as
`tests/wasi_packed_templates.rs` does). The test skips itself when the runner was built without the `wasm32-wasip1`
target.

The packed store looks a resolved path up as it is, and then with the links of its existing folders resolved, because the
keys were made from real folders while a task file or a script can name one through a link.
