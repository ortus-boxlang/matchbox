# Scheduler parity oracle (S0)

BoxLang is the reference. Every file in `cases/` is a `.bxs` script that prints deterministic lines, `expected/` holds what BoxLang printed, and MatchBox passes a case when it prints exactly the same. Design: `docs/design/scheduler-parity.md`.

It uses the cache oracle's harness, pointed at this folder:

```bash
export ORACLE_ROOT=tests/scheduler_oracle
python3 tests/cache_oracle/oracle.py record             # rewrite expected/ from BoxLang (needs BOXLANG_JAR, runs each case twice)
python3 tests/cache_oracle/oracle.py check              # does MatchBox match expected/?
cargo test --test scheduler_oracle_tests                # the same, as a ratchet with pending.txt
```

`pending.txt` lists the cases MatchBox does not pass yet. A pending case that starts passing, or any other failing case, fails the test.

## Writing a case

- Print only what is deterministic: DSL return values, getters, validation errors, lifecycle order. Never print a time of day, a `nextRun` or a count that depends on how many ticks fit in a wait.
- Do not name a function `attempt`: it is a BoxLang built-in and silently wins.
- Java objects do not exist in MatchBox: print `getTimeUnit().toString()`, not the enum, and print Java exception classes as "other".
- A scheduler is made with `schedulerNew( "name" )` and never started in a case unless the case is about starting.
