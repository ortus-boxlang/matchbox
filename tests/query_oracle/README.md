# Query parity oracle

BoxLang 1.21 is the reference. Every file in `cases/` is a `.bxs` script that prints deterministic lines, `expected/` holds what BoxLang printed, and MatchBox passes a case when it prints exactly the same. It uses the same script as the cache oracle:

```bash
export ORACLE_ROOT=tests/query_oracle
python3 tests/cache_oracle/oracle.py fetch     # download the BoxLang jar once
python3 tests/cache_oracle/oracle.py record    # rewrite expected/ from BoxLang
python3 tests/cache_oracle/oracle.py check     # does MatchBox (target/debug/matchbox, built with --features qoq) match?
cargo test --features qoq --test query_oracle_tests
```

Cases 01 to 12 run `queryExecute` as a query of queries (`dbtype: "query"`), which needs no JDBC driver. Case 13 runs against a SQLite datasource declared in `config/boxlang.json` and `config/matchbox.toml`; BoxLang needs its `bx-sqlite` module for it (`install-bx-module bx-sqlite`, after the quick installer from `https://install.boxlang.io`). Each runtime uses its own database file under `/tmp`.

## What the cases cover

`01_return_types` (query, array of structs, struct with `columnKey`, errors, `q.col` on each), `02_options_and_result` (`maxRows`, `result`, parameters, aggregates, cache), `03_transformers`, `04_listeners` (`onQueryBuild`, `preQueryExecute`, `postQueryExecute`, `onQueryExecuteError`), `05_query_new_and_arrays`, `06_query_functions`, `07_json_and_loops`, `08_loop_columns`, `09_events_and_cache`, `10_application_query_settings` (an `Application.bx` with `this.queryOptions` and `this.queryTransformers`, in `app/`), `11_qoq` and `12_qoq_functions` (query of queries statements and functions), `14_event_objects` (the objects of the events, on SQLite), `15_listener_errors` (a listener that throws), `17_transactions` (blocks, commit, rollback, savepoints, errors), `24_dbinfo` (`bx:dbInfo` on SQLite), `23_query_component` (a template: `bx:query` and `bx:queryParam`), `22_sqlite_one_connection` (a query outside a block sees the block on SQLite), `21_transaction_objects` (what the `transaction` and `connection` objects answer), `20_qoq_record_count` (what a query of queries reports as `recordCount`), `19_transaction_break` (`break` and `continue` end only the block), `18_transaction_events` (the eight events, in order, with their data), `16_timeout_and_credentials` (`timeout`, `username`, `password` on SQLite), `13_datasource` (SQLite: return types, parameters, `result` details of selects, updates and inserts, events, error types, caching).

## Known differences, not compared

- A query of queries reports `recordCount` 0 in `result` and in the transformer metadata. MatchBox reports the row count.
- `result.hashcode` and the generated `cacheKey` are built like BoxLang's (Java's `String.hashCode()` of the statement with its values filled in), but BoxLang's hash of the datasource and its statement text can differ, so the numbers are not compared. `result.cacheTimeout` and `result.cacheLastAccessTimeout` are durations holding the value the call gave (a zero duration when it gave none). BoxLang 1.21's snapshot always reports a zero duration there, so they are not compared.
- `result.hashcode` and the generated `cacheKey` are built like BoxLang's (Java's `String.hashCode()` of the statement with its values filled in), but BoxLang's hash of the datasource and its statement text can differ, so the numbers are not compared. `cacheTimeout` and `cacheLastAccessTimeout` are numbers of seconds in MatchBox, `java.time.Duration` objects in BoxLang (`createTimeSpan()` also returns seconds in MatchBox and a `Duration` in BoxLang).
- `columnMetadata` takes its types from what the driver reports; SQLite's come from the declared column types.
- `context` in event data is a plain object in MatchBox with no methods (BoxLang passes its execution context); `pendingQuery` and `executedQuery` have the methods BoxLang's have (`getOriginalSql()`, `getSQLWithParamValues()`, `getParameterValues()`, `getCacheKey()`, `getDataSource()`, `getResults()`, `getResultsAsArray()`, `getResultsAsStruct()`, `getRecordCount()`, `getQueryMeta()`, `getGeneratedKey()`).
- A scalar subquery in `WHERE` and `LIMIT ... OFFSET` run in MatchBox's query of queries where BoxLang reports an error; code that runs on BoxLang runs the same.
- A failed statement is a `database` exception (an `Application` exception for a query of queries) and an unbindable parameter a `database` exception, as in BoxLang; other errors raised inside `queryExecute` keep MatchBox's own types.
- `context` in event data is a plain object with no methods. `transaction` has `getDataSource()`, `getIsolationLevel()`, `getSavepoints()`, `getConnection()`, `getBoxConnection()`, `commit()`, `rollback( [savepoint] )`, `setSavepoint()` and `releaseSavepoint()`. `connection` has `getAutoCommit()`, `getTransactionIsolation()`, `getCatalog()`, `isReadOnly()`, `isClosed()`, `commit()` and `rollback()`; there is no JDBC connection behind it. `getIsolationLevel()` is null when the block set none (BoxLang fails with a `NullPointerException`).
- `enableNestedTransactions` is not supported: nested blocks always share the outer transaction, which is BoxLang's default.
- SQLite: a query outside a `transaction { }` block on the datasource the block holds runs on the same connection and sees the block's changes. BoxLang does the same (case 22), so it is not a difference.