# Performance investigation and optimization plan

## Reference and baseline

Use the user's completed release build at
`/home/windsoilder/projects/nushell/target/release/nu`, version 0.118.1,
revision `d78bff30fbadeeedc94fe75e273813e85cebec0c`. Its version metadata
reports Rust 1.101.0, mimalloc, and default features. Always invoke Nu with
`-n --no-std-lib`; every Cargo build, check, and test uses `-j 4`.

Earlier reports called a separate same-revision, no-default-features release
binary “matching Nu”. That did not mean identical build features or profiles.
The project has Cargo's default release profile; upstream enables thin LTO.
Do not attribute that build difference to parser or generated-code quality.

Preserve the current project release executable as
`target/performance-investigation/before-new-nu-parser`. Version information
and executable hashes are recorded alongside it in `baseline-metadata.json`.
The earlier CLI report in `target/cli-benchmark-final` measured arithmetic at
231.662 ms for this compiler and 222.137 ms for the earlier same-revision Nu
reference (one million iterations). Those historical timings are context;
repeat comparisons against the newly completed build without concurrent Cargo.

## Investigation findings

1. Upstream `crates/nu-engine/src/compile/builder.rs::drain_statement` avoids
   draining a trailing load of empty/nothing, and can remove that load when
   branch destinations and metadata permit. Our `src/ir_generator.rs` emits
   unconditional drains between block statements and for explicit statements;
   `src/ir_generator/control_flow.rs::lower_loop_body` does the same per loop.
   Assignment lowering ends with a load of empty. In the inspected arithmetic
   loop, this creates an avoidable load/drain pair on every iteration. Both
   existing compilers currently execute nine IR instructions per iteration;
   their other instructions differ. Removing this pair locally should reduce
   dispatch work, but its timing benefit must be measured.
2. Upstream can replace eligible variable reads with `TakeVariable`, and reuses
   registers. Our temporaries are allocated monotonically. Ownership transfer
   has capture, error-handler, and debugger constraints; it is a later candidate,
   not part of the first implementation.
3. Startup includes importing runtime command signatures into the frontend.
   Upstream caches signatures in its engine. Measure stage costs before changing
   this path; preserve hidden native declarations and command visibility.
4. Release-profile differences (thin LTO) merit an isolated build comparison if
   the first optimization leaves a meaningful gap. Do not silently combine a
   profile change with IR changes.

IR evidence is saved in
`target/compatibility/investigation-local-loop-ir.txt` and
`target/compatibility/investigation-upstream-loop-ir.json`.
The initial `timed-loop-before.json` probe ran during the user's build, so it is
provisional and must not be used as the final performance result.

## First implementation: safe statement drain elimination

Delegate only this phase to one implementation subagent at a time.

* Add an AST-independent statement-drain helper to `IrBlockBuilder`. Only elide
  a drain when the final instruction loads empty/nothing into the drained
  register and every path to the drain executes that load. A label at the drain
  position must keep the drain. A label at the load must keep the load. Track
  label barriers conservatively in constant time rather than scanning every
  label for every statement.
* Remove the load only when comments and scope-region boundaries permit it.
  Keep instruction, span, comment, label, and branch-fixup metadata consistent.
  Account for direct branch instructions as well as symbolic branch emission,
  or conservatively prevent their unsafe optimization.
* Use the helper at intermediate block statements, explicit statement discard,
  and loop-body discard. Keep the final empty result where the surrounding
  expression needs it. Preserve errors and external stream waiting, input
  forwarding, and control flow. No upstream-parser fallback or expression tree.
* Add focused IR and execution regressions: straight assignments, alternate
  branches reaching a discard, errors, external stream/exit handling where
  supported, loop break/continue, try/catch, and scope metadata. Run the existing
  suite to protect all previous compatibility work. Avoid unrelated rewrites.

## Validation and measurements

1. Review the implementation and its branch/metadata invariants. Run
   `cargo test -j 4 --offline`,
   `cargo check -j 4 --offline --features plugin,repl`, formatting checks for
   edited Rust files, and `git diff --check`. Resolve failures before release
   timing. All Cargo processes run serially, including the upstream build.
2. Build with `cargo build -j 4 --release --offline`. Verify arithmetic-loop
   instructions actually lose the redundant pair.
3. Run `benches/cli_benchmark.py` against the preserved pre-change executable,
   optimized executable, and the user's newly built Nu. Use five warmups,
   thirty samples, serial randomized order, exact expected output, empty stderr,
   successful status, and version/hash capture. Include startup, closures,
   custom calls, arithmetic, and 100/500/1000 definitions.
4. Separately measure an internal `timeit --output` arithmetic workload to
   distinguish execution from startup/compilation. Validate its computed sum;
   record raw samples and medians. Do not benchmark during compilation.
5. Recheck the real nu-std/nu_scripts compile-check acceptance with the existing
   corpus harness. Report unchanged or changed acceptance explicitly; compilation
   success does not establish whole-library runtime compatibility. Time only
   mutually accepted files if running the full corpus benchmark.
6. Record results here with paths to raw artifacts. Keep an optimization only
   with correctness evidence and useful measured results. Consider the later
   candidates individually after this phase, based on the remaining measured gap.

## Results

Implemented the first phase through the `optimize_statement_drains` subagent,
then reviewed and validated in the parent. The arithmetic loop now executes
seven IR instructions per iteration instead of nine. Branch targets, scope
boundaries, comments, lazy streams, returned error values, external exits, and
loop control have regression coverage. Eighteen snapshots changed only in IR
(empty loads/drains removed and branch addresses adjusted).

Validation: **187 tests passed**, plugin/repl feature check passed, edited Rust
formatting and `git diff --check` passed. Logs and executable hashes are in
`target/performance-investigation/validation.json` and adjacent logs.
No release-profile or allocator changes were combined with this optimization.

Fresh CLI comparison: five warmups, thirty measured samples per engine, serial
randomized order, exact stdout/stderr/status checks. Reference is the user's
newly completed default-feature Nu release build with mimalloc, not the earlier
no-default-features reference.

| CLI workload | Before (ms) | Optimized (ms) | Latest Nu (ms) |
|---|---:|---:|---:|
| Startup | 4.740 | 4.416 | 4.535 |
| Closure pipeline | 8.080 | 7.787 | 7.592 |
| Custom-command loop | 14.716 | 13.862 | 12.533 |
| Arithmetic 100k | 28.076 | 24.599 | 26.474 |
| Arithmetic 1m | 231.574 | 202.664 | 214.750 |
| Definitions 100 | 6.229 | 5.725 | 5.721 |
| Definitions 500 | 10.487 | 10.079 | 9.332 |
| Definitions 1000 | 15.965 | 15.590 | 14.982 |

Arithmetic CLI latency fell **12.5%** at one million iterations. Small startup
and non-loop differences should not be attributed to the removed loop pair;
these are whole-process timings, with normal machine and process-launch noise.
Raw samples, versions and hashes: `target/performance-optimization-cli/`.

The separate internal execution measurement also used five warmups and thirty
samples, validating the computed output each time:

| Execution-only workload | Before (ms) | Optimized (ms) | Latest Nu (ms) |
|---|---:|---:|---:|
| Arithmetic 100k | 22.761 | 19.925 | 19.775 |
| Arithmetic 1m | 220.809 | 198.016 | 195.510 |
| Custom-command loop | 9.608 | 9.214 | 7.645 |

One-million arithmetic execution improved **10.3%**, leaving about a **1.3%**
gap to latest Nu in this run, within the observed sampling variation. An
independent bootstrap of the thirty-sample medians puts the optimized/before
arithmetic ratio near 0.882–0.911 and optimized/Nu near 0.990–1.032 (descriptive
95% intervals; machine effects are not modeled). See
`target/performance-optimization-runtime/comparison.json`.
Custom-command execution remains about **20.5%**
slower than Nu, so eligible parameter/variable moves and temporary-register
reuse are useful next profiling targets. The CLI and internal runtime results
are different experiments; their medians cannot be subtracted to infer startup.
Raw samples: `target/performance-optimization-runtime/`.
`benches/runtime_benchmark.py` makes this comparison reproducible.

Corpus screening completed with **unchanged project acceptance on every file**:
42/64 nu-std files and 1364/1571 nu_scripts files, with no crashes or timeouts.
Latest Nu accepts 64/64 and 1513/1571 respectively. Both accept 42 standard-library
files and 1340 scripts. This remains partial compatibility; the optimization
does not claim to close those gaps.

Reference acceptance differs from the earlier no-default-features build on six
files. In particular the new build includes SQLite commands, while two scripts
using `query web` are now rejected. Exact acceptance deltas are saved in
`target/performance-investigation/corpus-acceptance-delta.json`; do not mistake
reference command-context changes for frontend regressions.

Corpus repeat timings completed with three warmups and ten measured runs per
engine on mutually accepted files:

| Corpus | Shared files | New sum of medians (ms) | Latest Nu sum (ms) |
|---|---:|---:|---:|
| nu-std | 42 | 239.654 | 251.062 |
| nu_scripts | 1340 | 6412.956 | 6400.291 |

These are compile/check process timings; this optimization targets runtime.
Project totals were about 2% higher than the earlier historical run, which was
not a same-session before/after corpus experiment. The new build is approximately
at parity with latest Nu on the shared script subset; this does not establish
full compatibility or pure-parser parity. Largest completion file (`mvn.nu`)
still takes 26.976 ms versus Nu's 21.824 ms and is a useful future compile-time
profiling case. Full records: `target/performance-optimization-corpus/`.

Next priorities remain profiling custom-command execution (parameter/variable
moves and register reuse), isolating runtime-command import cost, and then a
separate thin-LTO/allocator comparison if warranted. Keep compatibility fixes
in the existing corpus plan separate from this runtime optimization.
