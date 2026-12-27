# Research: next opportunities for custom-command performance

## Scope and method

This is research after the completed argument, parameter and result-collection
optimizations. Production code is unchanged. The adjacent Nushell checkout was
read only. Every Cargo compilation used `-j 4`; the diagnostic was built with
`cargo build -j 4 --release --offline --example custom_call_research`.
Every actual Nu invocation used `-n --no-std-lib`.

The latest separate-executable benchmark measured the small 100k call fixture
at 79.906 ms versus Nu's 76.931 ms, a 3.9% median gap. That tiny fixture does not
represent larger callees, mutable accumulators, captured values or streaming
commands. Nu also uses thin LTO and mimalloc while our project does not, so a
cross-executable ratio cannot identify the cause of a small difference.

The new diagnostic compiles original sources through each frontend, then runs
the resulting IR through the same executable, context and evaluator. Preparation
and compilation are outside the timer. Each variant gets five warmups and
thirty measured runs, serial randomized order, a fresh stack, and checked output
and exit status. The upstream parser is a dev-only independent reference. The
IR mutations are deliberately fixture-specific experiments, not production
optimizers or permission to apply a general rewrite. A second same-build run
isolates scope-context cost; its separate source and samples are archived as
`scope_probe.rs`, `scope-results.json` and `scope-samples.csv`.

Raw samples, exact archived source, build log, metadata, hashes, and register
counts are in `target/custom-call-research-2/`. `results.json` holds all samples;
`comparison.json` contains descriptive bootstrap ratios. The temporary example
was removed after the experiment. The production release and source hashes
were preserved and verified unchanged.

## Results

All durations below are milliseconds. Scalar uses 100k calls to `double`;
expression-heavy uses 20k calls to an eight-term arithmetic function; list
accumulation calls a function building 1500 list elements by self-assignment.

| Controlled variant | Scalar 100k | Expression-heavy 20k | List accumulation 1500 |
|---|---:|---:|---:|
| Current frontend | 77.540 | 32.826 | 8.615 |
| Drop explicit Caller stderr instruction | 76.563 | 32.458 | 8.567 |
| Value output context, omit Caller stderr | 75.498 | 32.806 | 8.628 |
| Omit known-empty nonzero call input load | 75.897 | 32.622 | 8.655 |
| Move overwritten list accumulator | 77.442 | 32.417 | 0.707 |
| Compact branch-free pure registers | 77.647 | 29.636 | 8.664 |
| Specialized source fixture | 24.547 | 18.443 | 0.617 |
| Upstream frontend, same evaluator/build | 75.524 | 30.286 | 0.558 |

The specialized scalar and expression fixtures manually substitute the known
function body at its one call site. The specialized list fixture writes
`$xs ++= [$i]`. These are upper-bound demonstrations on these known inputs,
not semantically general transformations. Other variants are measured one at
a time; their improvements must not be added together as a prediction.

## 1. Prioritize ownership-aware self-assignment

For `$xs = $xs ++ [$i]`, our generator loads/clones the current list before
storing the result. This retains an extra shared owner, preventing the shared
evaluator's in-place append path. Moving the old value instead changed this
fixture from **8.615 ms to 0.707 ms**, about **12.2 times faster**. The native
`++=` form measured 0.617 ms and upstream IR 0.558 ms.

Source evidence:

* Our `src/ir_generator/values.rs:395` lowers an ordinary RHS then stores it;
  it does not apply the upstream self-reassignment ownership pass.
* Upstream `nu-engine/src/compile/builder.rs:363::take_variable_since` can turn
  an eligible read into `TakeVariable` inside the RHS before the store.
* Upstream `compile/operator.rs` also checks read count and sourced-file hazards.
* The evaluator's `TakeVariable` retains the debugging/error-handler/top-level
  cloning fallback; it should be reused rather than bypassed.

Initial implementation should be limited to a plain mutable variable, one
semantic RHS read, a guaranteed subsequent store, and no branches, captures,
source, alias ambiguity or other possible readers. A smaller pure RHS subset is
acceptable. Preserve try/catch recovery, source/metadata visibility, parameter
aliases, captured readers and caller values. Test collections with observable
copy-on-write sharing as well as errors. Do not generalize from counting only
one visible IR load: nested/expanded readers can be hidden.

This does not speed the tiny integer `double` fixture, but it reveals a much
larger missed opportunity in realistic custom-command bodies.

## 2. Reuse registers in larger pure callees

Our builder allocates monotonically (`src/ir_generator/builder.rs:14`). The
shared evaluator allocates/initializes the full register vector on every call
(`nu-engine/src/eval_ir.rs:113`). The small double callee already uses two
registers in both frontends and showed no benefit from this probe.

The expression-heavy callee used **16 registers** locally versus upstream's
**3**. A conservative interval assignment for this branch-free fixture reduced
ours to three and execution from **32.826 ms to 29.636 ms**, a **9.7%** reduction.
The same-build upstream fixture took 30.286 ms. No inserted moves were needed.

A practical first allocator should handle only straight-line pure blocks with
a fully enumerated instruction read/write model. Keep incoming register zero
fixed, preserve operands that are simultaneously live at one instruction,
account for consuming versus borrowing operations, and skip unsupported
instructions. Preserve instruction/span/comment alignment. General loops,
error handlers, branch merges and closure capture lifetimes need a genuine
control-flow/liveness analysis before broad register reuse.

## 3. Remove redundant expression-call setup with correctness work

The scalar caller still emits explicit Caller stdout/stderr and loads an empty
temporary before a call. Upstream expression lowering uses Value stdout and no
explicit stderr instruction (`compile/redirect.rs:17`). On this known pure
fixture, matching that context reduced **77.540 ms to 75.498 ms**, **2.6%**, close
to upstream's 75.524 ms. Omitting a known-empty call register load separately
gave **75.897 ms**, **2.1%**. These are modest, fixture-specific gains.

Expression context changes affect `is-redirected`, nested calls, external
capture, stderr separation and file redirection. Missing an instruction is not
always equivalent to explicitly specifying Caller: call redirection guards
temporarily change stack state. A register load can be omitted only with a
definite-empty proof along every predecessor and every loop iteration; fresh
allocation alone is insufficient. Do not remove all empty loads or caller
redirections based on this experiment.

Investigate these as a separate correctness-oriented change after the more
valuable accumulator and larger-callee opportunities.

### A remaining scalar cost: inherited reflection context

The local top-level fixture records its `double` declaration in
`block.scope_bindings`; the upstream top-level fixture has no such snapshot in
this diagnostic context. Every custom call inherits the caller's active scope
binding vector via `gather_captures_without_parent`, so this metadata can cause
per-call cloning even though the scalar callee itself has no locals to expose.

A separate controlled rerun measured scalar baseline **78.070 ms**, omitting
only the root scope snapshot **76.323 ms**, and upstream **77.154 ms** in the
same executable/build. The expression-heavy fixture changed from 32.933 to
32.448 ms; list accumulation was unchanged. These are separate-run results and
must not be subtracted from the first table.

**Removing scope bindings is not a valid optimization:** it can change `scope`
reflection and visibility. A future implementation would need to share or cache
immutable scope context without dropping it, while preserving nested-command
visibility, source bindings, debugger behavior and the borrowed parent stack.
That probably belongs in the shared Nushell stack/runtime, which was not edited
for this research. This is another reason not to interpret the remaining tiny
`double` gap as pure call dispatch or parser cost.

## 4. Investigate guarded inlining last

Manually replacing the known scalar function call with its expression measured
24.547 ms instead of 77.540 ms; the expression-heavy equivalent measured
18.443 ms instead of 32.826 ms. This demonstrates substantial call-frame cost,
not a safe compiler optimization ready to apply.

Even the simple-looking substitution must preserve one-time, left-to-right
argument evaluation, type conversions and failures, parameter defaults/flags,
fresh local identity, recursion limits, debugger frames, metadata spans,
captures, reflective scope, return boundaries and redirections. A guarded
inliner needs a small explicit eligibility subset and dedicated conformance
coverage. It should not be introduced simply to win the `double` benchmark.

## Ranking and next implementation plan

1. Implement conservative overwritten-accumulator moves; validate a list/string
   self-assignment workload and all error/capture/alias safeguards.
2. Add straight-line register reuse for supported pure callees; validate
   larger-expression functions and unchanged scalar behavior.
3. Separately align expression-call setup and track definite-empty registers.
4. Evaluate guarded inlining after those changes, with explicit semantic limits.
5. Isolate LTO and allocator effects in a separate build experiment if a small
   cross-executable gap remains. The current research did not quantify them.

For each implementation, run focused semantics/IR tests, the full suite and
plugin/repl check, then checked runtime/CLI benchmarks against the preserved
binary and latest local Nu. Keep `-j 4`, serial Cargo, and `-n --no-std-lib`.
Measure large callees and accumulator bodies alongside the small call loop,
and watch 1000-definition compile latency. Recheck corpus acceptance. The
existing 199-test production build remains unchanged by this research.
