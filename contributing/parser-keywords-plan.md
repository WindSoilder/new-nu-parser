# Parser keyword implementation plan

## Current implementation status

All six implementation phases are complete. This frontend now has dedicated
local syntax for all **38 upstream keyword command names** (37 without the
optional plugin runtime), plus the separate `exit` form. **No keyword names
from the audit remain absent.** This is name-level coverage, not complete
Nushell grammar or behavior parity. Supported subsets and remaining limitations
are recorded in the phase notes and README. The audit below is retained as the
starting baseline.

## Scope and inventory

Audit date: 2026-12-29. The upstream inventory was delegated to a subagent
inspecting the sibling Nushell checkout at `d78bff30f`; the local comparison
uses this repository at `a244f87`. The inventory is the starting baseline;
phase status notes below track subsequent implementation.

**Audit baseline: Nushell implements 38 distinct keyword command names. This parser handles 14
with dedicated syntax, and supports one more (`plugin use`) through a separate
preparation pass. There are 23 missing keyword names.** The 14 existing forms
are not a claim of complete Nushell compatibility.

| Configuration | Upstream names | Dedicated local syntax | Additional local support | Missing names |
| --- | ---: | ---: | ---: | ---: |
| Without `plugin` | 37 | 14 | 0 | 23 |
| With `plugin` | 38 | 14 | 1 (`plugin use`) | 23 |

The denominator counts multiword commands separately, including the `export`
and `overlay` group heads. Nushell's explicit
[keyword tables](../../nushell/crates/nu-parser/src/parse_keywords.rs) contain
37 names, including `plugin use`. They omit `collect`, whose
[command implementation](../../nushell/crates/nu-cmd-lang/src/core_commands/collect.rs)
returns `CommandType::Keyword` and whose
[compiler handling](../../nushell/crates/nu-engine/src/compile/keyword.rs)
is essential. The complete inventory is therefore 38, rather than 37.
Comparing only those tables would give 22 missing names with plugins enabled.

`else`, `in`, `catch`, and `finally` are grammar clauses, not separate keyword
commands. Literals/operators such as `true`, `null`, and `not` are outside this
count. `do`, `hide-env`, `overlay list`, and `exit` are ordinary upstream builtins.
`generate completions` inspects keyword metadata but is itself an ordinary builtin.

### Existing local syntax: 14 names

| Area | Names | Current implementation |
| --- | --- | --- |
| Bindings | `let`, `mut` | `AstNode::Let`, with mutability metadata |
| Definitions | `def`, `extern`, `alias` | Dedicated nodes, resolver declarations, direct runtime registration/alias expansion |
| Conditions and exceptions | `if`, `match`, `try` | Dedicated nodes and direct IR control flow |
| Loops | `for`, `while`, `loop` | Dedicated nodes and loop lowering |
| Jumps | `return`, `break`, `continue` | Dedicated nodes and checked control flow |

Evidence: [parser dispatch and AST](../src/parser.rs),
[resolver](../src/resolver.rs), [typechecker](../src/typechecker.rs),
[IR lowering](../src/ir_generator.rs), and
[runtime declaration registration](../src/runtime/definitions.rs).

At the audit baseline, aliases did not persist into later REPL submissions;
Phase 5 adds native persistent alias adapters. Declaration flags/help, match
guards, and full upstream signature behavior remain incomplete.

### Baseline missing names: 23

| Area | Count | Missing names | Planned phase |
| --- | ---: | --- | --- |
| Constants and type aliases | 2 | `const`, `type` | 2 |
| Pipeline syntax | 2 | `collect`, `where` | 3 |
| Source/script loading | 3 | `source`, `source-env`, `run` | 4 |
| Modules and scope | 4 | `module`, `use`, `hide`, `export-env` | 5 |
| Exports | 8 | `export`, `export alias`, `export const`, `export def`, `export extern`, `export module`, `export type`, `export use` | 5 |
| Overlays | 4 | `overlay`, `overlay hide`, `overlay new`, `overlay use` | 6 |

Imported runtime signatures do not implement these keywords. The
[call lowerer](../src/ir_generator/calls.rs) rejects ordinary calls to imported
keywords with `Parser declarations require direct declaration lowering`.
At the audit baseline, `collect` had a regression test for that rejection in
[IR call tests](../tests/ir_calls.rs), and the `where` branch was a commented
TODO. Phase 3 replaces that rejection test with checked-collection coverage.

### Baseline special case: `plugin use`

At the audit baseline, with the `plugin` feature, [plugin import preparation](../src/plugin_imports.rs)
recognizes a generic `AstNode::Call`, loads signatures before resolution, and
records imports that lower to no runtime operation. This works for literal
names/paths, with scope and failure tests in [plugin import tests](../tests/plugin_imports.rs).
At the audit baseline it did not have dedicated syntax or constant-expression operands.
Phase 2 below records its completed migration.

Count it as existing, limited support, not as an absent keyword. Phase 2 moves
it into a dedicated AST form and shares constant evaluation. Thus **24 upstream
names need new dedicated syntax: 23 missing names plus this migration**.

## Architecture: implement language syntax in this parser

Use the existing local pipeline:

```text
local lexer -> local AST -> ordered resolution/preparation -> typechecking
            -> direct Nushell IR -> existing IR engine
```

The parser recognizes language constructs and produces explicit nodes. It does
not derive their grammar from `Command::signature`, disguise declarations as
runtime calls, or perform file loading while constructing syntax. The resolver
and a shared preparation layer apply compile-time effects in lexical order.
Runtime commands may supply ordinary execution services after syntax has been
resolved; they do not own the language grammar.

1. Add AST forms such as `Const`, `TypeAlias`, `Collect`, `Where`, `Source`,
   `Run`, `Module`, `Use`, `Hide`, `Export`, `ExportEnv`, `Overlay`, `PluginUse`,
   and `Exit`. Represent related forms with typed fields/enums: `Export` wraps
   a declaration; `Overlay` has explicit actions; `Source` distinguishes
   normal and environment sourcing. Do not create eight independent export
   parsers or implement subcommands by matching strings during execution.
2. Keep syntax construction independent of engine mutation and file I/O.
   Resolve imports/constants and update frontend scope in source order;
   preserve the existing predeclaration behavior for custom commands where
   Nushell permits it. Avoid a blanket global import pass that makes later
   imports visible to earlier code.
3. Keep constants, types, declarations, modules, and overlay visibility in
   explicit frontend scopes, with stable local-to-runtime ID mappings.
   Compile imported source through this lexer/parser, retain its arenas, and
   map source spans without copying raw `NodeId`s between unrelated compilers.
4. Stage engine changes in one working-set transaction. Merge after strict
   compilation succeeds. Compilation failure must not publish declarations
   or frontend session state. Report irreversible runtime effects as such.
5. Lower the resolved node directly to IR or a small local runtime adapter.
   Do not call upstream `nu_parser::parse`, invoke upstream parse-keyword
   helpers, construct upstream `Expression` trees, or delegate compilation to
   Nushell's AST compiler.
6. Keep strict and editing parsing on the same grammar. Editing requests may
   inspect cached module/plugin metadata but must not load files, run commands,
   or mutate the committed engine. Update AST traversal and completion sites
   when adding every new node.

## Implementation sequence

### Phase 0: establish shared frontend rules

Implemented foundations: [the local keyword inventory](../src/keywords.rs),
shared reserved-name validation and keyword completion, safe word boundaries
for the new forms, and declaration-only subexpression scope preservation.
Source-loading interfaces remain part of Phase 4.

- Add a local inventory of language forms for dispatch, completion, name
  validation, and feature availability. Keep the parser functions explicit;
  this inventory is not a command-signature-driven parser.
- Centralize syntax/context diagnostics for unsupported declarations, invalid
  pipeline/redirection positions, malformed subforms, and keyword names used
  as declaration names. Preserve words used as strings/record keys and explicit
  external calls through `^`.
- Extend [the target grammar](grammar.md) alongside each implemented construct;
  it currently describes several planned forms, not their implementation status.
- Define a shared source loader and compile-time scope interface for later
  phases. Factor out existing literal/default-value evaluation rather than
  adding independent evaluators for every new keyword.

Acceptance: existing syntax still parses and executes; incomplete new syntax
produces bounded editing diagnostics; keyword recognition has no engine effects.

### Phase 1: `exit` through explicit syntax and host control flow

Implemented: dedicated `AstNode::Exit`, integer/non-returning typechecking,
direct IR calls to the existing Exit builtin, structured host exit outcomes,
CLI/REPL status propagation, job/plugin cleanup, and lazy-output exit handling.
The local grammar reserves command names whose first word is exactly `exit`;
`exit-status`, data strings/record keys, and `^exit` are preserved. This is an
intentional difference from upstream's ordinary shadowable builtin. The
[exit tests](../tests/exit.rs) cover syntax, diagnostics, runtime and host
control flow, signed statuses, job warnings, streams, and subprocess behavior.
The full `repl` suite, focused `plugin,repl` tests, and a pseudo-terminal smoke
test validate the implementation. The terminal smoke test checks status 7 and
restoration of echo/canonical terminal flags.
The checklist below records the implementation design.

This is the first user-visible implementation milestone. It is additional to
the upstream keyword count: Nushell's
[Exit command](../../nushell/crates/nu-command/src/shells/exit.rs) is an ordinary
builtin and is already included in our default runtime context.

The original gap was at the host boundary. `runtime::evaluate_block` preserves
`ShellError::Exit { code, abort }`; [ReplHost](../src/repl.rs) previously converted
it to a text error, and [the batch CLI](../src/main.rs) treated it as an ordinary
failure. Both hosts now preserve the requested status as control flow.

Implementation:

1. Parse `exit [code-expression] [--abort]` into
   `AstNode::Exit { code: Option<NodeId>, abort: bool }`, with syntax validation
   for operand count, flags, and statement boundaries. Define the local
   reservation/shadowing rule explicitly because upstream treats `exit` as a
   normal command; retain `^exit` as an external call. Do not special-case
   strings such as `source.trim() == "exit"` in the terminal loop.
2. Resolve the optional expression normally, require an integer, and type the
   construct as non-returning. A failed argument expression still reports its
   own error. Default status is 0; preserve the upstream i64-to-i32 status
   conversion and let the operating system apply its process-status rules.
3. Lower this node to an IR invocation of the mapped upstream Exit builtin.
   Reuse its existing job cleanup and structured signal; no new upstream IR
   instruction or process termination inside the library is needed.
4. Add an explicit host outcome, for example
   `SubmissionOutcome::Exit { code: i32, abort: bool }`. Recognize the structured
   error before converting ordinary errors to text. Check execution, lazy
   output consumption/rendering, and deferred exit-status handling, since
   closures can raise exit while streams are being consumed.
5. Set the REPL engine's interactive state, leave the editor loop on exit,
   drop the editor and host/plugin resources, and return the requested code
   to `main`. Handle the same signal for `-c` and `--run` files, stopping all
   later statements/files. Only the executable entry point terminates the
   process; embedding callers receive the explicit outcome.
6. Preserve Nushell's control-flow rules: `try/catch` cannot swallow exit;
   normal exit unwinds `finally`; `--abort` bypasses `finally`. Here `--abort`
   controls language unwinding, not `std::process::abort`. Respect the existing
   warning/cleanup behavior for live jobs, and avoid bypassing plugin cleanup.

Acceptance tests: bare `exit`, `exit 7`, an evaluated status expression,
negative/out-of-range statuses against upstream, invalid types/extra arguments,
exit from a function/loop/closure, exit raised while draining a stream,
`try/catch/finally`, and `exit --abort`. Host tests must not terminate the test
process. CLI subprocess tests assert the requested status and absence of later
output; a terminal smoke test checks prompt exit and restoration of terminal state.

### Phase 2: `const`, `type`, and native `plugin use`

Implemented: dedicated `Const`, `TypeAlias`, and `PluginUse` nodes; resolved
compile-time values; declaration-site type expansion; runtime constant/type
metadata and REPL persistence; shared local-AST evaluation for defaults and
plugin operands; native const-capable builtin adapters; and import scope/
transaction compatibility. Keyword recognition does not run commands or load
registries. There are now 17 upstream keyword names with dedicated local
syntax (plus `exit`), leaving 21 missing upstream names from the original
38-name inventory.

Tests in [const/type coverage](../tests/const_types.rs) and
[plugin imports](../tests/plugin_imports.rs) cover lexical order and shadowing,
invalid/self-referential aliases, annotations, captures/defaults, non-runtime
initializers, source spans, feature-independent syntax, later prompts, and
failed-submission rollback. `Compiler::with_engine` reconstructs expanded
runtime type metadata in local arenas, so callers must query `span_offset()`
before lexing an added source, as the library example already does.
Validation passed with `-j 4`: full default and `plugin,repl` suites, focused
const/type/import/completion/REPL tests after the final persistence fixes,
and a `repl` build. Formatting and diff whitespace checks also pass.

This is a staged constant subset: literals/collections, references, supported
arithmetic/comparison/logic/concatenation/membership operators, interpolation,
inclusive ranges, cell paths, conditionals, and const-capable builtin pipelines.
Command list spreads, closures, and general multi-statement constant blocks
remain unsupported. Type aliases cover the existing local annotation grammar;
runtime shape import preserves structural types but not specialized
path/directory argument-parsing behavior. Use quoted dashed member syntax such
as `$nu.'temp-dir'` while bare dashed cell paths remain a separate grammar gap.
The checklist below records the implementation design.

- Parse `const name [: type] = expression` into a dedicated declaration.
  Generalize the small evaluator in [parameter defaults](../src/runtime/definitions.rs)
  into a local AST constant evaluator. Start with literals, collections,
  constant references, operators, and interpolation; add supported constant
  command operations through explicit value-based adapters. Reject ordinary
  runtime variable dependencies and arbitrary command execution. A minimal
  constant subset must be documented rather than presented as full parity.
- Make constant values available during subsequent resolution and through
  runtime constant metadata. Preserve annotations, lexical shadowing,
  declaration order, and REPL persistence; a constant is not just an immutable
  runtime `let`.
- Parse `type Name = type-expression` separately from generic type parameters.
  Extend the existing `TypeDecl` arena with aliases, resolve uses in variable,
  parameter, input/output, and nested type annotations, and diagnose cycles
  and invalid references. Preserve declaration-order visibility and keep
  parameter completers on parameters, not on type aliases.
- Introduce `AstNode::PluginUse`; update import preparation, resolution,
  lowering, and completion to consume it instead of examining generic call
  head strings. Use the common constant evaluator for name/path/options.
  Preserve the existing plugin feature gate and registry transaction behavior.

Acceptance: `const root = 'tools'; plugin use $root` reaches preparation using
the constant value when enabled; an equivalent ordinary `let` dependency is
diagnosed. Constants/types survive later REPL submissions. Existing plugin
scope, shadowing-policy, and rollback tests remain covered during migration.

### Phase 3: `collect` and `where`

Implemented: dedicated `Collect`/`Where` nodes, `CheckedCollect` lowering,
optional once-only closure invocation, explicit environment retention, and
streaming filtering through locally compiled predicate closures. `RowCondition`
owns an implicit row parameter; ordinary closure operands retain their usual
scope. Field normalization, logical precedence/negation, captures, nested
paths, errors, deferred exits, and editor traversal use the local frontend.
The [pipeline keyword tests](../tests/pipeline_keywords.rs) cover these cases.
Validation passed for full default and `plugin,repl` suites, the `repl` build,
and final focused pipeline/IR/constant/completion tests after spacing/depth
and `$in` handling refinements. Formatting and whitespace checks pass.
There are now 19 upstream keyword names with dedicated syntax (plus `exit`),
leaving 19 missing names from the original 38-name inventory.

`--keep-env` deliberately retains environment changes, as requested by this
plan. The pinned upstream compiler currently ignores that flag; this is an
intentional improvement rather than a claim of identical upstream behavior.
Parenthesized row expressions do not expand bare fields or automatically
unwrap a computed closure result; closure variables/member operands remain
supported. Keyword `--help` handling remains follow-up work for these forms,
as with several existing direct syntax forms.

- Parse `collect [closure-expression] [--keep-env]` into its own node. Lower
  stream materialization with `Instruction::CheckedCollect`, preserving
  pipefail/deferred status checking. If a closure is provided, invoke it once
  with the collected value and honor `--keep-env`; reuse local closure call
  lowering or runtime `do` services, not upstream compiler functions.
- Parse `where` row conditions into an explicit predicate form. Introduce
  an implicit row binding and normalize field references in the appropriate
  predicate positions; keep bare comparison values as values. For example,
  `where size > 2` refers to a row field, whereas the `file` in
  `where type == file` is a string. Preserve logical-expression precedence.
- Accept explicit closures and closure-valued expressions as separate
  predicate operands. Lower predicates to local IR-backed closures passed
  to the existing filtering runtime implementation. Keep its streaming
  behavior, captures, and error propagation.

Acceptance: collection completes before later effects; closure invocation
count, environment behavior, and failed-process statuses match upstream.
Row predicates, `$it`, nested cell paths, explicit closures, captures,
malformed/incomplete conditions, and short-circuit logic work through the
local AST. Replace the existing expected `collect` rejection with success tests.

### Phase 4: `source`, `source-env`, and `run`

Status: **implemented**. Typed `Source`/`Run` nodes feed the shared
`source_loading::prepare[_with_stack]` API before resolution. Imported ASTs use
the same compiler arenas with a preserved primary root and source spans. Paths
are evaluated with ordered lexical constants; source-relative/cwd/library
search retains canonical identities and rejects cycles, 64-file nesting, and
files over 16 MiB. CLI and REPL use this preparation API, which also prepares
plugins; editing never loads files. Direct IR invokes small local runtime
services, including a local frontend for full reparse. FileVarsGuard restores
file context across errors/exit. Sourced declarations/constants/types and
ordinary variables persist into later REPL submissions; isolated script and
source-env names do not. Script main flags use the existing local argument
resolver, including flags after the path and normalized dashed flag variables.

Coverage: `tests/source_loading.rs` checks local syntax, lexical order, nested
paths, current stack/local constant library paths, scope/env boundaries, main
arguments and pipeline input, cached versus reparsed files, file context,
failure transactions, editing, persistence, `null`, and exit. Keyword help,
main subcommands, and declaration options remain existing frontend limits;
the module/export syntax belongs to Phase 5.

- Add typed source/script nodes and resolve constant paths using source-file
  location, shell cwd, and the applicable library directories. Retain resolved
  source identities so runtime cwd changes cannot select different code.
  Handle missing files, nested relative imports, cycles/depth, and source spans.
- Parse included files with this parser before ordinary execution. `source`
  makes declarations available in the caller's compile-time scope and executes
  its statements at the source site. `source-env` prepares an isolated body
  and propagates environment changes without leaking its private declarations.
  Preserve file context and restore it on success, error, and exit. Support
  upstream's `null` no-op behavior.
- Give `run` an isolated script scope and optional `def main` entry point;
  bind main arguments in order without leaking script declarations/environment
  into the caller. Parse `run` flags before the filename; flags after the
  filename belong to the script. Support pipeline input/output and exit status.
- Implement `run --full-reparse` through a local compilation service using
  this frontend. The upstream
  [Run implementation](../../nushell/crates/nu-command/src/misc/run.rs) invokes
  `nu_parser::parse` on that path, so forwarding it unchanged would violate
  this design. Reuse parser-independent helpers only, and diagnose any
  temporarily unsupported option explicitly.

Acceptance: sourced definitions resolve later in the same source unit;
ordinary runtime variables cannot supply compile-time paths; `source-env` and
`run` respect their different scope/env boundaries. Test cached versus reparsed
files, main arguments, nested file context, `null`, failures, and exit propagation.

### Phase 5: modules, imports, exports, and `hide`

Status: **implemented**. Typed `Module`, `Use`, `Hide`, `Export`, and
`ExportEnv` nodes feed owned module/export tables and ordered resolver frames.
Inline modules contain declarations/imports; file and directory modules use the
shared bounded source loader and canonical cycle checks. Export modifiers reuse
the existing declaration parsers, including attributes before `export def`.
Top-level export wrappers are accepted; exporting an alias as `main` is rejected.
Import patterns cover named/list/wildcard/nested members, main command naming,
constant namespaces and explicit type imports. Hide records scoped declaration
identities, retains module handles for reimport and preserves constant bindings.
Runtime registration maps private/exported commands, constants, types, modules
and environment blocks to engine IDs without upstream expression trees.
Environment blocks execute in order when `use` activates a module (including
empty/selective imports); top-level `export-env` executes at its statement.
Persistent native alias adapters evaluate fixed arguments in local IR and
forward evaluated values to builtin/custom/external targets. Modules and their
exports survive later submissions; strict failures leave committed state alone.
Completion uses cached/inline export metadata without source loading or command
execution. There are now **34 upstream keyword names with dedicated local
syntax**, plus the additional `exit` form; **4 overlay names remain**.

The implementation is a documented module subset. Upstream virtual/standard
library discovery, reload/removal reconciliation and importer deprecation
warnings remain outside it. Existing signature/declaration-option gaps still
apply. General keyword help remains pending; the bare `export` group/help uses
the existing runtime help service. Native aliases deliberately have no upstream
AST alias object, so AST expansion introspection through `scope aliases` is
unavailable. See the 13 [module tests](../tests/modules.rs), the source-loading tests
and completion tests for supported behavior. The checklist below records the
implementation design.

This phase covers 12 missing command names: `module`, `use`, `hide`,
`export-env`, and the eight `export` names.

- Add local module arenas containing declarations, constants, types, nested
  modules, export tables, and environment blocks. Support inline and file
  modules using the shared loader. Register only supported exported members
  into runtime metadata, with explicit ID mappings and IR bodies.
- Parse `export` as a modifier of supported declaration syntax: `alias`,
  `const`, `def`, `extern`, `module`, `type`, and `use`. Reuse their parsers
  and attach export intent. Enforce module/export contexts and handle the
  bare group head/help. Preserve custom-command attributes and flags.
- Parse import patterns for module-only imports, named members, lists, and
  wildcard imports. Resolve command prefixes and collisions explicitly.
  Implement re-exports through `export use`; type aliases are imported by
  explicit member/wildcard patterns, not fabricated command prefixes.
- Implement `hide` as a lexical visibility operation rather than deleting
  arbitrary global engine state. Preserve nested scopes and aliases.
- Parse `export-env` as a block belonging to a module. Its body is compiled
  locally and executed when the module's environment is activated, not while
  constructing syntax. Keep runtime environment activation distinct from
  compile-time declaration visibility.
- Extend committed REPL state and completion snapshots for modules, aliases,
  constants, and types. Completion must use these scopes instead of runtime
  signatures as a substitute for module/import syntax.

Acceptance: exported/private names, aliases, types, constants, nested modules,
re-exports, import patterns, hiding, declaration order, environment activation,
errors, and later REPL submissions have explicit parity tests. Reuse the
Phase 4 loader tests for file modules and circular imports.

### Phase 6: overlays

Status: **implemented**. A typed `OverlayAction` describes the group, new, use
and hide forms. The resolver maintains owned overlay frames and an ordered
active set per lexical scope, with explicit hidden-name masks and stable local
IDs. Imports, declarations, constants, variables, type aliases and aliases move
with their owning overlay. Runtime registration publishes mapped engine scopes;
small native adapters perform only the already-resolved environment actions.
`overlay list` remains an ordinary runtime command.

Supported syntax includes constant operands, `use null`, `as`, `--prefix`/`-p`,
`--reload`/`-r`, `--keep-custom`/`-k` and `--keep-env`/`-e`. File overlays use the
shared bounded loader, notice changed file bytes and compile refreshes through
this frontend. Reload removes dropped direct exports while preserving custom
names and independent imports in other overlays. Environment blocks run for
new/changed/reloaded modules; ordinary reactivation retains its saved environment.
New/hide/reactivation preserve PWD/OLDPWD, while export-env may intentionally cd.
File context is restored, including on exit. Compilation failure publishes no
overlay/session state. Parser/completion requests inspect only cached and inline
metadata and never load files or activate environments.

Committed hidden overlays retain metadata for later parsing and completion.
The pinned engine's delta merger does not update an existing overlay's origin,
so a versioned private module marker preserves current origins and export maps;
local lookup, completion and `scope modules` exclude that marker. Variables
retained through independent overlays are kept by identity rather than deleted
globally. Existing general module reload reconciliation is still a subset:
transitive changes to dependency files, importer warnings and all upstream
cross-module reexport reconciliation remain follow-up work. General keyword
help and aliases of overlay actions are not implemented; the bare overlay group
and `overlay --help` use the existing help service. These limits do not remove
any of the four overlay keyword names from direct syntax coverage.

The 12 tests in [overlay coverage](../tests/overlays.rs) cover explicit actions, order,
rename/prefix, hidden/reactivated commands/aliases/variables/types, selective
environment/custom retention, file refresh and deleted exports, cwd/file
context, structured exit, rollback, shared imports, and side-effect-free
completion. The checklist below records the implementation design.

- Parse `overlay new`, `overlay use`, and `overlay hide` as actions of an
  explicit overlay node. Handle bare `overlay` as the group form/help; preserve
  ordinary `overlay list` command behavior.
- Maintain ordered active overlay scopes in the frontend and map them to
  runtime scope/environment state. Add module-backed activation, `as` naming,
  prefix behavior, and nested visibility rules.
- Implement hide/reactivation and `--keep-custom` / `--keep-env` with matching
  declaration and environment behavior. Overlay changes at one REPL prompt
  must affect subsequent parsing and completion.

Acceptance: activation order, hiding/reactivation, prefixes, renamed overlays,
custom declarations, environment retention, errors, and REPL persistence match
the sibling checkout. No ordinary runtime call is responsible for parse-time
scope mutation.

## Completion criteria and verification

For each phase, add parser/AST tests, useful resolver/typechecker diagnostics,
IR execution tests, and editing/completion cases for the new behavior. Add
host/subprocess tests for observable lifecycle behavior. Compare selected
cases with Nushell in development tests only; the production path remains
this frontend. Keep name-level coverage separate from full behavior parity.

Use `-j 4` for every build/test command, including the feature combinations:

```sh
cargo test -j 4
cargo build --features=repl -j 4
cargo test --features=repl -j 4
cargo test --features=plugin,repl -j 4
cargo fmt --all -- --check
```

Run focused tests while implementing each phase, then the applicable broader
suite. Phase 1 can ship independently; Phase 3 can follow Phase 0 without
waiting for constants. File loading depends on shared scope/constants;
modules depend on those and type aliases; overlays depend on module visibility
and committed REPL state. Update the inventory as each form lands.

## Upstream reference entry points

- [Keyword tables and name validation](../../nushell/crates/nu-parser/src/parse_keywords.rs)
- [Statement/keyword dispatch](../../nushell/crates/nu-parser/src/parse_expressions.rs)
- [Source, run, where, and plugin preparation](../../nushell/crates/nu-parser/src/parse_source.rs)
- [Core command registration](../../nushell/crates/nu-cmd-lang/src/default_context.rs)
- [Keyword compiler dispatch](../../nushell/crates/nu-engine/src/compile/call.rs)
- [Collect and other keyword IR behavior](../../nushell/crates/nu-engine/src/compile/keyword.rs)
- [Exit builtin](../../nushell/crates/nu-command/src/shells/exit.rs)
- [Exit unwinding in the IR engine](../../nushell/crates/nu-engine/src/eval_ir.rs)
- [Job cleanup and process exit helpers](../../nushell/crates/nu-engine/src/exit.rs)
- [REPL handling of exit](../../nushell/crates/nu-cli/src/repl.rs)
