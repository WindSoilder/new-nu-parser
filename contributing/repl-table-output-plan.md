# Nushell-style REPL table output

Render final structured REPL results with the existing Nushell table command.
The lexer, parser, resolver, typechecker, and direct IR execution stay as they
are. This is a change at the output boundary in `ReplHost::submit`.

## Findings from the sibling Nushell checkout

| Source | Relevant behavior |
| --- | --- |
| `../nushell/crates/nu-cli/src/util.rs`, `evaluate_parsed_block` | Evaluates to `PipelineExecutionData`, passes its body to `print_pipeline`, and handles execution status after consuming output. |
| Same file, `print_pipeline` | Applies the configured `display_output` hook, then prints its output raw. Without a hook, calls `PipelineData::print_table`. |
| `../nushell/crates/nu-protocol/src/pipeline/pipeline_data.rs`, `print_table` | Runs the cached built-in table declaration directly using an IR call, then writes the rendered output. Nonbinary byte streams are written directly. Missing table declarations fall back to ordinary output. |
| `../nushell/crates/nu-command/src/viewers/table.rs`, `Table::run` / `handle_table_command` | Renders records, lists, ranges, list streams, and binary data using Nushell's configuration, terminal width, styles, metadata, and stream batching. |
| `../nushell/crates/nu-command/src/default_context.rs`, `add_shell_command_context` | Registers `Table` and caches its ID in `engine.table_decl_id`. Our `runtime::default_context` already uses this context. |
| `../nushell/crates/nu-protocol/src/config/hooks.rs`, `Hooks::DEFAULT_DISPLAY_OUTPUT` | The upstream default hook selects `table -e` when terminal width is at least 100 columns, otherwise `table`. |

Locally, `src/repl.rs` currently prints final results with `print_raw`. The
`Print` command in `src/runtime.rs` already uses `print_table` for its normal
output, demonstrating that the renderer is available with existing dependencies.

## Implementation plan

1. In `ReplHost::submit`, keep the existing suppression of
   `PipelineData::Value(Value::Nothing { .. }, _)`. For other results, call:

   ```rust
   let no_newline = matches!(&body, PipelineData::ByteStream(..));
   body.print_table(&self.engine, &mut self.stack, no_newline, false)
   ```

   Pass the original `PipelineData` directly. Do not collect streams, stringify
   records, append `| table` to submitted source, or parse a generated command.
   The existing helper invokes the runtime command without an upstream AST.

2. Preserve pipeline metadata and the execution exit future. Consume output
   before checking the exit future, as the current REPL does. Propagate display
   errors as output errors and make sure they set a failing REPL status. Keep
   completion/session commits independent of display success: formatting cannot
   undo execution effects.

3. Let the existing renderer handle table themes, widths, colors, indexes,
   pagination, binary hexdumps, and custom values. Text and external byte streams
   should retain their bytes and newline behavior. Commands already producing
   formatted text, such as an explicit `| table`, should not gain a second box.
   Empty lists/records should follow the renderer's configuration; `null` and
   empty pipelines should stay silent.

4. Add focused tests for the output boundary. A recording table command installed
   through `ReplHost::with_context` and `engine.table_decl_id` can verify that
   records/list streams reach the renderer intact and that scalar/text output is
   not collected prematurely. Capture actual output in a subprocess or terminal
   fixture for these acceptance cases:

   - a record and list of records show columns, field names, and values;
   - `ls` displays its structured rows as a table;
   - integers and strings remain readable, while `null` prints nothing;
   - explicit `| table` renders once;
   - external text without a trailing newline stays byte-for-byte unchanged;
   - display errors and failing external commands preserve failure reporting.

   Use a fixed width/theme and disable ANSI colors for rendering assertions.
   Test semantic contents and stable borders rather than terminal-dependent
   spacing. Verify the default engine has a built-in `table_decl_id`.

5. Document the new REPL output policy and run focused REPL tests plus existing
   execution tests. Use `cargo test --test repl -j 4` and
   `cargo test --features repl -j 4`; check formatting and the final diff.

## Scope and optional follow-up

The first change delivers Nushell table rendering for final REPL results with
no new dependency. It does not change batch output or the explicit `print --raw`
command.

Calling `print_table` directly does not run `hooks.display_output`, so the default
wide-terminal `table -e` selection and user-defined display hooks are separate
follow-up work. If requested, implement that policy through a direct runtime IR
call or evaluate hook source through this repository's parser. Do not reuse the
upstream hook evaluator, whose string-hook path calls the legacy parser.
