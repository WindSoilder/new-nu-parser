# New Nushell Parser

Experimental new parser for Nushell with the aim to eventually replace the old parser (including related data structures, such as EngineState).

To inspect the compiler stages, run `cargo run -- example.nu`.

The IR backend currently uses the Nushell checkout in `../nushell` as its source
for all Nushell crates. CI uses `WindSoilder/nushell` and pins that checkout to
`d78bff30fbadeeedc94fe75e273813e85cebec0c` (`0.118.1`); use the same revision
locally so the generated IR and its execution engine share the same types.

Build with the matching sibling checkout:

```sh
# Run from the parent directory of new-nu-parser.
git clone https://github.com/WindSoilder/nushell.git nushell
git -C nushell checkout d78bff30fbadeeedc94fe75e273813e85cebec0c
cd new-nu-parser
cargo test
cargo run -- --run examples/execute.nu
```

The example mixes variables, a custom command, a closure, pipelines, `try` /
`catch` / `finally`, and file redirection. It writes `direct-ir-example.txt` in
its working directory and prints `total=12, completed=true`.

`--run` executes directly generated Nushell IR and hides compiler stage debugging;
execution output is still streamed to stdout. Inspection mode prints compiler
stages by default; `--no-print` hides them. Runtime errors
and subprocess failures produce a failing exit status. Each CLI file compiles
and runs independently. The runtime context includes Nushell's language and
shell commands plus a small `print` implementation; it does not load user
configuration or startup hooks. Enable `plugin` for plugin support and `repl`
for the interactive shell. `-c SOURCE` executes a command without a script file.

The REPL displays structured results using Nushell's table renderer, including
its table themes, colors, and streaming output. Text byte streams retain their
original bytes and `null` results stay silent. Display hooks, including the
upstream default's automatic expanded view on wide terminals, are not applied.

The library supports caller-owned engine state, stack, and pipeline input:

```rust
use new_nu_parser::{compiler::Compiler, lexer::lex, parser::Parser,
    resolver::Resolver, runtime, typechecker::Typechecker};
use nu_protocol::{PipelineData, Span, engine::Stack};

let mut engine = runtime::default_context();
let source = b"def double [x: int] { $x * 2 }; double 21";
let mut compiler = Compiler::with_engine(&engine);
let offset = compiler.span_offset();
compiler.add_file("example.nu", source);
let (tokens, error) = lex(source, offset);
assert!(error.is_ok());
compiler = Parser::new(compiler, tokens).parse();
assert!(compiler.errors.is_empty());
let mut resolver = Resolver::new(&compiler);
resolver.resolve();
compiler.merge_name_bindings(resolver.to_name_bindings());
assert!(compiler.errors.is_empty());
let mut checker = Typechecker::new(&compiler);
checker.typecheck();
compiler.merge_types(checker.to_types());
assert!(compiler.errors.is_empty());
let output = runtime::evaluate(&compiler, compiler.root.expect("root"),
    &mut engine, &mut Stack::new(), PipelineData::empty()).expect("execution");
assert_eq!(output.body.into_value(Span::unknown()).expect("value").as_int(), Ok(42));
```

For separate registration and execution, call `runtime::compile` with a
`StateWorkingSet`, merge its delta after success, then use
`runtime::evaluate_block`. Compile against the engine imported through
`Compiler::with_engine`. Local variable, declaration, and block IDs are mapped
to engine IDs during registration; compiler sources receive engine spans.

`source`, `source-env`, and `run` have dedicated local syntax. Their filename
must evaluate to a string or `null` at compile time. Preparation searches the
source file's directory, the shell cwd, then visible `NU_LIB_DIRS`; nested
files use this lexer/parser and retain their own diagnostic spans. `source`
exposes declarations and executes statements at the source site. `source-env`
keeps its declarations private while applying environment changes. `run` keeps
script declarations and environment private, accepts pipeline input, and calls
`def main` when present. `run --full-reparse FILE` (or `-f`) recompiles with this
frontend at execution time; ordinary `run FILE` uses the prepared code. Flags
after `FILE` belong to `main`, and `run -- FILE` ends keyword options. File
context is restored after success, error, or `exit`. `source null` and
`source-env null` do nothing; `run null` passes input through.

Library hosts using these forms must call `source_loading::prepare_with_stack`
(or `prepare` without a stack) after parsing and before resolution, using the
same `StateWorkingSet` for preparation and IR registration. Merge its delta
only after all stages succeed. This preparation also handles plugin imports
when enabled. Editing/completion parsing never opens source files. Source
preparation rejects cycles, nesting of 64 files, and files larger than 16 MiB.
Keyword help, main subcommands, and declaration options remain unsupported.

`module`, `use`, `hide`, `export`, and `export-env` also have parser-owned AST
forms. Inline modules and file/directory modules share the source-preparation
API above. Modules expose only explicit exports; supported export modifiers
reuse `def`, `extern`, `alias`, `const`, `type`, `module`, and `use` syntax.
Imports support named members, lists, wildcards, nested modules and command
prefixes. Bare module imports expose exported constants as a record and leave
type aliases private until explicitly imported. `hide` changes lexical
visibility while retaining a module for later reimport.

Module environment blocks run on `use`, including selective/empty imports,
and retain file context across later REPL prompts. Top-level `export` wrappers
are accepted; top-level `export-env` executes immediately at its site. Exported
and private declarations retain local IR bodies and explicit runtime IDs.
Modules, constants, types and executable aliases persist across submissions;
failed compilation publishes none of them. Completion reads cached module
metadata and inline syntax without loading files or running environment blocks.
The local module subset does not implement upstream virtual/standard-library
module discovery, reload/removal reconciliation, importer deprecation warnings,
or every declaration option. General keyword help remains pending; the bare
`export` group and `export --help` render the existing help service.

`overlay new`, `overlay use`, and `overlay hide` are typed parser actions.
They maintain ordered declaration scopes and saved environment layers across
REPL submissions. Constant names, renamed/prefixed module imports,
`--reload`, `--keep-custom` and `--keep-env` are supported; `overlay list` remains
a runtime command. Ordinary reactivation preserves the saved environment;
new/changed/reloaded modules run their environment blocks. File overlays notice
changed bytes and recompile with this frontend. Direct deleted exports are
removed without discarding independent imports from another overlay. New,
hide and reactivation keep the current directory; module environment code may
intentionally change it. Editing and completion never activate overlays.

Overlay support shares the module subset above. Transitive dependency refresh,
all upstream reexport reconciliation, keyword-action aliases, and general
keyword help remain follow-up work. The bare overlay group and
`overlay --help` render help. Native alias introspection remains limited as
noted below.

## Plugins

The `plugin` feature reuses Nushell's plugin engine and protocol. Plugins from
the matching sibling checkout's `crates/nu_plugin_*` packages can be registered
as executables. For example, build the increment and example plugins:

```sh
cargo build -j 4 --manifest-path ../nushell/Cargo.toml \
    --package nu_plugin_inc --package nu_plugin_example --target-dir target/plugins
```

Start the REPL with an explicit registry path, then register and import them:

```sh
cargo run -j 4 --features plugin,repl -- --plugin-config ./plugins.msgpackz
```

```nu
plugin add ./target/plugins/debug/nu_plugin_inc
plugin use inc
41 | inc
plugin add ./target/plugins/debug/nu_plugin_example
plugin use example
```

Each line above is a separate submission. `plugin add` writes signatures to the
registry; `plugin use` imports them during compilation. Consequently an add
cannot supply a new registry entry to a use in the same already-compiled
submission. An absent registry is created by the first `plugin add`; startup
loads cached commands from an existing registry without starting their processes.
The registry uses Nushell's `plugin.msgpackz` format. No personal registry is
selected automatically: pass `--plugin-config` at startup, or on the management
command itself.

To run a plugin directly without persisting registration:

```sh
cargo run -j 4 --features plugin -- \
    --plugins ./target/plugins/debug/nu_plugin_inc -c '41 | inc'
```

Repeat `--plugins PATH` for multiple executables. `plugin list`, `plugin stop`,
`plugin rm`, and `plugin add --shell` reuse their upstream implementations.
`plugin use` accepts literal names/paths and constant expressions, including
`--plugin-config` paths. Ordinary runtime variables cannot determine a parse-time import. Imports obey lexical
scope and are committed only after successful compilation.

Plugin dynamic completions use the same editor-independent completion API as
other suggestions. With `nu_plugin_example` loaded, type
`example arg-completion hello -f ` and press Tab for dynamically generated
timestamps, or complete the second positional argument for `arg1:` suggestions.
The callback receives a description built from local editing nodes and literal
arguments, including source spans; the edited command and argument expressions
are never executed. Plugin completion errors become nonfatal completion
diagnostics, and plugin-provided replacement ranges are validated against UTF-8
boundaries.

Library hosts can use `plugins::PluginOptions::initialize`,
`plugins::load_executable`, `plugins::load_registry`, or
`ReplHost::with_plugins`. When compiling source containing `plugin use`, prepare
the imports with `plugin_imports::prepare_with_stack` after parsing and before resolution;
retain that same `StateWorkingSet` through `runtime::compile_with_bindings` and
merge only after all compilation stages succeed. `ReplHost` and the CLI do this
automatically. Standalone hosts can call `plugins::stop_plugins` on shutdown.

Real-plugin tests are opt-in so ordinary tests require no installed plugins:

```sh
NU_PLUGIN_INC="$PWD/target/plugins/debug/nu_plugin_inc" \
NU_PLUGIN_EXAMPLE="$PWD/target/plugins/debug/nu_plugin_example" \
cargo test -j 4 --features plugin,repl \
    --test plugins --test plugin_host --test plugin_dynamic_completion -- --include-ignored
```

## REPL completion

The library can analyze unfinished editor buffers and return completions without
executing the edited command or publishing speculative definitions. Completion
syntax comes exclusively from this parser's `AstNode`/`NodeId` arenas; signatures,
bindings, inferred types, and already computed session values supply metadata.
It does not call the upstream parser or inspect upstream expression trees.

```rust
use new_nu_parser::{
    completions::{CompletionRequest, CompletionSession, complete}, runtime,
};
use nu_protocol::engine::Stack;

let engine = runtime::default_context();
let stack = Stack::new();
let session = CompletionSession::from_engine(&engine, &stack).expect("valid cwd");
let line = "str jo";
let candidates = complete(CompletionRequest { line, cursor: line.len() }, &session);
assert!(candidates.iter().any(|candidate| candidate.replacement == "join"));
```

Candidates include replacement text, a buffer-relative UTF-8 byte range, kind,
description, and whitespace behavior. `CompletionCandidate::apply` applies an
edit while preserving text outside its range. Matching uses the text before the
cursor; an edit replaces the complete touched word or member segment, including
when the cursor is in the middle. Existing quotes are preserved or safely
replaced. Invalid cursor positions are clamped to a character boundary.

Providers cover visible commands and multiword names, aliases, PATH executables,
flags and their values, lexical/session variables, files, directories,
redirection targets, static/builtin parameter hints, and known record/table
members. Incomplete variables, quotes, member paths, pipelines, and redirections
retain useful syntax. `analyze` also returns the recovered compiler, completion
site, diagnostics, and a structured `InputCompleteness` status for multiline
editing. Submitted code still needs strict parsing, resolution, and typechecking.

The embedding host owns execution and persistent bindings. After strictly
validating a submission, use `runtime::compile_with_bindings` to obtain its block
and explicit local-to-runtime ID mappings, merge the successful working-set
delta, and execute according to the host's policy. Call
`session.record_submission(&compiler, &bindings, &engine, &stack)` to retain its
top-level variables and alias metadata. On subsequent value/environment changes,
call `session.refresh(&engine, &stack)` between prompts. This refresh includes
cwd, PATH, environment, and known variable values and advances the session
generation. A Tab request only reads the snapshot; it never merges editing state
into the engine. Retained alias nodes keep their owning AST arenas, and local
IDs are never interpreted as runtime IDs. The full submission flow is in
[examples/completion_session.rs](examples/completion_session.rs):

```sh
cargo run --example completion_session
```

Registered parameter and command-wide custom completers run through the existing
IR engine on an isolated stack snapshot. Only the selected completer runs; the
edited command and arbitrary member/path targets do not. Custom completers may
declare `token`, `place`, and `buffer` inputs. An empty list is an authoritative
answer; `null` declines and permits the normal fallback. Use
`complete_with_diagnostics` to retain nonfatal completer errors. Unsubmitted local
completer definitions are limited to inspecting literal results. The custom
context contains local AST-derived fields and is not a claim of full upstream
completion protocol compatibility.

The optional `reedline` feature supplies `ReedlineCompleter` and `AstValidator`.
The editor example offers completion and multiline editing; it prints submitted
buffers and leaves execution to the host:

```sh
cargo run --features reedline --example completion_editor
```

Export-modifier completion, terminal-taking interactive completers,
configured external completers, fuzzy matching, background scheduling, and
cross-request caching remain deferred. Session snapshots avoid replaying
historical source, but filesystem/PATH scans and custom completers are currently
synchronous. Measure a representative host workload before adding caching or
background work. The reproducible latency example separates analysis from
providers on nested/incomplete buffers and a session containing 1,000 commands
and variables:

```sh
cargo run --release --example completion_bench -- 200
```

The example reports median and p95 microseconds per request and prints its build
profile. It creates its own filesystem fixture and does not use the developer's
PATH or change the working directory. Results are measurements of that process
and machine, not a latency guarantee.

A 200-sample **debug-profile** run in the Linux x86_64 development workspace
produced this baseline (microseconds per request):

| Workload | Analysis median | Providers median | Full request median | Full request p95 |
| --- | ---: | ---: | ---: | ---: |
| Nested/incomplete buffer | 11.12 | 483.77 | 518.08 | 589.80 |
| Command prefix | 4.16 | 955.06 | 975.54 | 1163.87 |
| File argument | 4.66 | 1105.52 | 1133.59 | 1427.80 |

These samples use the example's warm, isolated fixture. They measure latency,
not allocations, release performance, or a host's terminal responsiveness.

## Current execution limits

The backend lowers this parser's AST directly to `nu_protocol::ir::IrBlock`;
it never constructs Nushell `Expression` trees or invokes the upstream AST
compiler. It executes the existing Nushell IR engine and command implementations.
Supported parsed constructs include collections and cell paths, mutation,
conditionals and loops, commands and closures, aliases, extern signatures,
match patterns, exceptions/finally, external processes, pipes, and overwrite /
append redirections.

`const name [: type] = expression` creates a compile-time value, and
`type Name = type-expression` defines a declaration-order type alias. Both
persist across successful REPL submissions. Constant expressions support
literals, collections, references to earlier constants, arithmetic/comparisons,
short-circuit logic, interpolation, inclusive ranges, cell paths, conditionals,
and const-capable builtin pipelines. The same evaluator supplies parameter
defaults and plugin import operands; it does not execute ordinary runtime
commands. Constant command list spreads, closures, and general multi-statement
constant blocks remain unsupported. Type aliases cover this frontend's existing
annotation types; signature-specific path/directory parsing semantics are not
preserved by alias import. Quoted member syntax such as `$nu.'temp-dir'` is
required for dashed fields while the existing bare-member grammar is incomplete.

`exit [integer-expression] [--abort]` is local parser syntax. The CLI and REPL
return the requested status; embedding callers receive `SubmissionOutcome::Exit`
from `ReplHost::submit` without terminating their process. Normal exit unwinds
`finally`, while `--abort` skips it. The first word `exit` is reserved in local
command declarations; names such as `exit-status`, data strings/record keys,
and explicit external calls with `^exit` remain available.

`collect [closure] [--keep-env]` is dedicated syntax and checks the stream's
deferred process statuses before invoking its optional closure once. The
collected value is both pipeline input and the closure's first argument.
`--keep-env` retains the closure's environment changes; this honors the flag
even though the pinned upstream compiler currently ignores it.

`where` accepts explicit closures, closure variables/member expressions, and
row conditions such as `where size > 2` or `where a and not b`. Bare fields on
operator left sides and logical operands refer to the implicit `$it` row;
comparison values remain ordinary values (`where type == file`). Filtering
stays lazy, and explicit closures use their declared parameters or `$in`
rather than gaining an implicit `$it`. Parenthesized expressions keep their
ordinary expression meaning; they do not expand bare row-field names.

This remains an experimental frontend, with a smaller grammar than Nushell.
The [parser keyword plan](contributing/parser-keywords-plan.md) inventories
the original missing forms and tracks their completed implementation as local syntax,
including an explicit `exit` form and host lifecycle handling.
All 38 upstream keyword names now have dedicated local syntax (37 without the
optional plugin runtime), plus `exit`; this is not full Nushell compatibility.
Open and exclusive ranges, match guards, and several signature-specific syntax
forms remain unimplemented. Each pipeline element accepts one explicit
file redirection; combined stdout/stderr redirection and a separate stream pipe
are supported. Filename targets may be quoted, bare paths, variables, or
parenthesized expressions. External argument concatenation supports attached
flag values and bare path/glob words; more general shell word syntax is incomplete.

Static command input checking and overload selection from pipeline input are
incomplete. Signature-specific argument parsing is also incomplete (for example,
bare `get field` cell-path arguments); variable paths such as `$record.field`
execute directly. Runtime signatures still validate actual inputs. Imported output
types are conservative where the frontend lacks an equivalent type representation.
Mutable record field upserts retain existing field checks; broader control-flow
shape inference is incomplete.

Aliases expand lexically within one compiler, including prefixes and captures.
For later compiler instances, native alias adapters evaluate fixed arguments
through local IR and forward evaluated arguments to the mapped runtime command.
They persist alongside commands, externs and modules through a caller-owned
engine. These adapters are not upstream AST alias objects, so `scope aliases`
expansion introspection remains unavailable. Executable `Block` envelopes contain
IR and metadata with empty AST pipelines, so upstream tools that inspect AST
bodies (`explain`, AST-based output inference, and similar introspection) do not
have full compatibility. Use IR execution and IR inspection for these blocks.

## Goals

The goals of the new parser are:

1. Readability, maintainability (making it easier for contributors to grasp and improve)
2. Performance (we need faster parsing such that, for example, parsing standard library on Nushell startup should be instantaneous)
3. Correctness (thanks to 1., it should be easier to iron out quirks of the old parser)

## Structure

Unlike the old parser, the new parser processes the source file in four stages:

1. **Parsing**: Splitting the source file into tokens (lexing) and arranging them into AST nodes.
2. **Resolving**: Binding symbol names to definitions such as commands or variables and making sure these names are visible in the scopes they are supposed to.
3. **Typechecking**: Resolving / inferring types of values and making sure they match their expected types.

4. **Codegen and registration**: Emitting Nushell IR directly from the flat AST, registering metadata with the runtime engine, and executing the IR.

This stage-based approach clearly separates what is being done and makes it easier to contribute.
For example, one can implement a syntax parsing for X inside the parsing stage without needing to worry about type checking just yet.
That can be added as an improvement.
In the old parser, all these stages were intertwined

The Compiler data structure holds the AST, similar to EngineState in the current Nushell (the Compiler might as well morph into EngineState over time).
Unlike the old parser where AST was arranged in a tree structure, the new AST is just a flat vector of nodes, indexed by their position (NodeId) in the vector.
This new flat structure should bring better performance and makes the AST more inspectable.

Some other notable differences vs. the old parser:

- Syntax of keywords like `def` is directly embedded into the language instead of being a weird hybrid of a regular command with parser side effects.

## Plans

The parser is mostly incomplete, whole swaths of features are missing.
The direct IR backend makes it possible to explore integration into the main Nushell codebase behind a feature / CLI flag. Further work includes broader grammar coverage, static input typing, and AST-independent runtime introspection.
(To avoid engine-q situation as much as possible, for those who remember :-).)

## Tests

With a great success we've used [`cargo insta`](https://github.com/mitsuhiko/insta).
It takes a bit used to working with the snapshots, but they are really useful for reviewing the impact of your changes.

## Benchmarks

We use [tango](https://github.com/bazhenov/tango) for running the benchmarks.
This allows us to easily compare between different Git revisions.

To run the benchmarks (using `cargo-export`):

1. `cargo export target/benchmarks/compiler -- bench` -- builds the benchmark binary in `target/benchmarks/parser`
2. `target/benchmarks/compiler/benchmarks solo -s 100 --warmup true` -- run the benchmarks (`--help` to see the available CLI parameters)

To compare against another revision, build it in another directory, then run `<another-directory>/benchmarks compare <reference-directory> ...options`.
See [this helper](https://github.com/nushell/nushell/blob/bdbcf829673c0a51805499832c20fab8a010733d/toolkit.nu#L498) in the Nushell repository for a more streamlined experience (the `benchmark-log` was written before the `solo` run option was available).

## Contributing

You can just start hacking, the code should be more approachable than the old parser, and the stage-based structure makes it possible to split adding a feature into separate steps.
It's better to start small and keep the PRs focused.

Apart from coding the parser directly, we could use more tests, and organize the current ones better.
Perhaps the test output can be printed better?
Also, old parser's tests can be brought over and in general, harmonizing the tests with the current Nushell's codebase would be a wise idea.
The CI can be expanded to include Windows.
Benchmarks are missing (and should be added since our goal is performance!).
In other words, even if you don't want to code the parser directly, there are plenty other ways to contribute!
