# Language parity oracle

BoxLang 1.21 is the reference for language functions that are not about queries. Every file in `cases/` prints deterministic lines, `expected/` holds what BoxLang printed, and MatchBox passes a case when it prints the same. It uses the harness of the cache oracle:

```bash
export ORACLE_ROOT=tests/language_oracle
python3 tests/cache_oracle/oracle.py record   # rewrite expected/ from BoxLang
python3 tests/cache_oracle/oracle.py check    # does MatchBox match?
cargo test --test language_oracle_tests
```

`01_java_cast`: `javaCast()`. `rustCast()` has no BoxLang counterpart; `tests/scripts/cast_rust_cast.bxs` covers it.
