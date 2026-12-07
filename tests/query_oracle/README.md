# Query parity oracle

BoxLang 1.21 is the reference. Every file in `cases/` is a `.bxs` script that prints deterministic lines, `expected/` holds what BoxLang printed, and MatchBox passes a case when it prints exactly the same. It uses the same script as the cache oracle:

```bash
export ORACLE_ROOT=tests/query_oracle
python3 tests/cache_oracle/oracle.py fetch     # download the BoxLang jar once
python3 tests/cache_oracle/oracle.py record    # rewrite expected/ from BoxLang
python3 tests/cache_oracle/oracle.py check     # does MatchBox (target/debug/matchbox, built with --features qoq) match?
cargo test --features qoq --test query_oracle_tests
```

The cases run `queryExecute` as a query of queries (`dbtype: "query"`) because BoxLang core has no JDBC driver: a datasource needs a driver module (`bx-sqlite`, `bx-mysql`, ...) in `~/.boxlang/modules`. The options, return types, transformers and events are the same code for both. Install `bx-sqlite` and add `config/boxlang.json` and `config/matchbox.toml` datasources to extend the cases to a real database.

## What the cases cover

`01_return_types` (query, array of structs, struct with `columnKey`, errors, `q.col` on each), `02_options_and_result` (`maxRows`, `result`, parameters, aggregates, cache), `03_transformers`, `04_listeners` (`onQueryBuild`, `preQueryExecute`, `postQueryExecute`, `onQueryExecuteError`), `05_query_new_and_arrays`, `06_query_functions`, `07_json_and_loops`, `08_loop_columns`, `09_events_and_cache`, `10_application_query_settings` (an `Application.bx` with `this.queryOptions` and `this.queryTransformers`, in `app/`), `11_qoq` and `12_qoq_functions` (query of queries statements and functions).

## Known differences, not compared

- A query of queries reports `recordCount` 0 in `result` and in the transformer metadata, and `result.sql` quotes the bound values (`id = '25'`). MatchBox reports the row count and the plain value.
- `result` in BoxLang also holds `hashcode`, `columnMetadata`, `cacheProvider`, `cacheTimeout` and `cacheLastAccessTimeout`, and a generated `cacheKey` (`BL_QUERY_<hash>`).
- `result.columnList` is upper case in MatchBox (a JDBC habit) and as written in BoxLang.
- `pendingQuery`, `context` and `executedQuery` in event data are empty structs in MatchBox. A listener can change `sql` in `onQueryBuild`, not the bindings or options. A listener that throws in `onQueryBuild`, `preQueryExecute` or `postQueryExecute` does not stop the query in MatchBox; in BoxLang it fails with `Error invoking IInterceptorLambda`.
- MatchBox's query of queries also runs a scalar subquery in `WHERE` and `LIMIT ... OFFSET` where BoxLang reports an error; code that runs on BoxLang runs the same.
- A failed statement is an `Application` exception and an unbindable parameter a `database` exception, as in BoxLang; other errors raised inside `queryExecute` keep MatchBox's own types.
