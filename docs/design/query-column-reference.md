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

Only a dotted member or a string literal key qualifies as the base, so `grid[ i ][ j ]` and `this.items[ i ]` on non-queries behave as before. `MEMBER_REF` and `INDEX_REF` act exactly like `MEMBER` and `INDEX` on anything that is not a query, and the JIT treats them as the same ops, so hot `obj.items[ i ]` loops stay compiled.

Not planned: BoxLang passes `q["a"]` to `array*` and `jsonSerialize` as the whole column (bracket access, first argument). That is a CFML compatibility nicety; use `queryColumnData( q, "a" )`.

VM (`GET MEMBER` / `INDEX` on a query native object):

- `MEMBER`/`INDEX` with a column name returns the cell of `current_row` (1 when no loop is running), as the value `sql_to_bx` gives. An unknown name keeps returning null for `MEMBER` as today.
- `MEMBER_REF`/`INDEX_REF` returns a `BxQueryColumn`.
- `INDEX` with a number on `BxQueryColumn` reads row `n`; `SET_INDEX` writes row `n`. A row outside the query throws, like BoxLang. BoxLang also lets a non-numeric key on a column dereference the current cell (`q.col[ "key" ]`); that is not planned.
- `SET_MEMBER` on a query (`q.a = v`) writes the current row cell.

Rows in a loop: `BxQuery.current_row` is the 1-based current row and is 1 at rest (MatchBox reported 0 before). `for ( r in q )` sets it on each step and puts it back to 1 when the loop runs out.

Not in this change: `bx:loop query` (MatchBox has no query loop yet), `queryNullToEmpty`, `allowAccessToNonExistentRows`, `break`, `return` or `throw` inside a `for` over a query leaves `current_row` on the row where it stopped until the query is looped again (BoxLang puts it back).

## Tasks

1. Design doc (this file).
2. `BxQuery`: `current_row` semantics, cell read and write helpers, `BxQueryColumn`.
3. VM: row-aware `MEMBER`/`INDEX` on queries, `SET_MEMBER`, new `MEMBER_REF`/`INDEX_REF`, `INDEX`/`SET_INDEX` on the reference, `for` over a query sets the row.
4. Compiler: pick `MEMBER_REF` / `INDEX_REF` for the base of an index access, and let the JIT treat them like `MEMBER` / `INDEX`.
5. Check script run on BoxLang 1.21 snapshot and MatchBox, same output.
6. Tests in `tests/scripts`, registered in `tests/integration_tests.rs`. Run the compat suite before and after.
7. Rustdoc on every touched item, `CHANGELOG.md` Unreleased entry, matchbox-docs `docs/reference/language/query-and-data.md`.

## Follow-up: parity audit against BoxLang 1.21

The first run of `chk/t.bxs` on BoxLang 1.21 and MatchBox found four differences. Parity is the goal, so each is fixed.

| Case | BoxLang 1.21 | Fix |
| --- | --- | --- |
| `q.a[ 9 ]` and `q.a` on an empty query | empty string, no error | return `""` (`allowAccessToNonExistentRows` is on by default) |
| row after `break`/`return`/`throw` in `for ( r in q )` | back to 1 | restore the row when the loop is left, not only when it runs out |
| `arrayLen( q["a"] )`, `jsonSerialize( q["a"] )` | whole column | compile bracket access as the first argument of an `array*` function or `jsonSerialize` to the column array |

### queryExecute

BoxLang's `queryExecute( sql, params, options )` (`QueryExecute`, `QueryOptions`, `PendingQuery`, `ExecutedQuery`):

- Options: `cache`, `cacheKey`, `cacheTimeout`, `cacheLastAccessTimeout`, `cacheProvider`, `columnKey`, `datasource`, `dbtype`, `fetchSize`, `maxRows`, `password`, `username`, `result`, `returnType` (`query`, `array` of structs, `struct` of structs with `columnKey`), `timeout`, `transformer` (closure, class with `transform( query, metadata )`, or a name registered in `this.queryTransformers`). Application defaults come from `this.queryOptions`.
- Listeners (interceptor states): `onQueryBuild`, `preQueryExecute`, `postQueryExecute`, `onQueryExecuteError`. `onJSONQuerySerialize` fires when a query is serialized.
- Results: every `returnType` reads the same cells, so `q.col` on a `query` result is the current row, an `array` result is an array of structs and a `struct` result is keyed by `columnKey`.

MatchBox already has the options and `transformer` (`bifs/datasource.rs`). It has no interceptor events for queries and no `this.queryOptions` or `this.queryTransformers`.

### Tasks

1. Column reads: out-of-range and empty-query reads give `""`, the row is restored on loop exit, the bracket form works for array BIFs. Add each to `tests/scripts/datasource_query_column_reference.bxs`. The test that asserts "row out of range throws" is wrong and is corrected.
2. Audit `queryExecute` on SQLite with one script run on BoxLang 1.21 and MatchBox: every `returnType`, `columnKey`, `maxRows`, `result`, `cache*`, `transformer` (closure, class, registered name), `this.queryOptions`, and the listeners with the data each receives. List the differences in this file.
3. Fix the differences, with tests in `tests/scripts`.
4. CHANGELOG entry and the matchbox-docs page, with the audit table.

### Audit result (query of queries, BoxLang 1.21)

Five oracle cases in `tests/query_oracle` (run with `cargo test --features qoq --test query_oracle_tests`) now match BoxLang. BoxLang core has no JDBC driver, so the cases use `dbtype: "query"`; the options, return types, transformers and events are shared with the JDBC path, but SQLite or any other database was not compared.

Fixed:

- `queryExecute( ..., { dbtype: "query" } )` ignored `returnType`, `columnKey`, `transformer`, `result`, `maxRows` and the cache options. It now takes the same path as a datasource query.
- `maxRows: 0` means no limit.
- `returnType: "struct"` with an unknown `columnKey` says `element cannot be mapped to a null key`, and only when there is a row.
- An unknown transformer name says `Query transformer 'x' not found in this.queryTransformers.`
- The events `onQueryBuild` (a listener may rewrite `sql`), `preQueryExecute`, `postQueryExecute` and `onQueryExecuteError` are announced with BoxLang's data keys, in BoxLang's order.
- A failed statement is an `Application` exception, an unbindable parameter a `database` exception.
- `q.columnList`, `q.columnArray` and `q.columnNames` read the query's properties, and `q.toArray()` exists.

Not fixed, listed in `tests/query_oracle/README.md`: `SELECT *` and `IN ( ... )` in the query of queries, `jsonSerialize( query )` format, the QoQ `recordCount` and quoted `sql` of `result`, the JVM-only keys of `result`, upper case `result.columnList`, and the content of `context`, `pendingQuery` and `executedQuery` in event data.
