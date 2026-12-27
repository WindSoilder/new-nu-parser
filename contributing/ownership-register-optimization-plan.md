# Ownership and registers in custom commands

Implement the two measured opportunities in [the research](custom-call-next-research.md).

1. Before storing a plain mutable variable, move its previous value when its RHS
   contains exactly one direct read and only transparent value instructions.
   Reject calls, branches, nested assignments, deferred code and origin-sensitive
   reads. Use the evaluator's existing `TakeVariable` guards for top-level stacks,
   error handlers and debugging. Shared values still use normal copy-on-write.
2. Compact registers in executable bodies containing only straight-line scalar
   instructions. Keep register zero fixed, keep simultaneous operands distinct,
   and preserve instruction positions and all metadata. Reject unsupported
   instructions, including ranges with embedded register operands and control flow.
3. Exercise shared values, repeated reads, alias/closure readers, error recovery,
   arithmetic operand lifetimes and rejected instruction sets. Run the full suite
   and plugin/repl check with Cargo `-j 4`, then build release with `-j 4`.
4. Benchmark checked outputs against the preserved current executable and latest
   Nu, including the expression-heavy and accumulator workloads. Every Nu process
   uses `-n --no-std-lib`. Recheck stdlib/nu_scripts acceptance.

Redirection changes and general inlining remain separate work: the research
experiments do not establish their compatibility for arbitrary calls.

## Implementation and validation

Completed both passes. The assignment proof inspects only the freshly emitted
RHS instruction range, using an explicit whitelist and one matching runtime
variable ID. Instructions for calls, closures, branches, nested stores, pipeline
copies and origin-preserving reads reject the whole rewrite. This also catches
readers introduced by alias expansion without relying on visible syntax alone.
No instruction positions or metadata change.

Register compaction runs on registered executable bodies after parameter moves.
It shares one operand visitor between interval analysis and rewriting, reserves
register zero, and expires intervals only before a later instruction. A heap of
active intervals avoids a linear search through every physical slot per value.
Unsupported blocks remain unchanged. The eight-term benchmark callee uses three
registers instead of sixteen. The production frontend still constructs IR
directly and uses no upstream parser fallback.

Validation: `cargo test -j 4 --offline` passed all **204 tests**;
`cargo check -j 4 --offline --features plugin,repl`, formatting and `git diff
--check` passed. Tests cover repeated/shared values, alias and deferred readers,
cell-path assignment, error recovery, overlapping arithmetic operands, metadata,
unsupported branches/calls/embedded range operands, and independent upstream
evaluation. Reviewed two snapshot updates: only three eligible assignment loads
became takes. Release build used `cargo build -j 4 --release --offline --bin
new-nu-parser`.

## Measured results

Five warmups and thirty measured samples, serial randomized execution. Every
result, exit status and stderr was checked. `timeit --output` excludes startup
and compilation. All Nu invocations use `-n --no-std-lib`. The baseline is the
preserved executable immediately before these changes; the Nu reference is the
user's release executable from the adjacent checkout, reporting version 0.118.1.
Cross-executable ratios still include build-profile and allocator differences.

| Runtime workload | Before (ms) | After (ms) | Latest Nu (ms) |
|---|---:|---:|---:|
| List accumulator, 1500 items inside a command | 9.156 | 0.775 | 0.692 |
| Eight-term expression, 20k custom calls | 33.822 | 32.010 | 30.412 |
| Tiny custom command, 100k calls | 79.849 | 79.516 | 78.564 |
| Tiny custom command, 10k calls | 7.952 | 7.961 | 7.834 |
| Fresh list parameter | 4.580 | 4.619 | 4.943 |
| Arithmetic, 100k iterations | 19.973 | 19.520 | 19.946 |
| Arithmetic, 1m iterations | 196.822 | 189.715 | 198.507 |

The accumulator workload is **11.8 times faster**; the expression-heavy workload
takes **5.4% less time**. These improve work inside custom commands. The tiny
call-dispatch fixture is essentially unchanged and remains about 1.2% slower
than the separate Nu executable. Small movements elsewhere are insufficient to
claim an additional general speedup.

CLI timings also used five warmups and thirty samples with checked output.
1000 definitions measured 17.271 ms after versus 17.576 ms before (Nu 16.383 ms).
One million arithmetic iterations measured 212.890 ms versus 212.870 ms before;
there is no material CLI regression in these cases.

The corpus compile/check screen is unchanged: **42/64** stdlib sources and
**1364/1571** nu_scripts sources accepted locally, versus Nu's 64/64 and
1513/1571. No newly rejected files, crashes or timeouts. This checks compilation
acceptance, not full runtime compatibility.

Artifacts are under `target/ownership-register-optimization/`: `runtime/` and
`cli/` contain raw samples, workload sources, reports, binary hashes and Nu
version metadata; `corpus/` contains all per-file results;
`corpus-comparison.json` records acceptance changes. Validation logs,
`source-before.json` and `before-new-nu-parser` preserve the starting point.
