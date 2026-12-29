# CFML parser and BoxLang parser parity

Status: analysis and plan, no code. Goal: MatchBox runs TestBox, whose core is CFML (`.cfc` and `.cfm`), so it needs a CFML front end. BoxLang on the JVM is the reference, and parity with it is the goal for both languages.

## Decisions

1. **Same approach as the JVM.** Two front ends, one AST. The BoxLang parser and the CFML parser both produce the BoxLang AST, and a CFML-to-BoxLang pass maps the CFML-only forms onto it. Everything after the parser (compiler, VM, `boxAST`) sees one AST.
2. **Full parity, both languages.** Not a TestBox subset. The BoxLang parser is brought to parity first, because the two grammars are almost the same and the CFML parser reuses it.
3. **The JVM is the oracle**, as for the cache and the scheduler: `boxAST( source, sourceType )` takes `script`, `template`, `cfscript` and `cftemplate`. MatchBox's `boxAST` output is compared with it on a corpus.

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

## Baselines (measured 2026-12-29 with MatchBox `--bx-printAST`)

| Corpus | Parses today |
| --- | --- |
| TestBox `.cfc` (152) | 21 |
| TestBox `.cfm` (50) | 0 |
| TestBox `.bx` (33) | 30 (fails: `@accessors( true )` before `class`, `..` ranges) |
| JVM test corpus `.bx` and `.bxs` (812) | 676 (83%) |

Most TestBox `.cfc` failures are one construct, `component` with attributes (`extends`, `accessors`, `implements`). Others: a leading byte-order mark, tag-based components, dotted parameter types, `var` as an argument name, `param name= default=`. Each file stops at its first error, so these are lower bounds. The 136 JVM `.bx` and `.bxs` failures are mostly `expected identifier, found >` (30), `expected '=' or compound assignment after var target` (20), `found {` (17), `found [` (16) and `@` (9); some fixtures may be deliberately invalid, which the per-file comparison will show.

## Oracle and corpus

- **Corpus.** The JVM repo's own test files (491 `.bx`, 359 `.cfc`, 320 `.bxs`, 63 `.cfm`, 44 `.bxm`, 24 `.cfs`) and TestBox (about 270 files).
- **Comparison.** For each file, `boxAST` on the JVM (with the right `sourceType`) against `boxAST` on MatchBox, node by node: `ASTType`, the fields, and the positions. A file passes when they are equal; a file listed in a known-differences file is allowed to differ and must say why. MatchBox's exporter is a "bounded schema" today (`docs/ast-inspection.md`), so closing its gaps is part of the work.
- **Ratchet.** Like the other oracles, a list of files that still fail may only shrink, and `cargo test` fails when one starts to pass or any other fails.
- **Second oracle.** The JVM's `cftranspile` tool (`.cfc` to `.bx`, `.cfm` to `.bxm`) for the transpile pass: compare the transpiled source.

## Tasks

| # | Task | Done when |
| --- | --- | --- |
| P0 | Oracle harness: record the JVM `boxAST` of the corpus once, compare in a test, ratchet file | The harness runs and lists the failures |
| P1 | BoxLang parser parity: the shared grammar and the BoxLang-only forms | The `.bx`, `.bxs` and `.bxm` corpus matches |
| P2 | CFML script (`cfscript`, `.cfc`): the dialect switch, attributed `component`, the CFML-only forms | The `.cfc` and `.cfs` corpus matches (TestBox script CFCs first) |
| P3 | CFML templates (`cftemplate`, `.cfm`): the tag layer on the template parser | The `.cfm` corpus matches |
| P4 | Tag-based components and functions | The tag-style `.cfc` files match |
| P5 | The CFML-to-BoxLang pass | The `cftranspile` oracle matches |
| P6 | Run TestBox and list the missing runtime features | A report of what fails and why |

P1 comes before P2 because the CFML parser reuses the BoxLang one; a gap fixed once serves both.

## Decisions on the open questions

1. **The Lucee or Adobe flavor is not needed to parse.** It only selects rewrite rules in the transpile pass (P5). In the JVM `CFParser` runs the pass inside `parse` when its `transpile` field is true, and that field defaults to true, so `boxAST( sourceType = "cfscript" )` already returns the transpiled BoxLang AST. The flavor defaults to Lucee and switches to Adobe only when the compat module says so. MatchBox starts with Lucee and adds the switch with P5.
2. **Full parity includes the whole transpile pass (P5)**, not only the grammar. Two kinds of rewrite live in it: mapping CFML-only forms onto BoxLang nodes (needed for the same AST), and CFML runtime compatibility (BIF argument names, key case, return types) that changes how the code behaves. TestBox meets few of the second kind in its core (`valueList` and `listAppend` in 1 file each, `isDefined` in 3, `numberFormat` in 9, none in its tests), so it runs sooner than the whole pass is done, but the pass is built in full.
3. **A `.cfc` loads by extension, the same code as the JVM.** The JVM resolves a class name through `validClassExtensions` in `boxlang.json` (default `bx` and `cfc`, with a comment that CFML moves to the compat module at its final release). MatchBox's class and include lookup knows `bx` and `bxs` only (`paths.rs`), so it gets the same setting with the same default. TestBox source stays unchanged; a change to it is made only when a fix in MatchBox is not possible, and each one is listed here.

## Open questions

1. **Where CFML support lives.** The JVM comment says the CFML parts move to its compat module at the final release. MatchBox keeps CFML in the core parser for now (one binary, no module needed on ESP32 or WebAssembly, where size matters), behind the `validClassExtensions` setting. Say if it should be a build feature instead.
2. **What the oracle stores.** The AST of 1,600 files is too large to keep in the repository, so the expected side is a fingerprint of each file's normalized JVM AST plus a ratchet list, and a mismatch is diagnosed by running the JVM live (as `oracle.py verify` does).
