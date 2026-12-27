# nu-std and nu_scripts compatibility plan

## Target and constraints

Load, compile, and execute all upstream-valid, dependency-satisfied sources from
the pinned nu-std and nu_scripts corpora with matching observable behavior:
values/types, exports/imports, arguments, environment, streams, errors, exit
status, and file effects. A successful parser/process exit is not sufficient.

Keep the local lexer/parser/resolver/typechecker and direct IR compiler as the
production frontend. Use upstream protocol/runtime/command APIs without
falling back to upstream parsing or constructing upstream expression trees.
Upstream execution is the independent test oracle.

Use one implementation subagent at a time. All Cargo compilation, testing, and
checking uses `-j 4`. Every Nushell invocation uses `-n --no-std-lib`; library
sources must be explicitly imported through configured search paths.

## Audit findings

Baseline artifacts: `target/corpus-benchmark/report.md` and `results.json`.

| Corpus | Files | New accepted | New rejected | New crashes | New timeouts | Installed Nu accepted |
|---|---:|---:|---:|---:|---:|---:|
| nu-std tree, including std-rfc and tests | 64 | 4 | 53 | 7 | 0 | 49 |
| nu_scripts | 1,571 | 50 | 1,473 | 45 | 3 | 1,533 |

Only 2 std files and 47 nu_scripts files are accepted by both. These counts
overstate semantic coverage: the new resolver does not yet load module imports.
For example, `std/mod.nu` can exit successfully without loading its dependencies.

The audit subagent identified these dominant first-error categories in
nu_scripts: about 770 name/signature errors, 448 record-key errors, 98 incomplete
expressions, 39 invalid list items, and 39 lexer errors. These are first-error
buckets, not independent predictions of acceptance after fixes.

All 52 corpus crashes share the interpolation panic at `src/parser.rs:1130`.
The parser uses `expression()` inside interpolation where a full
subexpression/pipeline/statement list is needed. Separately, the lexer's
parenthesis scanner does not track quotes/comments, and interpolation chunks
reject valid escaped right parentheses.

The three timeout cases (`mvn.nu`, `sfdx.nu`, and `codex-completions.nu`) already
emit megabytes of diagnostics within two seconds. Measure parser/recovery and
diagnostic rendering separately before labeling them parsing performance bugs.

Deeper gaps include compile-time constants, module bindings, signature-driven
argument interpretation, attributes resolved through imported aliases,
script/main argument dispatch, source context, and runtime introspection.

The current oracle is mismatched: installed Nu is `0.116.0-nightly.2`, while
the project/stdlib use `0.118.1`. Installed Nu rejects the newer library's
`date diff` syntax. Command features also differ. Preserve this comparison but
use a same-revision, same-feature oracle for compatibility gates.

A matching existing debug executable was found at
`../nushell/target/debug/nu`: version `0.118.1`, commit
`d78bff30fbadeeedc94fe75e273813e85cebec0c`. It checks all 64 standard-library
sources and 1,513/1,571 nu_scripts files successfully. Its command feature set
is broader than the new compiler's and its debug timings are not comparable to
release timings. Use it immediately as a correctness oracle, with a matched
release/feature profile prepared for performance comparisons later.

A same-revision release oracle is now available at
`target/nu-matched/release/nu`, built offline with `-j 4 --no-default-features`
and the same Rust toolchain. This avoids comparing release timings to a debug
binary. It accepts 63/64 std files and 1,512/1,571 scripts: sqlite-dependent
sources differ from the full-feature debug oracle. Its host still includes
commands such as `nu-cmd-extra`, so it is closer in features, not identical.
Artifacts: `target/corpus-matched-release-before-modules/results.json`.

An interim randomized serial runtime check (three warmups, ten samples, exact
stdout/status verified) keeps the earlier optimization gains: 1,000 definitions
take 14.14 ms locally, 17.55 ms in matched release Nu and 22.66 ms in installed
Nu; 100k arithmetic iterations take 26.54 / 25.66 / 43.07 ms respectively.
The matched version's loop is slightly faster than the new frontend, unlike the
older installed reference. These are interim results before module changes,
not the final requested benchmark. Artifact:
`target/compatibility/performance-after-expressions.json`.

## Sequential implementation batches

### 1. Correct interpolation and bound failure behavior

Components: `src/lexer.rs`, `src/parser.rs`, diagnostic reporting.

- Parse interpolation contents as full subexpressions, including pipelines and
  multiple statements. Track nested quotes, escapes, comments and delimiters.
- Replace panic paths with diagnostics and progress-guaranteed recovery.
- Bound cascading diagnostics/output without accepting invalid input.
- Regressions: `$"(1 | into string)"`, `$"(echo 1 | length)"`, `$"(1; 2)"`,
  nested quoted strings, and escaped literal parentheses.

Gate: no corpus crashes; deterministic bounded behavior on the former timeout
inputs; valid interpolation agrees with the oracle and malformed input fails.

### 2. Repair the high-impact grammar cohorts

Components: parser context handling and lexer word boundaries.

- Skip newlines/comments in signatures and retain descriptions. Cover defaults,
  optional/rest parameters, flags, completers and multiline I/O declarations.
- Handle punctuated bare record keys/values, module/command names, and list
  items such as `-device` by syntactic context. Preserve math and flag parsing.
- Support leading-pipe continuation and correct multiline expression parsing.
- Accept bare `record`/`table` shapes, relevant type names, attributes on
  exported declarations, optional/dynamic cell paths, ranges and missing
  datetime/duration/filesize/binary syntax needed by the next corpus failures.
- Explicitly test value kinds: a punctuated first record key must not silently
  turn the record into a closure.

Gate: target cohorts progress through parsing; existing invalid syntax remains
invalid; the whole corpus is rescanned to expose subsequent errors.

### 3. Establish source, constant, and module semantics

Components: compiler/session ownership, resolver, a source/module-loading layer,
runtime registration, attributes/defaults.

- Pin source revisions and command features. Classify source mode, dependency
  requirements, and failures by lex/parse/import/resolve/typecheck/IR/runtime.
- Give source units stable AST/span/type ownership and runtime mappings;
  imported definitions must not collide or be registered repeatedly.
- Evaluate constants at compile time with correct lexical bindings and
  const-capable commands. Reject non-const commands; support valid constant
  pipelines/defaults/paths/attributes without general runtime evaluation.
- Resolve files and directory `mod.nu` relative to the importer and library
  search paths. Track dependencies, cache lifetime/invalidation and cycles.
- Implement private/exported declarations, constants, aliases, submodules,
  selected/glob imports, namespace imports, re-exports and module `main`.
- Implement `source`, `source-env`, `export-env`, hide and overlays with their
  correct lexical/environment effects. Remove unsupported silent no-op success.
- Publish no partial module state on failed compilation; preserve executable
  aliases, captures and shadowing across files and REPL submissions.

Gate: importing `std` loads real dependencies and exposes callable commands and
constants. Fixture module trees verify visibility, re-exports, environment,
cycles, source-relative paths, overlays and failed imports against the oracle.

### 4. Match signature shapes, types, and parser-aware commands

Components: resolver, typechecker, call lowering, attributes and metadata.

- Normalize arguments using resolved `SyntaxShape` information: cell paths
  (`get a.b`), filepaths/globs, row conditions (`where a > 1`), implicit closure
  parameters, named/rest arguments and completion references.
- Resolve imported/multiword command heads before choosing argument boundaries
  or falling back to an external command.
- Match pipeline inputs/outputs, null/optional values, collection/range typing,
  and supported annotations. Do not disable validation or coerce everything to
  `any` to increase the pass count.
- Resolve custom/imported/aliased attributes (`attr test` and related testing
  aliases), examples, docs and signatures using proper const semantics.
- Provide source/scope metadata for IR-only blocks and adapters for upstream
  commands that otherwise assume upstream AST bodies or source compilation.

Gate: differential cases for get/where/update, const defaults, exported
attributes, signatures and completions agree in values, errors and effects.

### 5. Complete executable-host behavior

Components: `src/main.rs`, `src/runtime.rs`, `src/repl.rs`.

- Separate script path from arguments; dispatch main/subcommands with proper
  defaults, flags and help behavior.
- Set file context (`FILE_PWD`, `CURRENT_FILE`, `PROCESS_PATH`), working
  directory, source locations and `$nu.current-exe` consistently.
- Support the startup/include-path and invocation flags used by library worker
  subprocesses. Dynamic source compilation must enter the new frontend.
- Preserve environment propagation, streams, stdout/stderr bytes, process exit
  status, signals, early returns, and persistent declarations/aliases.
- Match the oracle command-feature profile and provide fixture plugins/tools
  where sources depend on them.

Gate: CLI and REPL differential tests cover main arguments, nested imports,
source-env, worker processes, errors/exits and persistent state.

### 6. Validate complete library/application behavior and benchmark again

- Run the matched nu-std tests and examples after actual module loading works.
  Check exported values/commands, annotations, environment modules and source
  introspection. Supply fixtures for interactive/time/random/filesystem cases.
- Classify nu_scripts into modules, completions, themes/config, applications,
  tests, and intentionally invalid/version-specific sources.
- Import and invoke completers with fixture tools; compare resulting data for
  themes/config; exercise application entry points with declared arguments and
  controlled external services. Compare values, output, exit status, environment
  and filesystem changes. Do not run arbitrary top-level scripts in bulk.
- An oracle-invalid file is an expected rejection. Missing dependencies are
  separately documented/provisioned; unsupported syntax/semantics cannot be
  hidden as a dependency skip.
- Keep minimized regressions in normal CI and the pinned full corpus in a
  broader CI job. Track false acceptance, crashes and timeouts by stage.
- Rerun the corpus benchmark and existing definition/arithmetic probes on
  equivalent successful workloads, distinguishing startup, diagnostics,
  compilation and runtime costs.

Final gate: all upstream-valid, dependency-satisfied sources load/compile, and
their applicable library tests and runtime fixtures behave equivalently. Any
remaining gap must stay visible as unfinished compatibility work.

## Execution and reporting

### Progress

- Audit complete; the baseline and reduced failure examples are recorded above.
- Batch 1 implemented and reviewed. Forty focused tests passed. A release scan
  of all 1,635 files reports zero crashes and zero timeouts, versus 52 crashes
  and three timeouts originally. Acceptance is 4/64 nu-std files and 53/1,571
  nu_scripts files; the remaining failures expose later grammar/semantic gaps.
  Artifacts: `target/corpus-after-batch1/results.json`.
- Batch 2 implemented and reviewed. Focused differential and snapshot checks
  passed. A release corpus scan accepts 7/64 nu-std files and 743/1,571
  nu_scripts files, with zero crashes/timeouts. This includes signature trivia,
  contextual record/list words, pipeline continuations and exported attributes.
  Artifacts: `target/corpus-after-batch2/results.json`.
- The native literal/optional-path batch is implemented: duration, filesize,
  date and binary values, scalar algebra, annotation shapes, hyphenated fields
  and optional-path runtime behavior. Seventy focused tests passed; the wider
  suite's one lexer snapshot regression was corrected by making the binary
  prefix token own its opening bracket, then library/integration tests passed.
  A release scan accepts 7/64 nu-std files and 1,217/1,571 nu_scripts files with
  zero crashes/timeouts. Artifacts: `target/corpus-after-literals/results.json`.
- The expression batch adds unary `not`, word comparisons, heterogeneous
  equality, guarded matches, richer ranges, backtick literals and punctuation
  flags. The complete default suite passes 156 tests. A follow-up implements
  native list-rest patterns and replaces an exposed unresolved-variable panic
  with diagnostics; 71 focused tests pass afterward. The final release scan
  accepts 9/64 nu-std files and 1,243/1,571 nu_scripts files with zero crashes
  and zero timeouts. Artifacts:
  `target/corpus-after-expressions-fixed/results.json` and
  `target/compatibility/tests-after-expressions.log`.
- The module foundation is implemented: sources share stable local arenas;
  imports resolve real exported commands/constants/submodules; constant
  pipelines use native const-capable calls; source/use execute through native
  keyword IR metadata, preserving source-env isolation and atomic export-env
  behavior. Differential fixtures and actual std/math + nu_scripts theme
  invocation pass. The complete default suite passes 164 tests. A release scan
  now accepts 6/64 std and 1,225/1,571 scripts, with zero crashes/timeouts: the
  lower count exposes dependency errors previously hidden by no-op imports.
  Artifacts: `target/corpus-after-modules/results.json` and
  `target/compatibility/tests-after-modules.log`.
- Module stage follow-ups remain: constant-valued import/source paths, overlays,
  persisted exported aliases/type aliases, full attribute resolution, and
  dependency cache/refresh behavior. Signature-driven arguments, multiline
  parenthesized command continuation and remaining grammar now block full std.
  Module/runtime compatibility remains unfinished until its explicit gates pass.
- The next grammar/cell-path batch is complete: multiline parenthesized calls
  and math, interpolation/operator list words, `$` closure parameters, empty
  subexpressions, forced builtin lookup, and signature-selected native cell
  paths (including custom/default/constant arguments). All 126 focused tests
  pass. A release scan accepts 8/64 std and 1,273/1,571 scripts with zero
  crashes/timeouts. Artifacts: `target/corpus-after-grammar-paths/results.json`
  and `target/compatibility/tests-after-grammar-paths.log`.
- Row-condition normalization now follows resolved signatures and lexical
  bindings; flags bind underscore variables, aliases capture native targets,
  and collect lowers directly. Real std/assert success/failure fixtures pass.
  A release scan accepts 16/64 std and 1,322/1,571 scripts, without crashes or
  timeouts. The wider suite exposed one stale test expecting collect rejection;
  it is being updated to verify the supported behavior. Artifacts:
  `target/corpus-after-rows/results.json` and
  `target/compatibility/tests-after-rows.log`.
- Constant paths and attributes now use lexical bindings with incremental,
  cached native const evaluation. Imported aliases such as std/testing's test
  attributes and table-valued example metadata work; source-relative path self,
  attached long-switch values and whole-keyword boundaries are tested. The
  pinned nu-cmd-extra command context supplies standard-host commands.
  Ninety-three focused tests pass. The release scan accepts 35/64 std files and
  1,328/1,571 scripts, with no crashes/timeouts. Full std remains blocked by
  expression else branches and dynamic/union inference, among later host gaps.
  Artifacts: `target/corpus-after-const-attrs/results.json` and
  `target/compatibility/tests-after-const-attrs.log`.
- The final bounded core batch adds expression else branches and explicit catch
  parameters, selects overload outputs from pipeline input, and fixes dynamic
  arithmetic while preserving errors for incompatible static inputs. The full
  default suite passes 178 tests. Plugin/REPL compilation also passes; a stale
  plugin AST visitor dereference was fixed during that check. Code is frozen
  for benchmark runs. Full `use std` still fails at std/help row normalization.

### Final benchmark checkpoint

- Build/check/test commands used `-j 4`. Reference Nu invocations used
  `-n --no-std-lib`. Corpus bodies were not bulk executed.
- Final matched-release census: 42/64 std files and 1,364/1,571 scripts accepted;
  zero crashes and zero timeouts. The reference accepts 63 std files and 1,512
  scripts. Of the script results, 170 reference-valid files still fail locally,
  while 22 local successes rejected by this reference need validation/version
  classification. This is not full Nushell compatibility.
- The matched corpus timing run uses three warmups and ten measured samples on
  each mutually accepted unchanged source. Sums of per-file medians are
  234.78 / 227.70 ms (new / Nu) for 42 std files and 6,317.34 / 5,062.19 ms for
  1,342 scripts. The new CLI includes IR registration; Nu uses nu-check, so this
  is not a pure-parser or equivalent-runtime speed comparison.
- Checked execution uses five warmups and thirty measured samples with exact
  output/status checks. At 1,000 definitions: 222.50 ms original baseline,
  15.72 ms current, 22.89 ms installed Nu, 18.58 ms matched Nu. At 100k arithmetic
  iterations: 46.16 / 27.85 / 41.85 / 25.63 ms respectively. The new frontend
  preserves the earlier optimization gains, but matching Nu is faster on the
  arithmetic loop. These timings include startup, compilation and execution.
- Artifacts: `target/cli-benchmark-final/report.md`,
  `target/corpus-benchmark-final-matched/report.md`,
  `target/compatibility/tests-final.log`, and
  `target/compatibility/check-features-final.log`. Reusable runners are
  `benches/cli_benchmark.py` and `benches/corpus_benchmark.py`.
- The installed-release comparison also completed with three warmups and ten
  samples. On mutually accepted sources, sums of per-file medians are
  215.42 / 268.42 ms (new / installed Nu) for 37 std files and
  6,654.25 / 7,132.66 ms for 1,349 scripts. Installed Nu is older
  (`0.116.0-nightly.2`), so use the matching 0.118.1 comparison to assess current
  relative performance. Artifact:
  `target/corpus-benchmark-final-installed/report.md`.

Remaining priority work: std/help row predicate boundaries; match-or patterns;
punctuated aliases/parameter names and remaining collection-shape errors;
overlays and persisted alias/type-alias execution; CLI main/argv and file host
behavior; local metadata/dynamic-compilation adapters; full controlled library
tests and classified application runtime fixtures. The final compatibility
gate above has not passed.

Complete each batch with one implementation subagent, review its diff, run
focused/full tests as appropriate with `cargo ... -j 4`, and record the new
corpus outcomes before starting the next batch. Preserve unrelated existing
workspace changes. Recheck the plan against newly exposed failures rather than
assuming each first-error category is the complete issue list.

Benchmark command:

```sh
cargo build -j 4 --release --offline --bin new-nu-parser
python3 benches/corpus_benchmark.py
```

All reference Nu commands, including controlled subprocess launches in runtime
fixtures, use `-n --no-std-lib` and explicit library include paths.
The upstream testing harness spawns `$nu.current-exe` without `--no-std-lib`.
For worker-process tests, use a documented temporary harness copy that supplies
both required flags; preserve the original corpus and record this adaptation.
Selected library tests may also be invoked directly in controlled host fixtures.
