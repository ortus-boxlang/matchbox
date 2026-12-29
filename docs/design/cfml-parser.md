# CFML parser and BoxLang parser parity

Status: analysis and plan, no code. Goal: MatchBox runs TestBox, whose core is CFML (`.cfc` and `.cfm`), so it needs a CFML front end. BoxLang on the JVM is the reference, and parity with it is the goal for both languages.

## Decisions

1. **Same approach as the JVM.** Two front ends, one AST. The BoxLang parser and the CFML parser both produce the BoxLang AST, and a CFML-to-BoxLang pass maps the CFML-only forms onto it. Everything after the parser (compiler, VM, `boxAST`) sees one AST.
2. **Full parity, both languages.** Not a TestBox subset. The BoxLang parser is brought to parity first, because the two grammars are almost the same and the CFML parser reuses it.
3. **The JVM is the oracle**, asked live: `boxAST( source, sourceType )` takes `script`, `template`, `cfscript` and `cftemplate`. TestBox is the harness (see below), with no separate corpus.

## How the JVM does it (BoxLang `development`)

| Part | Size | Job |
| --- | --- | --- |
| `BoxGrammar.g4`, `BoxLexer.g4` | 1074 + 770 lines | BoxLang grammar and tokens |
| `CFGrammar.g4`, `CFLexer.g4` | 1064 + 827 lines | CFML grammar and tokens |
| `BoxLexerCustom`, `CFLexerCustom` | 1329 + 1506 lines | Hand-written lexer logic around the ANTLR lexers (modes, templates, interpolation) |
| `BoxParser`, `CFParser` | 1876 + 2148 lines | Run the grammar, handle script and template, recover from errors. `CFParser.withTranspilation( bool )` |
| `CFVisitor`, `CFExpressionVisitor` | 1111 + 1885 lines | Parse tree to AST |
| `CFTranspilerVisitor` | 2110 lines | CFML AST to BoxLang AST |

The grammars share 38 of about 43 parser rules, and the two files differ by about 340 of about 1070 lines. The grammars embed Java predicates (`isComponent( _input )`) and rely on the custom lexers, so they cannot simply be generated into Rust. MatchBox's parser (`crates/matchbox-parser`, about 7,900 lines) is hand-written, and so is the plan: one parser with the two dialects, sharing every rule the grammars share.

### What the transpile pass changes

It is not only syntax. `CFTranspilerVisitor` visits `BoxArrayAccess`, `BoxBinaryOperation`, `BoxBufferOutput`, `BoxClass`, `BoxComparisonOperation`, `BoxComponent`, `BoxDotAccess`, `BoxFunctionDeclaration`, `BoxFunctionInvocation`, `BoxIdentifier`, `BoxMethodInvocation`, `BoxNew`, `BoxProperty`, `BoxStringConcat`, `BoxStructLiteral` and `BoxTryCatch`, and rewrites CFML behavior onto BoxLang's: dot-access keys are upper-cased as in CFML, named arguments of some BIFs are renamed (`writeDump( top = n )` becomes `depth = n - 1`, `cfsqltype` becomes `sqltype`), `listAppend` gets `includeEmptyFields` defaulted, `valueList()` and `quotedValueList()` are special cases, `reFind( .., "once" )` becomes `"one"`, and `numberFormat` masks keep their source text. The JVM chooses a Lucee or an Adobe flavor of this (Lucee when the `compat` module is not installed). That part belongs with the compatibility BIFs, not with parsing, and needs its own decision (see Open questions).

## BoxLang only (the CFML parser must not accept it, or must treat it differently)

From the grammar and token diff:

- `class` and inner (local) classes; `@annotation` before a class, property, function or interface.
- `import java:x as alias`, `import x@module`, `new x@module()`.
- `assert`; `transaction`, `lock`, `thread`, `abort`, `exit` as statements without a prefix; the `bx:` component prefix.
- The range operators (`..` and the left and right exclusive forms), two-variable `for ( item, index in array )`.
- Set literals and prefixed string-builder literals (rules `setLiteral`, `sbStringLiteral`).
- Types written `class`, or `function:SamClass`; functions allowed in any block; static initializers in interfaces.

## CFML only

- `component` as the class keyword (and `<cfcomponent>`, `<cfinterface>`, `<cffunction>` in tag form); `elseif`.
- Tag comments `<!--- --->`, `cf`-prefixed script components (`cfhttp(...)`), the generic script component form `name attr=value { }`, custom tags (`<cf_name>`, `<cfmodule>`) and the taglib prefix.
- `import "string"`, `catch ( var e )`, a struct key that is a dotted name, a semicolon after a lambda body.

## Baselines (measured 2026-12-29 on `develop` `6a011f7`, TestBox `4cc1081`, by the harness)

| Files | Fail | Of |
| --- | --- | --- |
| TestBox `.cfc` | 44 | 153 |
| TestBox `.cfm` | 50 | 50 (no CFML template parser yet) |
| TestBox `.bx` | 3 | 33 |
| TestBox `.bxm` | 5 | 7 |
| TestBox `.bxs`, our `specs/` | 0 | 5, 1 |
| JVM test files `.bx` and `.bxs` | 136 | 812 |

`component extends=...`, `accessors=...` and `implements=...` already parse on `develop`. What stops the 44 `.cfc` files, by the first error of each:

| Cause | Files |
| --- | --- |
| Dotted type in a parameter: `required testbox.system.TestResult results` | 22 |
| A UTF-8 byte-order mark at the start of the file | 17 |
| Tag-based component (`<cfcomponent>`, `<cffunction>`) | 3 |
| `assert( cond, "msg" )`: a BoxLang statement keyword, where CFML has a function | 1 |
| A parameter default written `boolean x =true` | 1 |
| A struct literal written `"key" = value` | 1 |
| An unterminated string inside a tag component | 1 |

The 3 `.bx` failures are `@accessors( true )` before `class` and two range uses (`..`). The 5 `.bxm` failures are BoxLang template gaps, not CFML. Each file stops at its first error, so the counts are lower bounds. Accepting a file is necessary and not sufficient: whether its AST is the JVM's is checked against `boxAST` by hand.

## Harness: TestBox itself

TestBox is a pinned download, not vendored. Everything lives next to the parser, in `crates/matchbox-parser/tests/`:

| Path | What |
| --- | --- |
| `testbox/VERSION` | The TestBox commit the harness is pinned to |
| `testbox/fetch.sh` | Downloads that commit (about 2 MB) into `target/testbox/<commit>`, which git ignores. `TESTBOX_DIR` points the test at another checkout |
| `testbox/specs/` | Specs of our own, real TestBox specs written the way users write them. The first is a BDD `.cfc`. T10 runs them, and the test harness written later in BX classes builds on them |
| `testbox/known-failing.txt` | The files that do not parse yet, sorted, one per line. It may only shrink |
| `testbox_parse.rs` | The test: parses every `.cfc`, `.cfm`, `.cfs`, `.bx`, `.bxs` and `.bxm` file of the download and of `specs/`, and fails when the set of failing files differs from `known-failing.txt` in either direction. It skips, with a note, when TestBox is not downloaded |

Each task below removes lines from `known-failing.txt`, so the diff of its pull request is the progress. Bumping the pinned commit regenerates the list (`TESTBOX_REGENERATE=1`).

When the AST of a file looks wrong, the JVM is asked live (`boxAST( source, sourceType )` on the jar, as the other oracles do) and the two are compared by hand. If that becomes frequent a small diff tool is added then, not before.

The end proof is T10: TestBox's own suite (`tests/`, 89 `.cfc` and 22 `.bx` specs that test TestBox) and our `specs/` run under MatchBox.

## API shape

Same split as the JVM: `BoxSourceType` and `Parser.parse( source, type )`, and `CFParser` with `transpile` on by default.

```rust
/// What a source is. The JVM's `BoxSourceType`.
pub enum SourceType { BoxScript, BoxTemplate, CfScript, CfTemplate }

/// Parses `source` as `ty`. A CFML type yields the BoxLang AST: the transpile pass runs inside, as in the JVM.
pub fn parse_as(source: &str, filename: Option<&str>, ty: SourceType) -> Result<Vec<Statement>>;

/// The source type of a file: by extension, and for `.cfc` by content (a file that starts with a tag is a template), as `Parser.java` does.
pub fn source_type_of(filename: &str, source: &str) -> SourceType;

/// The CFML-to-BoxLang pass. The JVM's `CFTranspilerVisitor`, one method per node it visits.
pub fn transpile_cf(ast: Vec<Statement>) -> Vec<Statement>;
```

- `parse` and `parse_bxm` stay as the BoxLang entries. Callers that read a file use `source_type_of` and `parse_as`.
- `boxAST( sourceType = "cfscript" | "cftemplate" )` accepts the two CFML values, as the JVM signature already does.
- The dialect lives in the tokenizer (`LexerMode`) and in the places the grammars differ (about 340 lines). Everything the grammars share is one code path.
- The transpile pass does exactly what `CFTranspilerVisitor` does and nothing in the parser does it: the parser emits what `CFParser` emits with `transpile` off, so both stages can be checked.
- Runtime: a `validClassExtensions` setting (default `bx` and `cfc`) read by the class lookup, as in the JVM.

## Tasks (each one small pull request, driven by the next failing TestBox file)

| # | Task | Files it unblocks (measured) | Done when |
| --- | --- | --- | --- |
| T1 | The harness above. No product code (#387) | all | The test passes with the baseline list |
| T2 | A leading byte-order mark is skipped, by the lexer, in every dialect | 17 `.cfc` | Those files leave `known-failing.txt` |
| T3 | `SourceType`, `source_type_of` and `parse_as`, with the dialect inside the parser; dotted types in parameters | 22 `.cfc` | Those files leave the list |
| T4 | The dialect differences, one per pull request, in the order TestBox meets them: `assert` as a function in CFML, `"key" = value` in a struct literal, `type x =default`, then the rest of the table in this document (`elseif`, `catch ( var e )`, `import "string"`, `param name= default=`, `var` as an argument name, the generic and `cf`-prefixed script components) | 1 to 3 files each | Every script CFC of TestBox parses |
| T5 | `transpile_cf`, mirroring the JVM visitor method by method (16 node kinds), in the order TestBox meets them | none parse-wise | The AST of the compared TestBox files equals the JVM's `boxAST( cfscript )`, and the pass handles all 16 kinds |
| T6 | The CFML tag layer on the template parser: `cfoutput`, `cfif`, `cfelseif`, `cfelse`, `cfset`, `cfloop`, `cfparam`, `cfinclude`, `cfsavecontent`, `cfscript`, `cftry`, `cfdump`, `cfsetting`, tag comments `<!--- --->` | 50 `.cfm` | Every TestBox `.cfm` parses, and the harness stops treating `.cfm` as failing |
| T7 | Tag-based components and functions: `cfcomponent`, `cffunction`, `cfargument`, `cfinterface` | 4 `.cfc` | Every TestBox `.cfc` parses |
| T8 | The BoxLang gaps TestBox hits: `@accessors( true )`, the range operators, the `.bxm` template gaps | 3 `.bx`, 5 `.bxm` | Every TestBox `.bx` and `.bxm` parses |
| T9 | Runtime: `validClassExtensions` (default `bx`, plus `cfc` with the `cfml` feature), the class lookup for `.cfc`, the include lookup for `.cfm` and `.cfs` | n/a | `new testbox.system.TestBox()` loads `TestBox.cfc` |
| T10 | Run TestBox's own suite and our `specs/` under MatchBox and list what is missing at runtime | n/a | A report: each failure, its cause, the fix or the open item |

After T10, the BoxLang and CFML grammar differences TestBox does not use are closed one by one with a short Rust test each, for full parity. They are listed in this document, not skipped.

Out of scope until asked: a `cftranspile` command (it needs an AST pretty printer, which MatchBox does not have), the Adobe flavor switch (the compat module), and any change to TestBox source (each one would be listed here with its reason).

## Decisions on the open questions

1. **The Lucee or Adobe flavor is not needed to parse.** It only selects rewrite rules in the transpile pass (P5). In the JVM `CFParser` runs the pass inside `parse` when its `transpile` field is true, and that field defaults to true, so `boxAST( sourceType = "cfscript" )` already returns the transpiled BoxLang AST. The flavor defaults to Lucee and switches to Adobe only when the compat module says so. MatchBox starts with Lucee and adds the switch with P5.
2. **Full parity includes the whole transpile pass (P5)**, not only the grammar. Two kinds of rewrite live in it: mapping CFML-only forms onto BoxLang nodes (needed for the same AST), and CFML runtime compatibility (BIF argument names, key case, return types) that changes how the code behaves. TestBox meets few of the second kind in its core (`valueList` and `listAppend` in 1 file each, `isDefined` in 3, `numberFormat` in 9, none in its tests), so it runs sooner than the whole pass is done, but the pass is built in full.
3. **A `.cfc` loads by extension, the same code as the JVM.** The JVM resolves a class name through `validClassExtensions` in `boxlang.json` (default `bx` and `cfc`, with a comment that CFML moves to the compat module at its final release). MatchBox's class and include lookup knows `bx` and `bxs` only (`paths.rs`), so it gets the same setting with the same default. TestBox source stays unchanged; a change to it is made only when a fix in MatchBox is not possible, and each one is listed here.

4. **CFML is a build feature.** The JVM keeps CFML in a compat module that is moving out of the core at its final release, and MatchBox runs where size matters (ESP32, WebAssembly). So the CFML front end (the dialect, the tag layer and `transpile_cf`) is behind a Cargo feature `cfml` in `matchbox-parser`, passed up through the compiler, the VM and the CLI. With it off, the types and entry points still exist and CFML source fails with a clear error (`CFML support is not built in`), and `validClassExtensions` defaults to `bx` only. The BoxLang parser never depends on the feature. The size cost is not measured yet: it is measured after T3 and T6, and decides which builds turn the feature on.

## Open questions

1. Which builds include `cfml` by default. Proposed: the command line, the server, the Lambda runner and native binaries on; ESP32 and WebAssembly off. To be confirmed once the size is measured.
