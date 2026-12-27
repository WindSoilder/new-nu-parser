use new_nu_parser::{
    compiler::Compiler,
    ir_generator::{IrGenerator, builder},
    lexer::lex,
    parser::Parser,
    resolver::Resolver,
    runtime::{self, ExecutionError},
    typechecker::Typechecker,
};
use nu_protocol::{
    IntoPipelineData, PipelineData, Span, Value,
    engine::{EngineState, Stack, StateWorkingSet},
};

fn compile_source(source: &str) -> Compiler {
    let mut compiler = Compiler::new();
    compiler.add_file("execution.nu", source.as_bytes());
    let (tokens, error) = lex(source.as_bytes(), 0);
    assert!(error.is_ok(), "{error:?}");
    compiler = Parser::new(compiler, tokens).parse();
    assert!(compiler.errors.is_empty(), "{:?}", compiler.errors);
    let mut resolver = Resolver::new(&compiler);
    resolver.resolve();
    compiler.merge_name_bindings(resolver.to_name_bindings());
    assert!(compiler.errors.is_empty(), "{:?}", compiler.errors);
    let mut checker = Typechecker::new(&compiler);
    checker.typecheck();
    compiler.merge_types(checker.to_types());
    assert!(compiler.errors.is_empty(), "{:?}", compiler.errors);
    compiler
}

fn evaluate(source: &str) -> Value {
    let compiler = compile_source(source);
    let result = runtime::evaluate(
        &compiler,
        compiler.root.expect("parsed root"),
        &mut EngineState::new(),
        &mut Stack::new(),
        PipelineData::empty(),
    )
    .expect("IR executes");
    result.body.into_value(Span::unknown()).expect("value")
}

#[test]
fn arithmetic_and_comparisons_execute() {
    assert_eq!(evaluate("1 + 2 * 3"), Value::test_int(7));
    assert_eq!(evaluate("(20 - 2) // 4"), Value::test_int(4));
    assert_eq!(evaluate("2 ** 4 mod 5"), Value::test_int(1));
    assert_eq!(evaluate("1.25 + 2.5"), Value::test_float(3.75));
    assert_eq!(evaluate("3 >= 2"), Value::test_bool(true));
    assert_eq!(evaluate("\"abc\" =~ \"^a\""), Value::test_bool(true));
    assert_eq!(evaluate("true xor false"), Value::test_bool(true));
    assert_eq!(evaluate("null == null"), Value::test_bool(true));
}

#[test]
fn integer_formats_and_errors_are_checked() {
    assert_eq!(
        evaluate("1_000 + 0xff + 0o10 + 0b10"),
        Value::test_int(1265)
    );
    let compiler = compile_source("9223372036854775808");
    let error = runtime::evaluate(
        &compiler,
        compiler.root.expect("root"),
        &mut EngineState::new(),
        &mut Stack::new(),
        PipelineData::empty(),
    )
    .expect_err("overflow must fail codegen");
    assert!(matches!(error, ExecutionError::Compilation(_)));
    assert!(error.to_string().contains("out-of-range"));
}

#[test]
fn string_literals_decode_without_expression_trees() {
    assert_eq!(
        evaluate("\"hello\\nworld\""),
        Value::test_string("hello\nworld")
    );
    assert_eq!(evaluate("'literal\\n'"), Value::test_string("literal\\n"));
    assert_eq!(
        evaluate("r##'raw \\n 'quoted' \"text\"'##"),
        Value::test_string("raw \\n 'quoted' \"text\"")
    );
    assert_eq!(
        evaluate(r#""\a\e\0\x41\u{1f600}\(\$\ ""#),
        Value::test_string("\u{7}\u{1b}\0A😀($ ")
    );
    assert_eq!(evaluate("\"one\" + 'two'"), Value::test_string("onetwo"));
}

#[test]
fn boolean_short_circuit_skips_failing_rhs() {
    assert_eq!(evaluate("false and (1 / 0 == 0)"), Value::test_bool(false));
    assert_eq!(evaluate("true or (1 / 0 == 0)"), Value::test_bool(true));
    assert_eq!(evaluate("true and (2 == 2)"), Value::test_bool(true));
    assert_eq!(evaluate("false or (2 == 2)"), Value::test_bool(true));
}

#[test]
fn malformed_interpolation_returns_diagnostics_without_panicking() {
    for source in [r#"$"(1 +)""#, r#"$"(1 |)""#, r#"$"(let =)""#] {
        let mut compiler = Compiler::new();
        compiler.add_file("invalid-interpolation.nu", source.as_bytes());
        let (tokens, lexical) = lex(source.as_bytes(), 0);
        assert!(lexical.is_ok(), "{source}: {lexical:?}");
        let compiler = Parser::new(compiler, tokens).parse();
        assert!(!compiler.errors.is_empty(), "{source}");
    }
    for source in [r#"$"\q""#, r#"$"\u{zz}""#] {
        let compiler = compile_source(source);
        let error = runtime::evaluate(
            &compiler,
            compiler.root.expect("root"),
            &mut EngineState::new(),
            &mut Stack::new(),
            PipelineData::empty(),
        )
        .expect_err("invalid escape must remain an error");
        assert!(matches!(error, ExecutionError::Compilation(_)), "{source}");
    }
}

#[test]
fn generated_line_diagnostics_are_bounded() {
    let path =
        std::env::temp_dir().join(format!("new-nu-large-diagnostic-{}.nu", std::process::id()));
    std::fs::write(
        &path,
        format!("def f [\n{}\n] {{}}\n", "word! ".repeat(20_000)),
    )
    .unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_new-nu-parser"))
        .arg("--no-print")
        .arg(&path)
        .output()
        .unwrap();
    std::fs::remove_file(path).unwrap();
    assert!(!output.status.success());
    assert!(
        output.stderr.len() < 16_384,
        "{} bytes",
        output.stderr.len()
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Compiler err:"));
    assert!(stderr.contains("additional diagnostics omitted"));
}

#[test]
fn empty_blocks_preserve_input_and_semicolons_discard_output() {
    let compiler = compile_source("");
    let result = runtime::evaluate(
        &compiler,
        compiler.root.expect("root"),
        &mut EngineState::new(),
        &mut Stack::new(),
        Value::test_int(42).into_pipeline_data(),
    )
    .expect("empty block executes");
    assert_eq!(
        result.body.into_value(Span::unknown()).expect("value"),
        Value::test_int(42)
    );
    assert_eq!(evaluate("1; 2; 3"), Value::test_int(3));
    assert!(matches!(evaluate("1;"), Value::Nothing { .. }));
}

#[test]
fn registered_ir_has_valid_metadata_and_engine_spans() {
    let compiler = compile_source("1 + 2");
    let mut engine = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine);
    let _ = working_set.add_file("existing.nu", b"preceding source");
    let block_id = runtime::compile(&compiler, compiler.root.expect("root"), &mut working_set)
        .expect("compile");
    engine.merge_delta(working_set.render()).expect("merge");
    let block = engine.get_block(block_id);
    assert!(block.pipelines.is_empty());
    let ir = block.ir_block.as_ref().expect("IR");
    builder::validate(ir).expect("valid structure");
    assert!(
        ir.spans
            .iter()
            .all(|span| span.start >= b"preceding source".len())
    );
    assert!(ir.display(&engine).to_string().contains("return"));
    assert_eq!(
        runtime::evaluate_block(&engine, &mut Stack::new(), block_id, PipelineData::empty())
            .expect("execute registered block")
            .body
            .into_value(Span::unknown())
            .expect("value"),
        Value::test_int(3)
    );
}

#[test]
fn generation_restarts_and_failure_never_returns_partial_ir() {
    let compiler = compile_source("1 + 2");
    let mut generator = IrGenerator::new(&compiler);
    generator.generate();
    let first = generator.display_state();
    generator.generate();
    assert_eq!(generator.display_state(), first);
    generator.finish().expect("valid IR");
    let mut invalid = IrGenerator::new(&compiler);
    invalid.generate_root(new_nu_parser::id::NodeId::new(usize::MAX));
    assert!(invalid.finish().is_err());
}

#[test]
fn invalid_ir_is_rejected_before_evaluation() {
    use nu_protocol::{RegId, ir::Instruction};
    let mut invalid = builder::IrBlockBuilder::new();
    assert!(
        invalid
            .push(Instruction::Return { src: RegId::new(1) }, Span::unknown())
            .is_err()
    );

    let mut unresolved = builder::IrBlockBuilder::new();
    let label = unresolved.label();
    unresolved
        .branch(Instruction::Jump { index: 0 }, label, Span::unknown())
        .expect("branch");
    unresolved
        .push(Instruction::Return { src: RegId::new(0) }, Span::unknown())
        .expect("return");
    assert!(unresolved.finish().is_err());

    let compiler = compile_source("1 + 2");
    let mut generator = IrGenerator::new(&compiler);
    generator.generate();
    let mut ir = generator.finish().expect("IR");
    ir.comments.pop();
    assert!(builder::validate(&ir).is_err());
}

#[test]
fn cli_run_prints_result_and_propagates_runtime_errors() {
    let directory = std::env::temp_dir().join(format!("new-nu-ir-cli-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("temporary directory");
    let source = directory.join("input.nu");
    std::fs::write(&source, "1 + 2").expect("source");
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_new-nu-parser"))
        .arg("--run")
        .arg(&source)
        .output()
        .expect("CLI");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "3\n");
    std::fs::write(&source, "1 / 0").expect("source");
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_new-nu-parser"))
        .arg(&source)
        .arg("--run")
        .output()
        .expect("CLI");
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("zero"));
    std::fs::remove_dir_all(directory).expect("clean temporary source");
}
