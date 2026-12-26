# Porting Nushell's REPL onto this parser

This plan ports the interactive behavior of the sibling Nushell checkout while
keeping this repository's lexer, editing parser, resolver, typechecker, and IR
runtime as the only source of syntax and execution decisions.

## What Nushell's current REPL does

The implementation is concentrated in `../nushell/crates/nu-cli/src/repl.rs`:

- `evaluate_repl` initializes the stack, startup state, history, and Reedline,
  then runs a recoverable prompt loop.
- `loop_iteration` runs environment and prompt hooks, builds the line editor,
  installs the validator/completer/highlighter/menus/keybindings, reads a
  Reedline signal, and handles Ctrl-C/Ctrl-D/errors.
- `run_command` records history metadata, runs pre-execution hooks, emits shell
  integration markers, dispatches the line, records timing/exit state, and
  prepares the next prompt.
- `parse_operation` lexes the line to detect an empty command or implicit
  directory change (auto-`cd`).
- `do_run_cmd` evaluates the accepted source, prints/reports errors, updates the
  last exit status, and performs exit cleanup.

The REPL is therefore an orchestration layer. Reedline is the terminal boundary;
the parser and evaluator are replaceable components.

## Local building blocks and constraints

This repository already provides:

- strict `lex`/`Parser::parse` and recoverable `lex_for_editing`/
  `Parser::parse_for_editing`;
- `Resolver`, `Typechecker`, and direct IR registration through
  `runtime::compile_with_bindings`;
- `runtime::evaluate_block`, `runtime::default_context`, and explicit local to
  runtime ID mappings;
- an editor-neutral completion API, `CompletionSession`, `ReedlineCompleter`,
  and `AstValidator` in `src/completions`;
- examples that demonstrate completion analysis and one-shot execution, but no
  interactive execution loop.

The port must not call `nu_parser::parse`, build upstream
`nu_protocol::ast::Expression` trees, call `nu_cli::evaluate_source`, or use an
upstream completer. The `nu-parser` dependency remains development-only.

## Target architecture

Add a `ReplHost` (or similarly named) owner in `src/repl.rs` with these fields:

- one persistent `EngineState` and `Stack`;
- a committed frontend-session snapshot for variables, declarations, aliases,
  source arenas, and local-to-runtime mappings;
- a `CompletionSession` refreshed only after a committed submission;
- Reedline state and small configuration/entry counters.

Keep the core host independent of Reedline where practical. Put the terminal
adapter behind the existing `reedline` feature, and expose a testable
`submit(&mut self, source)` method that returns execution output/errors. The
editor adapter should only translate Reedline buffers, signals, suggestions,
and prompts into host calls.

## Implementation phases

### 1. Establish the REPL entry point and host lifecycle

1. Add `src/repl.rs` and export its host/config/error types from `lib.rs`.
2. Preserve the existing batch-file behavior in `main.rs`; add an interactive
   path for no file arguments (or an explicit `--interactive` switch), with a
   clear feature-gated error when Reedline support is not compiled.
3. Add a `repl` Cargo feature that enables Reedline while keeping the library's
   editor-neutral completion API usable without a terminal dependency.
4. Initialize the default engine and stack, create the prompt/editor, and run a
   loop that handles `Success`, `CtrlC`, `CtrlD`, and editor errors. Start with a
   default prompt and history; add configurable prompt pieces later.

### 2. Implement strict submission with this parser

For every accepted non-empty line, use this exact transaction:

1. Create a compiler seeded with the committed frontend session and visible
   engine commands; append the line as a new source with a source name and
   offset.
2. Run strict `lex`, `Parser::parse`, `Resolver::resolve`, and
   `Typechecker::typecheck`. Render diagnostics with the existing Ariadne
   reporting helpers.
3. Call `runtime::compile_with_bindings` into a temporary `StateWorkingSet`.
   Merge the delta only when all compilation stages succeed.
4. Execute the registered block with `runtime::evaluate_block`, stream or print
   `PipelineData` using the same policy as the batch `--run` path, and update
   `LAST_EXIT_CODE`/`CMD_DURATION_MS` in the stack.
5. Record committed metadata with `CompletionSession::record_submission` and
   then call `refresh` so the next prompt sees new commands, variables, cwd,
   environment, and values.

Compilation failures must publish no engine/frontend changes. Runtime failures
must report the error without pretending that already executed side effects were
rolled back.

Replace Nushell's `parse_operation` with a local implementation. It may use the
local lexer and filesystem APIs for implicit directory changes, but it must not
use upstream token types. Empty input is a no-op; a single directory path can be
handled as auto-`cd` when the option is enabled; all other input follows the
strict submission path.

### 3. Make frontend state persistent across prompts

This is the main parser-specific design task. `Compiler::with_engine` imports
runtime declarations, but not variables in the stack, and a fresh resolver does
not know prior local aliases or lexical bindings. `CompletionSession` preserves
completion metadata, not execution scope by itself.

Add a committed frontend-session layer that can seed a new submission with:

- visible variable/type/command frames and their declaration order;
- prior alias definitions and the AST arenas that own them;
- stable local-to-runtime variable/declaration mappings;
- committed source spans and type information needed by diagnostics and
  completion.

Extend `Compiler`/`Resolver` with an explicit seeded-scope or incremental
submission API. Do not append speculative completion nodes to committed
arenas. Ensure a submission allocates each new runtime variable once, rebases
local IDs safely, and commits the new frame atomically. Decide and test the
alias strategy explicitly: register aliases as runtime declarations, or retain
their local AST and include them in the seeded resolver scope. The current
completion alias retention is insufficient for executing an alias on a later
prompt.

Add tests for `let x = ...;` followed by `$x`, `def f ...` followed by `f`, alias
chains, shadowing, failed submissions, and repeated completion requests between
submissions.

### 4. Connect the existing local completion/editor support

Reuse `ReedlineCompleter` and `AstValidator` directly. Before each prompt,
refresh the completion session from committed engine/stack state and install a
completer over an immutable snapshot. Editing requests must use
`analyze`/`parse_for_editing`, never strict submission state, and must never
merge definitions or execute IR.

Initially configure Reedline with the default prompt, history, completer, and
validator. Add a parser-backed highlighter only after the loop is stable; there
is no local equivalent of Nushell's `NuHighlighter` yet. Preserve the existing
byte-range and UTF-8 boundary contract when converting suggestions to Reedline
spans.

### 5. Port observable REPL behavior in small slices

After the core loop works, add the behaviors that do not require unsupported
language features:

- prompt refresh and cwd changes;
- history timestamps, cwd, duration, and exit-status metadata;
- Ctrl-C cleanup, Ctrl-D exit, interrupted subprocess handling, and panic/error
  recovery at the prompt boundary;
- implicit directory changes and `PWD`/`OLDPWD` updates;
- `CMD_DURATION_MS`, `LAST_EXIT_CODE`, and a documented `$ans` policy;
- optional shell-integration markers, menus, keybindings, hints, and external
  buffer editing, each behind a focused configuration API.

Startup files, Nushell hooks, plugin loading, overlays/modules, and other
features absent from this parser should remain explicit follow-up phases. Do not
silently route those paths through the old parser.

### 6. Verification and parity tests

Keep the existing parser/typechecker/IR tests running throughout. Add host-level
tests that submit lines without a terminal and assert:

- declarations and variables persist across successful submissions;
- failed compilation leaves engine and frontend arena sizes unchanged;
- runtime errors report correctly while committed side effects remain visible;
- output, `LAST_EXIT_CODE`, `CMD_DURATION_MS`, and auto-`cd` match the chosen
  policy;
- Ctrl-C/Ctrl-D and empty input have deterministic outcomes.

Add completion tests at prompt boundaries using the existing acceptance cases in
`contributing/repl-completions-plan.md`, including incomplete buffers, nested
scopes, member edits, flags, paths, comments, and repeated Tab requests. Add a
small pseudo-terminal/manual smoke test for prompt rendering, history, and
signals once the Reedline adapter is enabled.

## Definition of done

The default interactive command can accept multiple lines, execute them through
this repository's own parser and direct IR runtime, preserve committed shell
state between prompts, offer local-parser completions while editing incomplete
input, and report errors without publishing speculative state. Any Nushell REPL
behavior that depends on unsupported syntax or startup infrastructure is tracked
as a named follow-up rather than implemented by calling the legacy parser.
