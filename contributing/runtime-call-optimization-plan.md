# Runtime call optimization plan

## Goal and evidence

Reduce custom-command execution overhead while preserving our independent
frontend and direct public Nushell IR generation. Every Cargo build/check/test
uses `-j 4`; every Nu invocation uses `-n --no-std-lib`. Research and
implementation subagents run one at a time. The adjacent checkout is read-only.

The research subagent completed
`target/performance-gap-research/report.md`. It compared both frontends' IR in
the **same executable, context, evaluator and build**, excluding parsing and
compilation. Four warmups and twenty samples per variant ran in randomized
serial order with checked output and exit status.

| Variant | 100k scalar calls (ms) | Fresh-list append (ms) |
|---|---:|---:|
| Current IR | 94.243 | 7.079 |
| Skip scalar-argument collection | 86.960 | 6.926 |
| Move eligible parameter | 93.109 | 4.869 |
| Both | 85.985 | 4.852 |
| Both plus fixture-only result collection removal | 79.575 | 4.822 |
| Upstream IR, same evaluator/build | 78.198 | 4.633 |

Skipping redundant argument collection saves about 7.7% in the scalar fixture.
Moving the single-use list parameter saves about 31.2% in the list fixture;
moving an integer has little benefit. Both scalar callees already use two
registers, so register reuse is not the first target for that function.

This establishes a generated-IR gap independently of parser cost and build
settings. It does not quantify the separate effects of LTO or mimalloc.
The mutations in the diagnostic are fixture-specific research, not a safe
general optimizer. Raw evidence and exact archived diagnostic source are in
`target/performance-gap-research/ir-ab-results.json` and that directory.

Preserve the pre-change project executable:
`target/performance-gap-research/before-new-nu-parser`, SHA-256
`8b4a516329389cfd81af8b5ad52b48676b342d1c560d811df936623aa4d7132c`.
The user-built reference is `../nushell/target/release/nu`, version 0.118.1,
revision `d78bff30fbadeeedc94fe75e273813e85cebec0c`. It has mimalloc/default
features/thin LTO; the project uses the system allocator/default release
profile. Keep these settings unchanged for this IR optimization.

## Implementation

Assign a separate implementation subagent after the completed research.

1. **Skip collection for arguments already known to be values.** Replace the
   unconditional argument `Collect` in `src/ir_generator/calls.rs` with the
   existing conservative `IrGenerator::collect_value` helper. Keep collection
   for `$in`, calls, pipelines, unknown producers and lazy streams, including
   the last argument. Preserve left-to-right stream materialization before
   later argument effects, nested-call argument-stack ordering, named/rest/
   spread arguments, attached external flags and glob conversion. Do not infer
   materialization solely from a command's declared output type.
2. **Move eligible single-use parameters.** After generating a registered
   command or closure body, replace eligible `LoadVariable` instructions with
   `TakeVariable`. Restrict this to real parameters in its completed signature,
   a single non-origin-preserving IR load, and conservative proof that no later
   or deferred code can read the variable. Include required/optional/rest/named
   parameters, or explicitly document a smaller initial supported subset.
   Exclude loops (backward edges), source/source-env including resolved alias
   calls, nested captures/callees, ambiguous alias expansions and uncertain
   cases. Match resolved variable IDs rather than names. Prefer skipping a
   complex case to adding an unsafe or expensive analysis.
3. Build reusable eligibility information once and scan each generated block;
   avoid whole-AST rescans for every parameter or definition. Preserve the
   earlier near-linear 1000-definition behavior. Reuse existing capture
   analysis where helpful. Global AST node counts alone are insufficient:
   aliases can reuse a reference node in multiple executions, and nested code
   can capture a parameter. Conservative nested-callable exclusions are valid
   for the initial implementation.
4. Parameter replacement must preserve instruction indexes, spans, comments,
   scope regions and branch targets. Use the shared evaluator's existing
   `TakeVariable` runtime guard: it falls back to cloning for debugging,
   top-level persistence or active handlers. Do not change that evaluator,
   move top-level locals or arbitrary captures, or construct upstream ASTs.
5. Add meaningful structural and differential runtime regressions. Cover
   scalar/ordinary arguments and `$in`, named/rest/spread/default parameters,
   multiple reads, repeated aliases, hidden reads/captures (including transitive
   custom callees), loops, sourced files, try/catch/finally, early return,
   recursion, error values, lazy stream ordering, external output/failures,
   and scope/metadata behavior. Use the dev-only upstream parser only as an
   independent oracle; no production fallback.

Defer broad result-collection removal, redirection rewrites, general register
allocation, allocator/LTO changes and parser/startup optimization. Unknown
streams have different materialization and uncaptured-child waiting semantics;
the fixture-only gain does not establish a safe general rewrite.

## Validation and measurement

The implementation agent runs focused tests, then hands off complete edits.
The parent reviews them and runs full verification. Cargo processes run
serially; no compilation runs alongside benchmarks.

* `cargo test -j 4 --offline`, reviewed expected IR snapshots,
  `cargo check -j 4 --offline --features plugin,repl`, edited Rust formatting,
  and `git diff --check`. Resolve failures before timing.
* `cargo build -j 4 --release --offline`. Inspect actual IR: scalar argument
  collection is absent; safe parameters use `TakeVariable`; excluded cases
  retain loads. Verify preserved executable hashes.
* CLI benchmark: preserved project binary, optimized binary, and user-built
  latest Nu; five warmups/thirty measured samples, randomized serial order,
  checked stdout/stderr/status and version/hash metadata. Include startup,
  closures, custom calls, arithmetic and 100/500/1000 definitions.
* Execution-only benchmark: retain existing cases, add custom calls at 100k
  iterations and fresh-list append (`seq 1 1000`, 300 calls). Five warmups and
  thirty measured samples, checked sums. Report same-session before/after
  results and remaining Nu gaps separately.
* Re-screen all nu-std and nu_scripts files against the previous corpus results.
  Expected project acceptance remains 42/64 and 1364/1571, without crashes or
  timeouts. This is compile-check compatibility, not whole-library execution.
* Record test counts, versions, hashes and raw artifact paths below. Investigate
  material regressions before completion.

## Execution results

Completed by a separate `implement_runtime_calls` subagent after research,
then reviewed, fully validated and benchmarked by the parent.

Implementation:

* Call arguments reuse the existing conservative `collect_value` helper.
  `$in`, unknown producers and potentially lazy arguments retain collection.
* Registered commands and closures support required, optional/default, named
  and rest parameter moves. Eligibility combines signature IDs, captured
  variable exclusion, one syntax read and one IR load. Bodies containing loops,
  sources, nested callables, actual alias rewrites or reflective metadata/scope
  calls are skipped. Origin-sensitive loads remain loads. The evaluator's
  existing debugging/error-handler guards remain intact.
* During testing, the alias guard was refined: the resolver sets expanded parts
  even for ordinary calls, so the pass compares those parts to the original
  parts and rejects actual rewrites rather than every normalized call.
* The postpass changes opcodes in place, preserving IR metadata and indexes.
  Code inspection confirms the scalar callee now uses `TakeVariable`, and its
  caller has no `Collect` on the ordinary scalar argument. The uncertain
  command-result collection is intentionally retained.

Validation: **193 tests passed**, including 59 focused tests; plugin/repl feature
check, edited-file formatting and `git diff --check` passed. Five reviewed
snapshots changed only through `Collect` removal and adjusted instruction/branch
indexes; frontend output and register counts stayed unchanged. The sourced-file
regression returns the sourced parameter itself after an earlier direct read,
so it detects premature consumption rather than merely checking a copied value.
Logs, source/executable hashes and final acceptance checks are in
`target/runtime-call-validation/validation.json` and adjacent files.

Fresh execution-only results: five warmups/thirty measured samples, serial
randomized order, checked computed results and process status. Both project
binaries retain identical release-profile and allocator settings.

| Workload | Before (ms) | Optimized (ms) | Latest Nu (ms) |
|---|---:|---:|---:|
| Arithmetic 100k | 19.858 | 20.041 | 20.015 |
| Arithmetic 1m | 198.269 | 196.002 | 196.912 |
| Custom calls 10k | 9.343 | 8.594 | 7.765 |
| Custom calls 100k | 93.593 | 85.820 | 77.337 |
| Fresh-list parameter | 7.058 | 4.626 | 4.887 |

Custom-call execution improved **8.0–8.3%**. Its gap to latest Nu is about
**11%**, down from about 21% in the previous measurements. The fresh-list
workload improved **34.5%**. Arithmetic execution stays close to the baseline
and latest Nu. Raw samples: `target/runtime-call-benchmark/`.

Fresh end-to-end CLI results, also five warmups/thirty measured samples:

| Workload | Before (ms) | Optimized (ms) | Latest Nu (ms) |
|---|---:|---:|---:|
| Startup | 4.456 | 4.341 | 4.683 |
| Closure pipeline | 7.472 | 7.580 | 7.793 |
| Custom calls 10k | 13.921 | 13.047 | 12.401 |
| Arithmetic 100k | 25.200 | 24.438 | 25.801 |
| Arithmetic 1m | 201.098 | 206.925 | 214.446 |
| Definitions 100 | 5.594 | 5.710 | 5.966 |
| Definitions 500 | 9.866 | 10.181 | 9.602 |
| Definitions 1000 | 15.281 | 15.817 | 15.311 |

The initial end-to-end arithmetic result was 2.9% higher despite unchanged
arithmetic IR and execution-only timing. A focused forty-sample paired rerun
with a new random seed measured 201.843 ms optimized versus 204.889 ms before,
reversing that small difference; no stable arithmetic regression was found.
Both the original and recheck samples are retained. Definitions 1000 remain
near-linear, with a 0.54 ms higher median in this run (sampling intervals
for the medians overlap); no additional optimizer rewrite was justified.
Raw CLI data: `target/runtime-call-cli-benchmark/`; arithmetic recheck and
identical-IR evidence: `target/runtime-call-validation/arithmetic-*.json`.

Re-screening all 1635 corpus files found **no acceptance changes for either
engine**. Project acceptance remains 42/64 nu-std and 1364/1571 nu_scripts;
latest Nu accepts 64/64 and 1513/1571. No crashes or timeouts occurred. This
remains partial compile-check compatibility, not whole-library runtime parity.
Raw records: `target/runtime-call-corpus-screen/results.json`.

Remaining candidates are the uncertain command-result collection and expression
redirection behavior, followed by separate profile/allocator experiments.
They require their own correctness analysis; this completed change does not
alter them or claim full runtime parity.
