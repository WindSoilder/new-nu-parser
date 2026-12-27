# Custom-call result optimization plan

## Evidence and goal

The latest completed execution benchmark measured 100k scalar custom calls at
85.820 ms for this compiler and 77.337 ms for the user's Nu release build,
leaving about an 11% gap. Both callees use two registers. The caller still emits
`Call; Collect; BinaryOp` for `$total + (double $i)`; upstream omits that Collect.

Earlier controlled research ran both frontends' IR through the same evaluator
and build. The already-implemented argument/parameter changes measured
85.985 ms; additionally removing the known scalar fixture's result collection
measured 79.575 ms, close to upstream IR's 78.198 ms. This motivates a narrowly
proven result-collection optimization, not unconditional stream elision.
See `target/performance-gap-research/{report.md,ir-ab-results.json}`.

Preserve the current release executable in
`target/call-result-research/before-new-nu-parser`, with hashes in
`baseline-metadata.json`. The expected baseline is the previously validated
193-test build (`c05c58418f8efff9d8fd1de2d4ce964541fe598f54f154397165626269bcbbf7`).
Existing dirty compatibility/performance changes must be preserved.

Every Cargo build/check/test uses `-j 4`; every actual Nu invocation uses
`-n --no-std-lib`. Run one implementation subagent at a time, Cargo serially,
and benchmarks only after compilation finishes. The sibling Nushell checkout
is read-only. Production remains our independent frontend/direct IR path.

## Correctness boundary

`nu-engine/src/eval_ir.rs::collect` materializes streams, transforms pipeline
metadata and treats uncaptured external stdout specially by draining/waiting.
`BinaryOp` implicitly materializes slow-path operands, but this does not make
removing Collect safe for arbitrary command results or declared scalar types.
The call instruction also merges incoming pipeline exit futures into results.

Therefore the first change will target only a **right operand evaluated with
no pipeline input**, whose producer is a current-compilation custom definition
with a body proven to return a materialized value and no stream metadata/exit
provenance. Keep general Collect behavior, left-operand ordering, `$in`,
redirections, pipelines, native commands and opaque/imported runtime commands
conservative. Do not alter the shared evaluator.

## Implementation

1. Build a conservative set of eligible local custom declarations once during
   runtime registration, after completed signatures are available and before
   lowering any body. Key it by resolved declaration IDs; do not match names
   or trust declared/inferred return types.
2. Initially prove only simple expression bodies: scalar literals, actual
   parameter loads, supported arithmetic/comparison/boolean expressions and
   unary negation/not as appropriate. A single-expression nested block or
   non-redirected pipe element can be transparent. Require every syntactic
   operand to pass the proof. Support a simple tail `return` only if its normal
   and early-return behavior is explicitly established and tested; otherwise
   conservatively leave it out. It is fine to start narrower than upstream.
3. Reject unknown expressions, calls inside the callee, pipelines, I/O, source,
   aliases, nested callables, input reads, captures/non-parameter variables,
   control flow and other uncertain cases. Reject body statements that can
   forward input. This keeps successful results on the Value path with no
   pipeline metadata or exit futures. Error behavior must remain unchanged.
4. Make that proof available to direct IR generation using existing runtime
   bindings/shared analysis. Bound analysis by the relevant body nodes; avoid
   scanning the whole compiler for every call, recursive expansion, or an
   O(number-of-calls × body-size) check in the hot lowering path. Use an
   iterative traversal or a safe explicit bound for deep user syntax.
5. In binary RHS lowering, omit the redundant Collect only for a direct call
   (or one transparent single-expression wrapper) to an eligible declaration.
   The RHS is already lowered with `None` input and BinaryOp consumes it
   immediately. Do not broaden the generic `collect_value` helper to unknown
   call contexts; an otherwise pure callee could inherit input exit futures
   when invoked in a pipeline. Reject explicit redirects and actual alias
   rewrites. Preserve argument materialization and source spans.
6. Keep instruction/span/comment arrays and branch/scope targets consistent by
   generating the shorter sequence directly. Do not introduce an unsafe IR
   splice, upstream Expression objects, parser fallback, register allocator,
   global redirection rewrite, LTO or allocator change.

## Tests and measurements

The implementation subagent runs focused structural and differential tests,
then stops editing for parent review and complete validation.

* Positive IR: `def double [x: int] { $x * 2 }` has no result Collect directly
  before BinaryOp when called as RHS. Test multiple/scalar parameter kinds,
  simple nesting, short-circuit behavior and error propagation where supported.
* Negative IR: a scalar return annotation does not prove materialization;
  unknown/native/streaming commands, pipelines, `$in`, captures, alias
  rewrites, redirects, sourced code, complex control flow and uncertain return
  forms retain collection. Check incoming pipeline/exit provenance is never
  accidentally covered by a globally enabled proof.
* Differential execution: preserved baseline and/or dev-only independent
  upstream parser for scalar values, Value::Error, arithmetic failures,
  left-to-right effects, external stdout/stderr and failures, try/catch/finally,
  loop/return boundaries, metadata and pipeline input. Preserve all previous
  argument ordering and parameter ownership regressions.
* Parent runs `cargo test -j 4 --offline`, reviews expected IR snapshots,
  `cargo check -j 4 --offline --features plugin,repl`, edited-file formatting,
  and `git diff --check`; then `cargo build -j 4 --release --offline`.
* Run checked runtime and CLI harnesses against the preserved project binary,
  optimized binary and `/home/windsoilder/projects/nushell/target/release/nu`:
  five warmups/thirty samples, serial randomized order, validated values,
  stdout/stderr/status and binary hashes. Include custom calls 10k/100k,
  arithmetic, list parameters, closures, startup and 100/500/1000 definitions.
  Investigate material regressions rather than interpreting one noisy median.
* Re-screen nu-std and nu_scripts against the prior results. Expected project
  acceptance is 42/64 and 1364/1571, with no crashes/timeouts. This is still
  partial compile-check compatibility, not whole-library runtime equivalence.
* Record results and raw artifact paths below. Retain the optimization only
  with correctness evidence and a useful measured gain.

## Execution results

Completed by the `optimize_call_results` subagent, followed by parent review,
full validation and fresh benchmarks.

Implementation:

* `src/runtime/materialized_results.rs` builds the proof once during runtime
  registration, after signatures and module registration and before any body
  lowering. The cache stores resolved runtime declaration IDs.
* Only single-expression bodies composed of literals, actual parameter loads,
  supported binary operations and `not` qualify. Transparent nested blocks and
  non-redirected pipe elements are supported. Tail return, captures, input,
  nested calls, pipelines, source, I/O, statements, and complex control flow are
  deliberately left unsupported. Traversal is iterative and bounded.
* `IrGenerator::is_materialized_rhs_call` checks only the no-input RHS site.
  It rejects native/imported runtime commands, caret/forced builtins, plugin
  wrappers, actual alias rewrites, pipelines and redirections. The generic
  collection helper and left-operand ordering remain unchanged.
* The target caller's result Collect count falls from one to zero (23 to 22
  total block instructions); the Call now directly precedes BinaryOp.
  Both before/after IR dumps are saved beside the validation logs.

Validation: **199 tests passed**, including 65 focused tests. Plugin/repl
feature check, release build, edited-file formatting and `git diff --check`
passed. No snapshot updates were necessary. Regressions cover source results,
forced external shadowing, alias and pipeline provenance, lazy ordering,
Value::Error, arithmetic failure and try/finally. A native test command
advertises scalar output but returns a lazy stream; its caller retains Collect
and fully consumes the stream before the error is handled, demonstrating that
annotations alone do not enable the optimization.

Executable/source hashes and logs:
`target/call-result-validation/validation.json` and adjacent files.
The project release profile, allocator and sibling checkout were not changed.

Fresh execution-only measurements used five warmups and thirty measured runs,
serial randomized order and checked results/status. Reference is the same
user-built latest local Nu executable, always with `-n --no-std-lib`.

| Workload | Before (ms) | Optimized (ms) | Latest Nu (ms) |
|---|---:|---:|---:|
| Arithmetic 100k | 19.797 | 20.251 | 20.459 |
| Arithmetic 1m | 197.213 | 199.008 | 199.339 |
| Custom calls 10k | 8.710 | 8.039 | 7.704 |
| Custom calls 100k | 86.997 | 79.596 | 77.753 |
| Fresh-list parameter | 4.608 | 4.613 | 4.828 |

The targeted 100k custom-call workload improved **8.5%**, leaving a **2.4%**
median gap to latest Nu in this run, compared with about 11% before this change.
The 10k case improved **7.7%**. Arithmetic and list timings remain close to the
baseline. Independent median bootstrapping gives a descriptive 95% optimized/
before ratio of 0.887–0.928 for 100k calls and optimized/Nu of 0.988–1.038;
therefore the small remaining Nu difference is within observed sampling
variation. These intervals do not model all machine effects.
Raw data: `target/call-result-runtime-benchmark/{results.json,comparison.json}`.

Fresh end-to-end CLI results, also five warmups/thirty measured samples:

| Workload | Before (ms) | Optimized (ms) | Latest Nu (ms) |
|---|---:|---:|---:|
| Startup | 4.680 | 4.430 | 4.551 |
| Closure pipeline | 8.003 | 7.542 | 7.327 |
| Custom calls 10k | 13.756 | 12.586 | 12.141 |
| Arithmetic 100k | 25.500 | 24.752 | 26.445 |
| Arithmetic 1m | 202.409 | 203.229 | 215.880 |
| Definitions 100 | 6.008 | 5.703 | 5.635 |
| Definitions 500 | 10.566 | 10.436 | 9.538 |
| Definitions 1000 | 16.641 | 16.237 | 15.283 |

The end-to-end custom-call fixture improved about **8.5%**. Definition workloads
remain near-linear. Small non-target differences are process/machine variation
and must not all be attributed to this one removed loop instruction.
Raw records: `target/call-result-cli-benchmark/results.json`.

All 1635 corpus files were re-screened. There were **no acceptance changes for
either engine**: project remains 42/64 nu-std and 1364/1571 nu_scripts; latest Nu
accepts 64/64 and 1513/1571. No crashes or timeouts occurred. This remains partial
compile-check compatibility rather than whole-library execution equivalence.
Raw records: `target/call-result-corpus-screen/results.json`.

More complex return proofs and expression redirection remain possible future
work. The optimization is complete at this conservative boundary; it does not
claim that all custom-command shapes or build configurations match upstream.
