Plan: AstNode-based completion for REPL use

The goal is to let a REPL ask this parser for useful completions while the
user is editing incomplete code. Deliver a reusable completion library first,
then connect it to a REPL adapter. This document proposes work; it does not
implement completion or change the execution pipeline.

`AstNode`, reached through `NodeId` and the compiler's payload arenas, must be
the only syntax representation used by completion. Resolver bindings, inferred
types, command signatures, source text, and session values may supply semantic
metadata and candidates. Do not construct or inspect upstream
`nu_protocol::ast::{Expr, Expression}`, call the upstream parser, flatten its
AST, or inspect IR to discover syntax. Ordinary lexing remains part of building
our AST; the completion module must not independently classify lexer tokens.
Keep the existing `nu-parser` dependency confined to development uses.

The requested subagent studied the sibling Nushell checkout. Its current
completion flow is already AST-driven, rather than based on `flatten_block`:

| Upstream reference | Behavior to adapt |
| --- | --- |
| [completer.rs](../../nushell/crates/nu-cli/src/completions/completer.rs), `dispatch_completions_at` | Analyze editing input in a temporary working set, separate from committed session state. It currently parses the prefix through the cursor. |
| Same file, `resolve_completion_site` and `resolve_call_site` | Resolve one site with its kind, replacement range, prefix, and enclosing call/block context; descend into nested expressions first. |
| [base.rs](../../nushell/crates/nu-cli/src/completions/base.rs), `Fetched` | Distinguish answering, contributing, and declining. An empty answer still suppresses fallback. |
| [command_completions.rs](../../nushell/crates/nu-cli/src/completions/command_completions.rs), [flag_completions.rs](../../nushell/crates/nu-cli/src/completions/flag_completions.rs), [completion_common.rs](../../nushell/crates/nu-cli/src/completions/completion_common.rs) | Separate candidate generation, matching, path handling, and suggestion formatting from site resolution. |
| [repl.rs](../../nushell/crates/nu-cli/src/repl.rs) | Attach the completer to Reedline through a small editor boundary. |

Several existing pieces can be reused directly:

| Local source | Available foundation and gap |
| --- | --- |
| [parser.rs](../src/parser.rs), `AstNode`, `Call`, `Pipeline`, `StringInterp` | Calls, flags, parameters, member access, redirections, and nested bodies already have local node links. Empty slots and some unfinished constructs lose their context. |
| [compiler.rs](../src/compiler.rs), `Compiler`, `with_engine`, `import_commands` | Flat AST, spans, source buffers, bindings, and full imported `builtin_signatures` are available. Engine import currently imports commands, not a complete REPL symbol environment. |
| [resolver.rs](../src/resolver.rs), `Frame`, `CallResolution`, `OrderedArg` | Existing callee resolution includes multiword heads, aliases, parameter bindings, and attached flag information. Frames lack parent links and binding visibility history at a cursor. |
| [protocol/command/mod.rs](../src/protocol/command/mod.rs), `RuntimeCommand::signature` | Simplified frontend signatures lose completion hints and collapse directory/file shapes into ordinary types. Use the preserved full signatures for completion metadata. |
| [typechecker.rs](../src/typechecker.rs), `Types` | Record/table fields and variable types can support member suggestions. Type IDs must remain attached to their owning arenas. |
| [main.rs](../src/main.rs) | The CLI currently compiles independent files and has no interactive loop. A completion library must not assume that a persistent frontend session already exists. |

Implement in the following order. Each milestone should be independently
reviewable and include the tests for its new behavior.

1. Establish the editor-independent API and span contract.

   Add `src/completions/mod.rs` and export it from `src/lib.rs`. A request
   contains the full UTF-8 buffer, a byte cursor, and an immutable session view.
   Results contain replacement text, a buffer-relative byte range, kind,
   optional description, and whether to append whitespace. Keep Reedline types
   out of the core API.

   Introduce a derived `CompletionSite` containing its kind, optional touched
   `NodeId`, enclosing call, active argument/parameter, lexical scope chain,
   typed prefix, and replacement range. This is a query result over `AstNode`,
   not another syntax tree. Explicitly convert compiler-global spans into
   buffer-relative ranges once at this boundary.

   Clamp an oversized cursor to the buffer length and move a cursor inside a
   UTF-8 code point to the preceding character boundary. Reject invalid edit
   ranges internally instead of indexing source text unchecked. For mid-word
   completion, match only the prefix before the cursor but replace the complete
   touched word or member segment. Preserve surrounding quotes and all text
   outside the declared edit range.

2. Make editing analysis retain useful AstNode structure.

   Add an explicit editing mode to lexing/parsing. Preserve diagnostics while
   returning a usable AST after recoverable errors. Keep ordinary file parsing
   strict, and require strict validation before executing a submitted buffer.

   Recover `$`, incomplete long/short flags, missing member names, unfinished
   strings/interpolation, missing closing delimiters, trailing pipes, and empty
   redirection targets. For example, `$record.` must retain a `MemberAccess`
   whose target is `$record` and whose missing field is represented locally;
   it must not collapse to the target alone. Reuse `Garbage` for missing
   children where its parent supplies the role. An unfinished variable/string
   must retain its real source extent and its node kind. Preserve comment
   regions as AST nodes in editing mode if needed to suppress completion in
   comments without a lexer fallback.

   Return structured completeness information, such as complete, incomplete,
   or invalid, alongside diagnostics. Do not infer REPL continuation by matching
   error-message strings. Audit recovery loops for forward progress and valid
   EOF access; do not replace a panic with a blanket panic catcher.

   Analyze the full editing buffer so its AST supplies the end of a word and
   closing-quote boundaries when the cursor is in the middle. This deliberately
   differs from upstream's prefix-only parsing. Errors after the cursor must
   not invalidate a recovered site before them. Add recovery tests before
   connecting providers.

3. Resolve the cursor site and visible semantic context.

   Add `src/completions/site.rs`. Walk from `Compiler::root` through actual
   child links and arena payloads. Prefer the innermost applicable expression,
   including nested closures, blocks, and interpolated expressions. Do not pick
   the smallest span by scanning the flat arena: it can select unreachable
   speculative nodes or lose ownership of whitespace gaps.

   Support command heads, positional arguments, flag names, pending flag values,
   variables, member fields, redirection targets, and non-completable regions.
   Represent an empty slot such as `cd ` using its enclosing call and a
   zero-width range; a leaf need not exist. Whitespace, EOF, separators, and
   missing children must resolve predictably. Distinguish an argument slot from
   a possible multiword subcommand prefix.

   Extend resolver results with parent scope links and binding visibility
   events. Query visibility at the cursor, respecting shadowing, closure/loop/
   match parameters, and the point where an initializer finishes introducing
   its variable. Preserve this resolver's command-hoisting rules. A final
   frame's name map alone cannot recover an earlier binding that was shadowed
   later. Do not use the resolver's final `scope_stack`, which is empty after
   leaving the root block.

   Resolve the known call head and argument bindings even if another argument
   is incomplete or invalid. Reuse existing longest-head and alias resolution;
   share its lookup logic rather than create a second command-resolution rule.
   Unknown partial names must still produce useful command/flag sites.

4. Add the first useful completion providers.

   Start with `src/completions/providers.rs` and `paths.rs`; split individual
   providers into modules only as their implementations grow. Use deterministic
   prefix matching and stable ordering initially.

   Offer visible local commands, aliases, imported commands, multiword command
   continuations, and executable names from PATH. Respect local shadowing and
   the external-only meaning of `^`. Bind flags to the resolved command and
   preserve long names, short-only flags, descriptions, already-used flags,
   grouped short flags, `--flag value`, and `--flag=value` boundaries. Variable
   suggestions combine the cursor's lexical bindings with session bindings and
   supported reserved variables.

   Build a small completion-metadata adapter over preserved imported signatures
   and local `AstNode` parameter declarations. Retain directory/file hints,
   required/optional/rest position, value-taking flags, static candidate lists,
   and custom-completion references. Do not infer all these hints from `Type`.
   The adapter must also work when the active argument does not exist yet.

   Complete files and directories with session cwd/home, relative and absolute
   paths, quoting/escaping, hidden-file policy, and filesystem error handling.
   Use parameter metadata to select directory-only or file completion; route
   redirection targets to files. A numeric-only parameter should not fall back
   to arbitrary paths. Never execute a buffer expression to calculate a path.

   Represent provider outcomes as answer, contribute, or decline. Apply explicit
   parameter hints before generic fallback. Preserve an empty answer, apply
   filtering consistently, and deduplicate equivalent text edits.

5. Connect persistent REPL state and an editor adapter.

   Define a session view that includes visible command/variable metadata,
   supported runtime values, cwd, environment/PATH, and a generation number.
   Existing hosts should be able to supply it without adopting a new terminal
   UI. Add an embedding example and a session harness that submits code and
   requests completion between submissions. Keep a full interactive shell,
   startup configuration, history, and prompt customization outside this task.

   Address session state explicitly: `Resolver::new` starts with empty bindings,
   `merge_name_bindings` appends local IDs without rebasing, and runtime
   registration currently allocates new variable IDs per compilation. Repeatedly
   cloning a compiler and invoking those APIs does not establish a persistent
   frontend session. Add seeded analysis with coherent arena IDs and retain the
   local-to-runtime mappings needed for existing session variables. Preserve
   committed type arenas and local alias definitions rather than reconstructing
   them from upstream AST bodies or replaying executed source.

   Build each editing analysis in disposable state seeded from that committed
   session. Never append speculative sources, definitions, diagnostics, or
   runtime registrations to the live engine on Tab. Do not run IR generation or
   evaluate the unfinished buffer. Repeated completion requests must leave
   session bindings and engine arena sizes unchanged. Strict submission and
   runtime commit behavior remain separate from completion analysis; runtime
   execution errors do not imply rollback of real execution side effects.

   Add a thin optional Reedline adapter, using the sibling checkout's editor
   version when integrating there. Convert only the final suggestions and edit
   ranges. Do not call `nu_cli::NuCompleter`, because its site analysis depends
   on upstream AST. The core library and its tests must work without Reedline.

   Milestones 1–5 are the initial REPL completion delivery.

6. Add member and custom argument completion.

   Use `AstNode::MemberAccess` and known local record/table types to suggest
   fields, replacing only the active segment. Supplement this with already
   available session values through explicit ID mappings, including environment
   fields. Do not evaluate arbitrary targets such as `(some-command).field`.
   Missing or erroneous type information must not disable other providers.

   Support static/builtin parameter completions where the underlying language
   feature is already implemented. Follow local parameter `custom_completion`
   links and imported completion metadata for custom completers. Build their
   buffer/argument/context inputs from local AST links and spans. Execute only
   the selected completer through an IR-compatible invocation path; do not
   synthesize an upstream AST call or execute the edited command. Preserve empty
   answer versus decline semantics and surface completer failures without
   losing the REPL.

   Defer module/overlay/export completion until this parser supports those
   language constructs. Interactive custom completers and configurable external
   completers can follow the noninteractive protocol.

7. Measure responsiveness, then add scheduling and caching as needed.

   Benchmark analysis separately from filesystem/PATH providers on nested and
   incomplete buffers, including a session with many committed definitions.
   Reuse immutable session metadata and avoid rechecking all historical source
   on every keystroke. Record latency and allocations before choosing targets
   or adding incremental parsing.

   For background work, coalesce requests, support cancellation, and discard
   results from older buffer/session generations. Cache only with explicit
   invalidation for cwd, PATH/environment, declarations, variables, configuration,
   and relevant filesystem changes. Do not assume that extending a prefix makes
   old dynamic results reusable. Add fuzzy matching after span and provider
   behavior is stable.

Acceptance tests should assert the resolved site, offered candidates, exact
replacement range, and the buffer after applying the edit. Use isolated engine
state and temporary filesystem fixtures, not the developer's cwd or PATH.

| Input or scenario (`<TAB>` marks the cursor) | Required behavior |
| --- | --- |
| `<TAB>`, `str <TAB>`, `str jo<TAB>`, `print hi \| <TAB>`, `print hi; <TAB>` | Empty command position, multiword heads, and separators route correctly. |
| `ls --<TAB>`, `ls -<TAB>`, a declared `cmd --output <TAB>` / `cmd --output=pa<TAB>` | Distinguish flag names from values; preserve the flag and equals sign when replacing a value. |
| `$<TAB>`, `$na<TAB>`, `$record.<TAB>`, `$record.na<TAB>` | Preserve incomplete variable/member context; replace only the intended name or field. |
| `cd <TAB>`, file-shaped argument, numeric-shaped argument | Directory-only, file, and no generic-path fallback policies work even for empty slots. |
| Unfinished quoted path, trailing escape, missing closing delimiter, incomplete redirection | Completion remains available, ranges stay valid, and structured completeness is accurate. |
| Nested blocks/closures/interpolation and shadowed variables | The innermost site and only visible bindings are used; variables declared later do not leak backward. |
| A word split by the cursor, non-ASCII text, malformed suffix after the cursor, nonzero source offset | Prefix matching and complete-word replacement use correct byte ranges and preserve unrelated text. |
| Comment at cursor; literal portion of interpolation | No command/variable completion leaks into a non-code region. |
| Existing command, variable, alias, cwd, or PATH changes between prompts | New requests see committed state with coherent local/runtime IDs. |
| Repeated Tab, abandoned editing buffer, failed compilation | Completion publishes nothing; speculative definitions and sources never become visible later. |
| Custom completer returns an empty answer or declines | Only decline permits fallback. |

Also sweep every character boundary of representative malformed buffers to
check termination, valid sites, and in-bounds edits. Run existing parser/resolver/
typechecker/runtime tests throughout implementation, plus focused completion
tests and the session harness. Inspect dependency and call-site changes to
ensure production completion introduces no legacy AST or parser path.

The first implementation change should cover the API, recovery, and structural
site tests. Establishing that foundation makes the later providers small and
keeps the `AstNode` constraint enforceable.
