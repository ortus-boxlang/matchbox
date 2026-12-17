# Startup and allocation benchmarks

Two scripts measured as native binaries (`matchbox --target native`) and through the CLI:

- `hello.bxs` prints one line, so it measures startup.
- `classes.bxs` creates 50,000 `Point` instances (`Point.bx`), calls their methods and gets and sets struct keys. It prints `3750125000 100`.

`measure.sh` prints the callgrind instruction count (`Ir`) and the median wall time of 5 runs for each program:

```bash
matchbox --target native hello.bxs
matchbox --target native classes.bxs
./measure.sh ./hello ./classes "matchbox classes.bxs"
```

To compare two runners, build `crates/matchbox-runner` for each and package both with `--runner <file>`.

This report covers two changes: hashing the VM's hot maps with foldhash instead of SipHash, and using mimalloc as the global allocator.

## Results (December 2026)

Instruction counts are callgrind `Ir`, whole process, one run (deterministic). Wall is the median of 5 fresh runs after one warmup run, in a 4 vCPU cloud container. Across repeated passes the medians moved by up to about 5%, so read the instruction counts as the primary signal. Hello wall is also given as a median of 51 runs, because 5 runs are too noisy for a 28 ms process.

### Native binary (runner stub + appended bytecode)

| Variant | hello Ir | hello wall (5 / 51 runs) | classes Ir | classes wall |
|---|---|---|---|---|
| base (`e4545d9`) | 14,106,222 | 29.1 / 27.9 ms | 6,117,397,277 | 527 ms |
| foldhash only | 12,974,973 (-8.0%) | 34.7 / 30.1 ms (noise) | 5,837,121,749 (-4.6%) | 484 ms (-8%) |
| mimalloc only | 12,997,881 (-7.9%) | 18.0 / 22.6 ms (-19%) | 5,746,016,713 (-6.1%) | 475 ms (-10%) |
| both | 11,883,918 (-15.8%) | 21.6 / 20.9 ms (-25%) | 5,463,683,525 (-10.7%) | 444 ms (-16%) |

The foldhash change saves about 1.1M instructions on hello (about 0.3 ms), which is below the wall noise. Its wall gain shows on the class-heavy script. Hello wall is mostly kernel time (page faults, about 13,000 per run). mimalloc cuts those to about 630 because it commits its first arena up front. That is where its startup gain comes from.

### CLI (`matchbox script.bxs`, both builds include foldhash)

| Variant | hello Ir | hello wall | classes Ir | classes wall |
|---|---|---|---|---|
| no mimalloc | 64,090,810 | 74.9 ms | 5,892,077,527 | 515 ms |
| mimalloc | 57,995,248 (-9.5%) | 37.9 ms (-49%) | 5,493,856,747 (-6.8%) | 467 ms (-9%) |

### Size and memory

| | base | foldhash + mimalloc | change |
|---|---|---|---|
| runner, stripped | 12,813,296 B | 12,940,776 B | +127 KB (+1.0%); foldhash +6 KB, mimalloc +121 KB |
| CLI, stripped | 56,313,696 B | 56,443,208 B | +130 KB (+0.2%), mimalloc only |
| runner peak RSS hello / classes | 60.3 / 62.2 MB | 72.5 / 80.5 MB | +12 / +18 MB |
| CLI peak RSS hello / classes | 71.1 / 71.3 MB | 93.0 / 95.3 MB | +22 / +24 MB |

**Trade-off:** mimalloc raises peak RSS because it eagerly commits its first arena. `MIMALLOC_ARENA_EAGER_COMMIT=0` brings RSS back to base (62 / 65 MB) and keeps the instruction savings, but the page faults (and the startup wall gain) come back. If memory-billed targets such as Lambda matter more than startup, we can turn eager commit off in code instead.

## How it was measured

- Runner: `crates/matchbox-runner` built with `cargo build --release --features bif-io,bif-http,bif-socket,bif-zip,bif-crypto,bif-cli,timezones,jit` (the stub feature set `build.rs` uses), plus `mimalloc` for those variants. Release profile as shipped (`opt-level = "z"`, LTO, 1 CGU), with line tables kept for profiling. Sizes were taken after `strip`. Each variant was packaged with `matchbox --target native --runner <stub> <script>`.
- "mimalloc only" was built from a worktree at `e4545d9` with only the runner change applied.
- CLI: `cargo build --release` with and without the `mimalloc` feature.
- `hello.bxs`: `println( "Hello World" );`
- `classes.bxs`: 50,000 iterations of `new Point( i, i * 2 )` (a class with two properties, `init`, `sum()` and `move()`), a method call, a getter, a struct literal with a key set and get, and a struct write. It checks the result (`3750125000 100`).
- Peak RSS and page faults come from `getrusage(RUSAGE_CHILDREN)`.

## Targets

mimalloc 0.1.52 built and linked locally for x86_64-unknown-linux-gnu (measured), aarch64-unknown-linux-gnu, armv7-unknown-linux-gnueabihf, i686-unknown-linux-gnu (it ran) and x86_64-pc-windows-gnu, using a probe crate with the same mimalloc version and the release profile. `matchbox_runner` built for wasm32-wasip1 and checked for wasm32-unknown-unknown with `js`; `cargo tree` shows no mimalloc on wasm. **Not verified here:** macOS (x86_64, aarch64) and Windows MSVC (x86_64, aarch64). This container has no SDKs for them, so the release workflow is the first build on those targets. mimalloc supports all of them upstream.
