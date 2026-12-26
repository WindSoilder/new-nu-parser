# Porting Nushell plugins

## Implementation status

The port is implemented behind the `plugin` feature, with optional local sockets
under `plugin-local-socket`. It includes executable/registry loading, management
commands, batch and REPL startup options, local parse-time imports, and plugin
dynamic completion. Tests drive this frontend and real sibling plugin binaries.
The [README](../README.md#plugins) documents registration and usage.

Imports currently accept literal name/path arguments. General constant-expression
evaluation and Nushell module/overlay syntax remain frontend language work.
No personal registry is selected automatically; hosts choose a registry path.

Validation completed with `-j 4` for every build/test command:

- the default test suite and full `plugin,repl` suite pass;
- real `nu_plugin_inc`, `nu_plugin_example`, `nu_plugin_custom_values`, and
  `nu_plugin_stress_internals` tests pass, including opt-in integration tests;
- the plugin tests also pass with `plugin-local-socket,repl`;
- a pseudo-terminal smoke test confirms Tab shows the example plugin's ten
  dynamic timestamp suggestions, and Ctrl-C/Ctrl-D recover/exit cleanly;
- formatting and diff whitespace checks pass.

## Assessment

Basic plugin execution should be a small integration, because this repository
already uses the sibling Nushell checkout's `EngineState`, `Stack`, `Value`,
`PipelineData`, signatures, and IR evaluator. Reuse Nushell's plugin crates;
there is no need to implement the wire protocol or a second plugin runtime.

The complete plugin workflow is a moderate frontend/host change. The main work
is loading declarations before resolution, handling the `plugin use` parser
keyword, and connecting startup configuration to both the batch host and REPL.
Callbacks, custom values, streaming, and process management already have upstream
implementations, but need integration tests against our emitted IR.

The architecture review used the local Nushell 0.118.1 checkout at `d78bff30f`
and this repository's `ReplHost`. The phases below retain the implementation
sequence and rationale from that review.

## What upstream provides

| Component | Responsibility | Port decision |
| --- | --- | --- |
| `nu-plugin-protocol` | Messages, evaluated arguments, signatures, stream headers, engine callbacks | Reuse transitively through the engine crate |
| `nu-plugin-core` | JSON/MessagePack encoding, handshake, transport, stream flow control | Reuse; start with stdio, optionally enable local sockets |
| `nu-plugin-engine` | Plugin command proxies, lazy processes, callback context, custom values, garbage collection | Add as an optional dependency and reuse directly |
| `nu-cmd-plugin` | `plugin`, `plugin add/list/rm/stop/use` command implementations | Reuse runtime commands; implement the parse-time effect of `plugin use` locally |
| `nu-protocol` plugin support | Registry serialization, plugin identities/config, engine plugin storage | Enable its `plugin` feature; retain the existing shared type identity |
| Upstream parser/CLI glue | Registry startup loading, direct executable loading, parse-time import | Implement equivalent host/frontend behavior using local syntax and diagnostics |

Useful source entry points in the sibling checkout:

- [PluginDeclaration](../../nushell/crates/nu-plugin-engine/src/declaration.rs)
  implements the ordinary runtime `Command` trait. Its `run` converts an IR
  call's already evaluated arguments to `EvaluatedCall` and forwards input/output
  through the existing plugin interface.
- [Plugin initialization helpers](../../nushell/crates/nu-plugin-engine/src/init.rs)
  expose `add_plugin_to_working_set`, `load_plugin_registry_item`, and
  `load_plugin_file`. Cached signatures become `PluginDeclaration`s without
  starting the plugin process. Direct executable loading is illustrated in
  [Nushell's main](../../nushell/src/main.rs), around line 581.
- [PluginExecutionCommandContext](../../nushell/crates/nu-plugin-engine/src/context.rs)
  implements config/environment/cwd/span access, closure evaluation, declaration
  lookup/calls, and block IR access. There is no plugin callback that parses
  arbitrary source. `call_decl` builds an IR call and uses `eval_ir_call`;
  closure evaluation uses registered runtime blocks and captures.
- [PersistentPlugin](../../nushell/crates/nu-plugin-engine/src/persistent.rs),
  [PluginGc](../../nushell/crates/nu-plugin-engine/src/gc.rs), and the interface
  modules own startup, process reuse, idle shutdown, signals, and communication.
- [Plugin management context](../../nushell/crates/nu-cmd-plugin/src/default_context.rs)
  registers all management commands. `plugin add` queries a process and updates
  the registry; it does not load commands into the current scope. `plugin rm`
  and `plugin stop` likewise retain their upstream semantics.
- [parse_plugin_use](../../nushell/crates/nu-parser/src/parse_source.rs), around
  line 691, evaluates constant arguments, reads the registry, selects a plugin,
  and loads its cached declarations into a working set. The runtime
  [PluginUse command](../../nushell/crates/nu-cmd-plugin/src/commands/plugin/use_.rs)
  is deliberately a no-op.
- [Startup registry loading](../../nushell/crates/nu-cli/src/config_files.rs)
  resolves the registry path, reads it, and loads declarations before compiling
  user source. The registry is a versioned, Brotli-compressed MessagePack file,
  conventionally `plugin.msgpackz`; use `PluginRegistryFile` rather than copying
  its serialization.

The production plugin crates above do not depend on `nu-parser`.
`nu-plugin-test-support` does, so it should not become our execution harness.
Some existing dependencies here already pull in `nu-parser` transitively; the
constraint is to keep local source parsing/resolution on our frontend, not to
claim the entire dependency graph is free of that crate.

## Existing integration points here

- [Compiler::with_engine / import_commands](../src/compiler.rs), around line
  184, already import visible runtime declarations, full upstream signatures,
  keyword status, and runtime IDs. Plugin commands can enter through this API.
- [RuntimeCommand](../src/protocol/command/mod.rs) adapts upstream signatures
  for the resolver/typechecker. It is metadata only; execution uses the actual
  engine declaration.
- [Call lowering](../src/ir_generator/calls.rs) emits ordinary IR calls with
  mapped runtime declaration IDs. It currently rejects imported keywords that
  require dedicated lowering, which includes `plugin use`.
- [Runtime registration/evaluation](../src/runtime.rs) uses a temporary
  `StateWorkingSet`, explicit ID maps, and `nu_engine::eval_ir_block`.
- [ReplHost](../src/repl.rs) owns persistent engine/stack state and refreshes
  [CompletionSession](../src/completions/session.rs) between submissions.
  Batch execution in [main.rs](../src/main.rs) currently creates an independent
  engine per input file.

No new plugin-specific call instruction, value representation, or command trait
is needed. Signature shape conversion and runtime type import are currently
conservative: complex records, tables, custom types, and some other shapes lose
static precision. Preserve valid execution first and track richer checking as
a separate improvement.

## Implementation phases

### 1. Prove execution through a host loading API — small

1. Add a `plugin` Cargo feature with optional path dependencies on
   `nu-plugin-engine` and `nu-cmd-plugin`, at the same version as the existing
   Nushell dependencies. Enable `nu-protocol/plugin` and `nu-engine/plugin`;
   forward other upstream command features only where their behavior is wanted.
   Make transport selection explicit rather than accidentally enabling sockets
   through dependency defaults.
2. Add `src/plugins.rs` with fallible host APIs to load an existing registry or
   an explicit executable into an engine. Keep `runtime::default_context()`
   usable without file I/O; plugin initialization is an explicit fallible step.
3. For executable loading, resolve an absolute `PluginIdentity`, call
   `add_plugin_to_working_set`, obtain the interface with the host engine/stack,
   query metadata/signatures, and register `PluginDeclaration`s. Merge only
   after successful preparation. Do not persist a registry entry implicitly.
4. For cached loading, read `PluginRegistryFile`, load its entries into the
   working set, and merge before `Compiler::with_engine`. Expose diagnostics
   clearly: the upstream bulk loader reports per-entry errors and returns a
   count; the per-entry helper returns structured errors.
5. Build a lightweight test plugin with the upstream `nu-plugin` SDK as a test
   dependency. Invoke it through this repository's lexer, parser, resolver,
   typechecker, lowering, and evaluator. Assert a real value crosses the process
   boundary, including arguments, flags, and pipeline input.

Acceptance: a caller can load a plugin, compile its command name, and execute it
without changing the parser grammar or plugin protocol. This milestone is the
fastest way to validate the expected small runtime change.

### 2. Add registry startup and management commands — small to medium

1. Reuse `nu_cmd_plugin::add_plugin_command_context`. Until phase 3 lands,
   retain an explicit diagnostic for `plugin use` requiring frontend support.
2. Add host options for an explicit registry path and direct executable paths,
   and wire them into batch execution and `ReplHost` construction. CLI spelling
   should follow upstream `--plugin-config` and `--plugins`; parse these options
   separately from script filenames. Provide a library configuration API too.
3. Resolve registry paths once, set `engine.plugin_path` consistently with the
   chosen startup policy, load cached declarations, and regenerate `$nu` after
   configuring the path. Start with explicit paths; default config-directory
   discovery can follow without importing `nu-cli` startup infrastructure.
4. Load plugins before creating a compiler or initial completion snapshot.
   Preserve independent batch-file engines by applying the same host options
   to each new engine. Keep one configured engine for the REPL session.
5. Verify `plugin add/list/rm/stop` through IR calls using temporary registry
   paths. Retain upstream separation between disk registration, scope import,
   and process lifetime. In particular, `plugin add` does not immediately make
   its commands visible in the current compiler.

Acceptance: restart with the same registry loads the cached commands; ordinary
startup does not launch their processes until needed. Registry errors distinguish
an explicit missing/unreadable file, invalid data, and invalid individual entries.

### 3. Implement local `plugin use` semantics — medium; main frontend work

This cannot be implemented by just removing the keyword guard in call lowering:
the upstream runtime command does nothing. It must prepare signatures before
later commands are resolved and checked.

1. Recognize `plugin use` using local call nodes or a dedicated local node.
   Keep name/path and `--plugin-config` arguments source-backed for diagnostics.
   Support literal arguments initially; extend to local constant expressions
   only as the frontend gains a constant evaluator. Reject runtime-dependent
   values explicitly rather than evaluating arbitrary user code during compile.
2. Add a preparation stage between parsing and ordinary call resolution. Walk
   declarations in lexical/source order and load selected cached signatures
   into a temporary `StateWorkingSet`. Use the upstream registry loader, but
   port name/filename lookup and path behavior from `parse_plugin_use` using
   local nodes and path helpers. Never call the upstream parser function.
3. Extend frontend command import to accept prepared working-set declarations,
   not just committed `EngineState` entries. Carry their final runtime IDs into
   `RuntimeBindings`; use the same working set for preparation and IR
   registration so IDs cannot drift between the two stages.
4. Record imports with their lexical scope and source visibility. The current
   compiler-wide `builtins_map` is insufficient for nested imports/shadowing.
   Feed prepared import metadata into the resolver's scope traversal, including
   the exact declaration selected at each call. Do not import every plugin into
   one global map before resolving the whole file. Initially restricting imports
   to the submission root is acceptable only as a documented intermediate step.
5. Lower a successfully prepared `plugin use` to an empty result. Preserve
   normal help behavior separately; do not erase `plugin use --help` as an
   import. Define keyword handling for unsupported pipelines/redirections.
6. Commit prepared declarations only after resolution, typechecking, and IR
   generation succeed; then refresh the REPL completion snapshot. Extend block
   `ScopeBindings` if needed so plugin imports and local definitions remain
   visible to engine callbacks inside their intended scopes.
7. Keep editing analysis free of process/registry mutations. Completion should
   consume committed or explicitly supplied cached metadata, never invoke the
   mutating registry loader on an unfinished buffer.

Acceptance cases include `plugin use foo; foo-command`, a later REPL submission,
reloading changed signatures, name collisions/shadowing, nested import visibility,
and failed compilation publishing no new declarations. Also verify upstream's
parse-time distinction: `plugin add ...; plugin use ...` cannot rely on the add
executing first in the same already-compiled source.

Dropping a working set rolls back new declaration registrations, not every
possible process effect. The upstream registry loader can reset an existing
shared `PersistentPlugin`; preparation must avoid invoking this from speculative
editing, and reload behavior on compilation failure needs an explicit test.
Likewise, a delta merge can include registry I/O; do not describe all merge errors
as an atomic rollback of engine state.

### 4. Verify compatibility and complete editor/lifecycle integration — medium

- Exercise list and byte streams, early consumer drop/backpressure, plugin
  failure, protocol/version errors, idle shutdown, stop/restart, and Ctrl-C.
  Use upstream process/GC/signal support and ensure the host supplies working
  signals and stops owned processes on exit. Do not add another process manager.
- Test custom values across variables, pipelines, repeated calls, serialization,
  and wrong-plugin boundaries. Retain upstream source tagging and serializers.
- Test callbacks for cwd/environment/config/span contents, a captured local
  closure, declaration lookup/call, and block IR. Check local runtime ID maps,
  closure signatures/captures, and lexical `ScopeBindings` if any case fails.
  Most callbacks should work unchanged; this is a verification target, not a
  reason to create a custom callback adapter in advance.
  Testing exposed a nested lookup mismatch: upstream plugin callbacks query
  global engine names, while this frontend retains lexical names in stack scope
  bindings/IR regions. `plugins::ScopedPluginDeclaration` now delegates through
  a temporary engine view when those names differ. Tests verify nested callbacks
  and ensure the temporary names do not leak into the persistent engine.
- Command-name/flag/signature completions should follow the existing snapshot
  refresh. Upstream plugin dynamic completion uses
  the experimental `Command::get_dynamic_completion` API. The implemented
  `src/completions/dynamic.rs` provider uses local editing metadata and a runtime
  snapshot. Do not conflate that API with the existing
  command-based custom completer or evaluate an unfinished target call.
- Improve static handling of richer signature shapes only when concrete plugin
  compatibility requires it. Full Nushell module/overlay/startup-script parity
  remains a separate language feature dependency.

## Verification and completion criteria

Use an isolated fixture plugin and temporary registries; tests must not depend
on a developer's installed plugins or modify their normal Nushell registry.
Reuse upstream test cases as a behavior reference while driving our frontend.
Avoid a test harness that silently evaluates source with `nu-parser`.

Useful upstream cases are
[registry_file.rs](../../nushell/tests/plugins/registry_file.rs),
[stream.rs](../../nushell/tests/plugins/stream.rs),
[call_decl.rs](../../nushell/tests/plugins/call_decl.rs),
[custom_values.rs](../../nushell/tests/plugins/custom_values.rs), and
[stress_internals.rs](../../nushell/tests/plugins/stress_internals.rs).

Run `cargo check --features plugin`, relevant plugin integration tests,
`cargo test`, and `cargo test --features plugin,repl` as those phases land.
Verify the library still builds without plugin support. Keep the existing parser,
IR, completion, and REPL suites passing; add targeted coverage at each phase
rather than rewriting upstream protocol tests.

Recommended delivery order is one execution proof, one registry/host change,
one frontend import change, and focused compatibility/editor follow-ups. Phases
1–2 provide useful plugin support with few structural changes. Phase 3 is the
point where this becomes a frontend feature rather than host glue. Full parity
should be claimed only after callback, streaming, custom-value, lifecycle, and
scope tests pass. Dynamic completion is included in this port and its real-plugin
checks rather than deferred to a follow-up.
