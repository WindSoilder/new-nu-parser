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
configuration, plugins, startup hooks, or the interactive shell.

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

## Current execution limits

The backend lowers this parser's AST directly to `nu_protocol::ir::IrBlock`;
it never constructs Nushell `Expression` trees or invokes the upstream AST
compiler. It executes the existing Nushell IR engine and command implementations.
Supported parsed constructs include collections and cell paths, mutation,
conditionals and loops, commands and closures, aliases, extern signatures,
match patterns, exceptions/finally, external processes, pipes, and overwrite /
append redirections.

This remains an experimental frontend, with a smaller grammar than Nushell.
Open and exclusive ranges, match guards, modules/imports/overlays, and arbitrary
parser keywords are not implemented. Each pipeline element accepts one explicit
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
They are not exported as engine alias objects, do not appear in `scope aliases`,
and are not imported into later compiler instances. Custom commands and externs
can persist through a caller-owned engine. Executable `Block` envelopes contain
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
