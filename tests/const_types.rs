use new_nu_parser::{
    compiler::Compiler,
    completions::{CompletionRequest, CompletionSession, complete_with_diagnostics},
    lexer::lex,
    parser::{AstNode, Parser},
    repl::ReplHost,
    resolver::Resolver,
    runtime,
    typechecker::Typechecker,
};
use nu_protocol::{
    PipelineData, Span, Value,
    engine::{EngineState, Stack, StateWorkingSet},
};

fn compile(source: &str, engine: &EngineState) -> Compiler {
    let mut compiler = Compiler::with_engine(engine);
    let offset = compiler.span_offset();
    compiler.add_file("const-types.nu", source.as_bytes());
    let (tokens, error) = lex(source.as_bytes(), offset);
    assert!(error.is_ok(), "{source}: {error:?}");
    compiler = Parser::new(compiler, tokens).parse();
    if compiler.errors.is_empty() {
        let mut resolver = Resolver::new(&compiler);
        resolver.resolve();
        compiler.merge_name_bindings(resolver.to_name_bindings());
    }
    if compiler.errors.is_empty() {
        let mut checker = Typechecker::new(&compiler);
        checker.typecheck();
        compiler.merge_types(checker.to_types());
    }
    compiler
}

fn value(source: &str) -> Value {
    let mut engine = runtime::default_context();
    let compiler = compile(source, &engine);
    assert!(
        compiler.errors.is_empty(),
        "{source}: {:?}",
        compiler.errors
    );
    runtime::evaluate(
        &compiler,
        compiler.root.unwrap(),
        &mut engine,
        &mut Stack::new(),
        PipelineData::empty(),
    )
    .unwrap_or_else(|error| panic!("{source}: {error}"))
    .body
    .into_value(Span::unknown())
    .unwrap()
}

#[test]
fn constants_evaluate_local_syntax_and_references() {
    for (source, expected) in [
        ("const x = 6 * 7; $x", Value::test_int(42)),
        (
            "const x = 6; const y: int = $x * 7; $y",
            Value::test_int(42),
        ),
        (
            "const x = {a: [2 3]}; const y = $x.a.1; $y",
            Value::test_int(3),
        ),
        (
            "const x = 42; const y = $\"answer=($x)\"; $y",
            Value::test_string("answer=42"),
        ),
        (
            "const x = 'hello' | str upcase; $x",
            Value::test_string("HELLO"),
        ),
        (
            "const x = if 2 < 3 { 42 } else { 0 }; $x",
            Value::test_int(42),
        ),
        (
            "const x = 42; def f [n: int = $x] { $n }; f",
            Value::test_int(42),
        ),
        ("const x = 42; def f [] { $x }; f", Value::test_int(42)),
        (
            "const x = false and (1 / 0 == 0); $x",
            Value::test_bool(false),
        ),
        ("const x = 42; (const x = 1); $x", Value::test_int(42)),
        ("const x = 1..3; $x | math sum", Value::test_int(6)),
        (
            "const x = [1] ++ [2]; $x",
            Value::test_list(vec![Value::test_int(1), Value::test_int(2)]),
        ),
    ] {
        assert_eq!(value(source), expected, "{source}");
    }
}

#[test]
fn constant_metadata_is_registered_without_runtime_initializer_calls() {
    let engine = runtime::default_context();
    let compiler = compile("const answer = 'forty-two' | str upcase", &engine);
    assert!(compiler.errors.is_empty(), "{:?}", compiler.errors);
    let mut working_set = StateWorkingSet::new(&engine);
    let (block, bindings) =
        runtime::compile_with_bindings(&compiler, compiler.root.unwrap(), &mut working_set)
            .unwrap();
    let (&local, expected) = compiler
        .constants
        .iter()
        .find(|(_, value)| value.as_str() == Ok("FORTY-TWO"))
        .unwrap();
    assert_eq!(
        working_set
            .get_constant(bindings.variables[&local])
            .unwrap(),
        expected
    );
    assert!(
        !working_set
            .get_block(block)
            .ir_block
            .as_ref()
            .unwrap()
            .instructions
            .iter()
            .any(|instruction| matches!(instruction, nu_protocol::ir::Instruction::Call { .. }))
    );
}

#[test]
fn constants_obey_lexical_order_and_ordinary_variable_shadowing() {
    assert_eq!(
        value("const x = 1; let y = (const x = 2; $x); [$x $y]"),
        Value::test_list(vec![Value::test_int(1), Value::test_int(2)])
    );
    let engine = runtime::default_context();
    for source in [
        "const x = $later; const later = 42",
        "let x = 42; const y = $x",
        "const x = 1; (let x = 2; const y = $x)",
        "mut x = 42; const y = $x",
        "const x = (^printf 'must-not-run')",
        "const x = (error make {msg: 'must-not-run'})",
        "const x: int = 'wrong'",
        "const x = 1; $x = 2",
        "def const [] {}",
        "def type [] {}",
        "const nu = 42",
    ] {
        let compiler = compile(source, &engine);
        assert!(
            !compiler.errors.is_empty(),
            "{source} must fail before runtime"
        );
    }
}

#[test]
fn type_aliases_expand_in_annotations_and_capture_their_definition_scope() {
    for (source, expected) in [
        ("type Num = int; let x: Num = 42; $x", Value::test_int(42)),
        (
            "type Num = int; type Numbers = list<Num>; let x: Numbers = [41 42]; $x.1",
            Value::test_int(42),
        ),
        (
            "type Point = record<x: int, y: int>; type Line = record<from: Point, to: Point>; let x: Line = {from: {x: 1, y: 2}, to: {x: 42, y: 4}}; $x.to.x",
            Value::test_int(42),
        ),
        (
            "type Num = int; def f [x: Num]: nothing -> Num { $x + 1 }; f 41",
            Value::test_int(42),
        ),
        (
            "type Num = int; type Old = Num; type Num = string; let x: Old = 42; $x",
            Value::test_int(42),
        ),
        (
            "type Num = int; type Num = list<Num>; let x: Num = [42]; $x.0",
            Value::test_int(42),
        ),
        (
            "type Num = int; def id<T> [x: T]: nothing -> T { $x }; let x: Num = id 42; $x",
            Value::test_int(42),
        ),
    ] {
        assert_eq!(value(source), expected, "{source}");
    }
}

#[test]
fn invalid_and_forward_type_aliases_are_diagnosed() {
    let engine = runtime::default_context();
    for source in [
        "type Num = Missing",
        "type int = string",
        "type Num = Num",
        "type Num = list<Num>",
        "type A = B; type B = A",
        "let x: Num = 42; type Num = int",
        "def f [x: Num] { $x }; type Num = int",
        "type Num = int; let x: Num = 'wrong'",
        "type Num = int; let x: Num<string> = 42",
    ] {
        let compiler = compile(source, &engine);
        assert!(!compiler.errors.is_empty(), "{source}");
    }
}

#[test]
fn constants_and_type_aliases_persist_between_repl_submissions() {
    let mut host = ReplHost::new().unwrap();
    host.submit("type Point = record<x: int>").unwrap();
    host.submit("const base = 41").unwrap();
    host.submit("const point: Point = {x: ($base + 1)}")
        .unwrap();
    host.submit("let result: Point = $point").unwrap();
    assert_eq!(
        host.completion_session().variables()["point"]
            .value
            .as_ref()
            .unwrap()
            .as_record()
            .unwrap()
            .get("x"),
        Some(&Value::test_int(42))
    );
    let blocks = host.engine().num_blocks();
    assert!(host.submit("let wrong: Point = {x: 'bad'}").is_err());
    assert_eq!(host.engine().num_blocks(), blocks);
    host.submit("let base = 9").unwrap();
    assert_eq!(
        host.completion_session().variables()["base"].value.as_ref(),
        Some(&Value::test_int(9))
    );
    assert!(host.submit("const invalid = $base").is_err());
    host.submit("let base = 10").unwrap();
    assert_eq!(
        host.completion_session().variables()["base"].value.as_ref(),
        Some(&Value::test_int(10))
    );
    host.submit("type Empty = record<>").unwrap();
    host.submit("let empty: Empty = {}").unwrap();
}

#[test]
fn editing_new_declarations_is_bounded_and_constant_names_complete() {
    let session = CompletionSession::new(std::env::current_dir().unwrap());
    for source in [
        "const",
        "const x =",
        "type",
        "type Point = record<x:",
        "plugin use $",
        "plugin use --plugin-config",
    ] {
        for cursor in 0..=source.len() {
            let analysis = new_nu_parser::completions::analyze(source, cursor);
            assert!(analysis.site.replacement.end <= source.len());
        }
    }
    let line = "const answer = 42; $ans";
    let response = complete_with_diagnostics(
        CompletionRequest {
            line,
            cursor: line.len(),
        },
        &session,
    );
    assert!(
        response
            .candidates
            .iter()
            .any(|candidate| candidate.replacement == "$answer")
    );
}

#[test]
fn plugin_use_has_a_dedicated_node_without_an_engine_or_registry() {
    let mut compiler = Compiler::new();
    compiler.add_file("editing.nu", b"plugin use fixture");
    let (tokens, error) = lex(b"plugin use fixture", 0);
    assert!(error.is_ok());
    let compiler = Parser::new(compiler, tokens).parse();
    assert!(compiler.errors.is_empty(), "{:?}", compiler.errors);
    assert!(
        compiler
            .ast_nodes
            .iter()
            .any(|node| matches!(node, AstNode::PluginUse(_)))
    );
}

#[test]
fn keyword_word_boundaries_preserve_dashed_command_names_and_data() {
    assert_eq!(
        value("def const-value [] { 42 }; const-value"),
        Value::test_int(42)
    );
    assert_eq!(
        value("def type-info [] { 42 }; type-info"),
        Value::test_int(42)
    );
    assert_eq!(
        value("{const: 42, type: 'value'}.const"),
        Value::test_int(42)
    );
    assert_eq!(
        value("def 'plugin use-status' [] { 42 }; plugin use-status"),
        Value::test_int(42)
    );
    assert_eq!(
        value("def 'plugin use' [] { 42 }; plugin use"),
        Value::test_int(42)
    );
}

#[test]
fn failed_submissions_publish_neither_constants_nor_type_aliases() {
    let mut host = ReplHost::new().unwrap();
    let variables = host.engine().num_vars();
    let aliases = host.engine().num_type_aliases();
    let blocks = host.engine().num_blocks();
    assert!(
        host.submit(
            "const unpublished = 42; type Unpublished = int; let invalid: Unpublished = 'bad'"
        )
        .is_err()
    );
    assert_eq!(host.engine().num_vars(), variables);
    assert_eq!(host.engine().num_type_aliases(), aliases);
    assert_eq!(host.engine().num_blocks(), blocks);
    assert!(
        !host
            .completion_session()
            .variables()
            .contains_key("unpublished")
    );
    assert!(host.submit("$unpublished").is_err());
    assert!(host.submit("let x: Unpublished = 42").is_err());
}

#[test]
fn constant_children_keep_registered_source_spans() {
    let mut engine = runtime::default_context();
    let delta = {
        let mut working_set = StateWorkingSet::new(&engine);
        let _ = working_set.add_file("previous.nu", b"previous file occupies engine spans");
        working_set.render()
    };
    engine.merge_delta(delta).unwrap();
    let compiler = compile("const xs = [41 42]; $xs", &engine);
    assert!(compiler.errors.is_empty(), "{:?}", compiler.errors);
    let mut working_set = StateWorkingSet::new(&engine);
    let (block, _) =
        runtime::compile_with_bindings(&compiler, compiler.root.unwrap(), &mut working_set)
            .unwrap();
    engine.merge_delta(working_set.render()).unwrap();
    let value = runtime::evaluate_block(&engine, &mut Stack::new(), block, PipelineData::empty())
        .unwrap()
        .body
        .into_value(Span::unknown())
        .unwrap();
    let second = &value.as_list().unwrap()[1];
    assert_eq!(
        engine.try_get_file_contents(second.span()),
        Some(b"42".as_slice())
    );
}
