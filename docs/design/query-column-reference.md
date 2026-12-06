# Query column references: `q.col` like BoxLang

Status: plan. Target: BoxLang 1.21 (`Query.dereference`, `QueryColumn`, `BoxAccessTransformer`).
Goal: `q.col` on a query reads the same on BoxLang and MatchBox. BoxLang is the oracle.

## The gap

MatchBox returns the whole column as an array for `q.col`. BoxLang returns the cell of the current row. `queryExecute( ... ).c` therefore gave an array where BoxLang gives the value, and broke an oracle script.

## What BoxLang does (from the source)

1. `Query.dereference( name )` returns a `QueryColumn` (a reference to the column).
2. The compiler then unwraps it. In `BoxAccessTransformer`, every dot access `q.col` and every bracket access `q["col"]` is wrapped in `unwrapQueryColumn`, which returns `col.getCell( currentRow )`. So `x = q.a`, `q.a & ""`, `isArray( q.a )`, `arrayLen( q.a )`, `q.a.len()` all see the cell value.
3. The wrap is skipped only when the access is the base of another bracket access (`q.a[ 2 ]`, `q.a[ 2 ] = v`), and, for bracket access only, when it is the first argument of a function named `array*` or `jsonSerialize` (the column then goes in as an array).
4. `QueryColumn[ n ]` reads and writes row `n` (1-based). A non-numeric key reads the cell of the current row and dereferences that.
5. `currentRow` is 1 at rest. `for ( r in q )` and `bx:loop query` set it per row and restore it after the loop. `q.a = v` writes the current row.
6. A row outside the query throws. `queryNullToEmpty`/`allowAccessToNonExistentRows` are compat flags and are not planned here.

So the column reference never escapes to a variable. It only lives for one access.

## What relies on the array today

Searched `tests/scripts`, `tests/*.rs`, `examples`, `docs`:

| Pattern | Where | After this change |
| --- | --- | --- |
| `result.name[ 1 ]` | `boxlang_compat/.../QueryExecuteTest.bxs`, `PreserveSingleQuotesTest.bxs` | works: `[ n ]` on the reference reads row `n` |
| `queryColumnData( q, "c" )` / `q.columnData( "c" )` | `datasource_*`, `vm_qoq_*` | unchanged, this is how code gets the array |
| `isArray( result.CEO )` | `QueryExecuteTest.bxs` | struct of arrays from `returnType="struct"`, not a query |
| `arrayLen( q.col )`, `for ( x in q.col )`, `q.col.map()` | none found | would now see the cell, as in BoxLang |
| `q.currentRow` | none | now 1-based like BoxLang (it was the raw 0) |

The compat suite is run before and after to catch anything the grep misses.

## API shape

No new value reaches user code, so there is nothing to coerce. The reference is an internal native object, `BxQueryColumn { query, column }`.

Compiler (`matchbox-compiler`), in `ArrayAccess` and `MemberAccess`:

| Source | Emits |
| --- | --- |
| `q.a`, `q["a"]` anywhere else | `MEMBER` / `INDEX` as today (the VM now returns the current row cell) |
| `q.a[ i ]`, `q["a"][ i ]` (base of an `ArrayAccess`, also as an assignment target) | `MEMBER_REF` / `INDEX_REF` (new opcodes), then `INDEX` / `SET_INDEX` |
| `arrayX( q["a"], ... )`, `jsonSerialize( q["a"] )` (bracket access, first argument) | `INDEX_REF`, then the BIF argument is turned into an array |

Only the base-of-bracket cases pay for a reference. Every other access costs what it costs now.

VM (`GET MEMBER` / `INDEX` on a query native object):

- `MEMBER`/`INDEX` with a column name returns the cell of `current_row` (0 when no loop is running), as the value `sql_to_bx` gives. An unknown name keeps returning null for `MEMBER` as today.
- `MEMBER_REF`/`INDEX_REF` returns a `BxQueryColumn`.
- `INDEX` with a number on `BxQueryColumn` reads row `n`; `SET_INDEX` writes row `n`. A non-numeric key reads the current-row cell and dereferences it. Out of range throws like BoxLang.
- A `BxQueryColumn` passed to an array BIF is converted with the `columnData` path.
- `SET_MEMBER` on a query (`q.a = v`) writes the current row cell.

Rows in a loop: `BxQuery.current_row` becomes the 0-based current row, `currentRow` reports `current_row + 1`. `for ( r in q )` sets it on each step and restores the previous value when the loop ends or breaks.

Not in this change: `bx:loop query` (MatchBox has no query loop yet), `queryNullToEmpty`, `allowAccessToNonExistentRows`, `return` or `throw` inside a `for` over a query leaves `current_row` where it stopped until the query is looped again.

## Tasks

1. Design doc (this file).
2. `BxQuery`: `current_row` semantics, cell read and write helpers, `BxQueryColumn`.
3. VM: row-aware `MEMBER`/`INDEX` on queries, `SET_MEMBER`, new `MEMBER_REF`/`INDEX_REF`, `INDEX`/`SET_INDEX` on the reference, `for` over a query sets the row.
4. Compiler: choose the opcodes by the access parent, array BIF first argument.
5. Check script run on BoxLang 1.21 snapshot and MatchBox, same output.
6. Tests in `tests/scripts`, registered in `tests/integration_tests.rs`. Run the compat suite before and after.
7. Rustdoc on every touched item, `CHANGELOG.md` Unreleased entry, matchbox-docs `docs/reference/language/query-and-data.md`.
