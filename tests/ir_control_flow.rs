use new_nu_parser::{
    compiler::Compiler,
    lexer::lex,
    parser::Parser,
    resolver::Resolver,
    runtime::{self, ExecutionError},
    typechecker::{BOTTOM_TYPE, Type, Typechecker},
};
use nu_protocol::{
    IntoPipelineData, PipelineData, Span, Value,
    engine::{EngineState, Stack},
};

fn compile(source: &str) -> Compiler {
    let mut compiler = Compiler::new();
    compiler.add_file("control-flow.nu", source.as_bytes());
    let (tokens, result) = lex(source.as_bytes(), 0);
    assert!(result.is_ok(), "{source}: {result:?}");
    compiler = Parser::new(compiler, tokens).parse();
    assert!(
        compiler.errors.is_empty(),
        "{source}: {:?}",
        compiler.errors
    );
    let mut resolver = Resolver::new(&compiler);
    resolver.resolve();
    compiler.merge_name_bindings(resolver.to_name_bindings());
    if compiler.errors.is_empty() {
        let mut checker = Typechecker::new(&compiler);
        checker.typecheck();
        compiler.merge_types(checker.to_types());
    }
    compiler
}

fn execute(
    source: &str,
    input: PipelineData,
) -> Result<nu_protocol::PipelineExecutionData, ExecutionError> {
    let compiler = compile(source);
    runtime::evaluate(
        &compiler,
        compiler.root.expect("root"),
        &mut EngineState::new(),
        &mut Stack::new(),
        input,
    )
}

fn evaluate(source: &str) -> Value {
    execute(source, PipelineData::empty())
        .unwrap_or_else(|error| panic!("{source}: {error}"))
        .body
        .into_value(Span::unknown())
        .expect("value")
}

#[test]
fn branches_choose_values_and_support_else_if_and_unions() {
    assert_eq!(evaluate("if true { 1 } else { 'no' }"), Value::test_int(1));
    assert_eq!(
        evaluate("if false { 1 } else { 'no' }"),
        Value::test_string("no")
    );
    assert_eq!(
        evaluate("if false { 1 } else if true { 2 } else { 3 }"),
        Value::test_int(2)
    );
    assert!(matches!(evaluate("if false { 1 }"), Value::Nothing { .. }));
    assert!(matches!(evaluate("if true {}"), Value::Nothing { .. }));
    assert!(matches!(
        evaluate("if true { 1; } else { 2; }"),
        Value::Nothing { .. }
    ));
    let compiler = compile("if true { 1 } else { 'no' }");
    let types = compiler.type_info.expect("types");
    let root_type = types.node_types[compiler.root.expect("root").get()];
    assert!(matches!(types.types[root_type.get()], Type::OneOf(_)));
}

#[test]
fn empty_selected_branches_preserve_incoming_pipeline() {
    for source in [
        "if true {}",
        "if false { 1 } else {}",
        "if false { 1 } else if true {}",
    ] {
        let output = execute(source, Value::test_int(42).into_pipeline_data()).expect("execute");
        assert_eq!(
            output.body.into_value(Span::unknown()).expect("value"),
            Value::test_int(42)
        );
    }
    let output = execute("if false {}", Value::test_int(42).into_pipeline_data()).expect("execute");
    assert!(matches!(output.body, PipelineData::Empty));
}

#[test]
fn for_loops_iterate_lists_and_ranges_and_drain_outputs() {
    assert_eq!(
        evaluate("mut sum = 0; for n in [1 2 3] { $sum += $n; $n }; $sum"),
        Value::test_int(6)
    );
    assert_eq!(
        evaluate("mut sum = 0; for n in 1..5 { $sum += $n }; $sum"),
        Value::test_int(15)
    );
    assert_eq!(
        evaluate("mut sum = 0; for n in 1..3..7 { $sum += $n }; $sum"),
        Value::test_int(16)
    );
    assert_eq!(
        evaluate("mut sum = 0; for n in [] { $sum += 1 }; for n in 3..1 { $sum += 1 }; $sum"),
        Value::test_int(0)
    );
    assert!(matches!(
        evaluate("for n in [1 2] { $n }"),
        Value::Nothing { .. }
    ));
    assert!(matches!(
        execute("for n in 3..2..1 {}", PipelineData::empty()),
        Err(ExecutionError::Runtime(_))
    ));
}

#[test]
fn while_and_loop_reevaluate_conditions_and_support_mutation() {
    assert_eq!(
        evaluate("mut n = 0; while $n < 4 { $n += 1; $n }; $n"),
        Value::test_int(4)
    );
    assert_eq!(
        evaluate("mut n = 0; loop { $n += 1; if $n == 4 { break } }; $n"),
        Value::test_int(4)
    );
    assert_eq!(
        evaluate("mut n = 0; while false { $n += 1 }; $n"),
        Value::test_int(0)
    );
    assert!(matches!(evaluate("loop { break }"), Value::Nothing { .. }));
}

#[test]
fn nested_break_and_continue_target_their_lexical_loop() {
    assert_eq!(
        evaluate(
            "mut sum = 0; for i in 1..3 { if $i == 2 { continue }; for j in 1..5 { if $j == 2 { continue }; if $j == 4 { break }; $sum += $i * $j } }; $sum"
        ),
        Value::test_int(16)
    );
    assert_eq!(
        evaluate(
            "mut n = 0; mut sum = 0; while $n < 5 { $n += 1; if $n == 2 { continue }; if $n == 4 { break }; $sum += $n }; $sum"
        ),
        Value::test_int(4)
    );
    assert_eq!(
        evaluate("mut n = 0; loop { $n += 1; if $n < 3 { continue }; break }; $n"),
        Value::test_int(3)
    );
}

#[test]
fn early_return_exits_entire_block_from_branches_and_loops() {
    for (source, expected) in [
        ("return 7; 99", 7),
        ("let x = 7; return $x + 1; 99", 8),
        ("if true { return 9 } else { 4 }; 99", 9),
        ("for n in 1..3 { if $n == 2 { return $n } }; 99", 2),
        ("loop { while true { return 3 } }; 99", 3),
        ("let n: int = if true { return 5 } else { 2 }; $n", 5),
    ] {
        let output = execute(source, PipelineData::empty())
            .unwrap_or_else(|error| panic!("{source}: {error}"));
        assert!(output.early_return, "{source}");
        assert_eq!(
            output.body.into_value(Span::unknown()).expect("value"),
            Value::test_int(expected)
        );
    }
    let output =
        execute("return; 99", Value::test_int(42).into_pipeline_data()).expect("bare return");
    assert!(output.early_return);
    assert!(matches!(output.body, PipelineData::Empty));
    let compiler = compile("if true { return 1 } else { return 'no' }; 99");
    assert!(compiler.errors.is_empty(), "{:?}", compiler.errors);
    assert_eq!(
        compiler.node_types[compiler.root.expect("root").get()],
        BOTTOM_TYPE
    );
}

#[test]
fn invalid_loop_jumps_are_diagnostics_including_nested_function_boundaries() {
    for source in [
        "break",
        "continue",
        "if true { break }",
        "loop { let f = {|x| break}; break }",
        "loop { def f [] { continue }; break }",
    ] {
        let compiler = compile(source);
        assert!(
            compiler
                .errors
                .iter()
                .any(|error| error.message.contains("outside a loop")),
            "{source}: {:?}",
            compiler.errors
        );
    }
    let compiler = compile("return $missing");
    assert!(
        compiler
            .errors
            .iter()
            .any(|error| error.message.contains("not found"))
    );
}

#[test]
fn conditions_and_branches_are_lazy_and_loop_output_errors_are_drained() {
    assert_eq!(
        evaluate("mut n = 0; if false { $n = 9 } else { $n = 2 }; $n"),
        Value::test_int(2)
    );
    assert_eq!(evaluate("if true { 1 } else { 1 / 0 }"), Value::test_int(1));
    assert_eq!(
        evaluate("if false { 1 / 0 } else if true { 2 } else { 1 / 0 }"),
        Value::test_int(2)
    );
    assert_eq!(
        evaluate("mut n = 0; while false and (1 / 0 == 0) { $n += 1 }; $n"),
        Value::test_int(0)
    );
    assert!(matches!(
        execute("for n in [1] { 1 / 0 }", PipelineData::empty()),
        Err(ExecutionError::Runtime(_))
    ));
    assert!(matches!(
        execute("if 1 { 2 }", PipelineData::empty()),
        Err(ExecutionError::Compilation(_))
    ));
}
