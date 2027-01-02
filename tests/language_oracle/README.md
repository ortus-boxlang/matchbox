# Language parity oracle

BoxLang 1.21 is the reference for language functions that are not about queries. Every file in `cases/` prints deterministic lines, `expected/` holds what BoxLang printed, and MatchBox passes a case when it prints the same. It uses the harness of the cache oracle:

```bash
export ORACLE_ROOT=tests/language_oracle
python3 tests/cache_oracle/oracle.py record   # rewrite expected/ from BoxLang
python3 tests/cache_oracle/oracle.py check    # does MatchBox match?
cargo test --test language_oracle_tests
```

`01_java_cast`: `javaCast()`. `rustCast()` has no BoxLang counterpart; `tests/scripts/cast_rust_cast.bxs` covers it.

`folders/` holds cases that need an `Application.bx` beside the script (or none): each folder has `main.bxs`, an optional `Application.bx` and `expected.out`, recorded by running BoxLang 1.20 on `main.bxs` in that folder. `language_oracle_tests` runs them from source and as a `--target native` binary built in the folder and started from another one.

`folders/data_navigator`: `dataNavigate()` and every navigator method, recorded with BoxLang `development` after BL-2879 (1.21.0-snapshot). Keys are lowercase and structs print sorted, because BoxLang walks parsed JSON in hash order. `tests/scripts/vm_data_navigator.bxs` covers what differs on purpose ([Differences from BoxLang](../../docs/differences-from-boxlang.md#data-navigators)).

`folders/closure_owner`, `folders/class_metadata` and `folders/late_classes`, recorded with BoxLang 1.21.0-snapshot: who owns a closure and a method, the metadata of a class and its parent, and classes that create each other.
