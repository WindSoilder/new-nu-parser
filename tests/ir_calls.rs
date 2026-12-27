use new_nu_parser::{
    compiler::Compiler, lexer::lex, parser::Parser, resolver::Resolver, runtime,
    typechecker::Typechecker,
};
use nu_engine::CallExt;
use nu_protocol::{
    IntoPipelineData, ListStream, PipelineData, Signals, Signature, Span, SyntaxShape, Value,
    engine::{Call, Command, EngineState, Stack, StateWorkingSet},
};
use std::sync::{Arc, Mutex};

fn compile(source: &str, engine: &EngineState) -> Compiler {
    let mut compiler = Compiler::with_engine(engine);
    compiler.add_file("calls.nu", source.as_bytes());
    let (tokens, error) = lex(source.as_bytes(), 0);
    assert!(error.is_ok(), "{error:?}");
    compiler = Parser::new(compiler, tokens).parse();
    assert!(
        compiler.errors.is_empty(),
        "{source}: {:?}",
        compiler.errors
    );
    let mut resolver = Resolver::new(&compiler);
    resolver.resolve();
    compiler.merge_name_bindings(resolver.to_name_bindings());
    assert!(
        compiler.errors.is_empty(),
        "{source}: {:?}",
        compiler.errors
    );
    let mut checker = Typechecker::new(&compiler);
    checker.typecheck();
    compiler.merge_types(checker.to_types());
    assert!(
        compiler.errors.is_empty(),
        "{source}: {:?}",
        compiler.errors
    );
    compiler
}
fn run(source: &str, engine: &mut EngineState) -> Result<Value, String> {
    let compiler = compile(source, engine);
    runtime::evaluate(
        &compiler,
        compiler.root.unwrap(),
        engine,
        &mut Stack::new().collect_value(),
        PipelineData::empty(),
    )
    .map_err(|e| e.to_string())?
    .body
    .into_value(Span::unknown())
    .map_err(|e| e.to_string())
}
fn value(source: &str) -> Value {
    run(source, &mut runtime::default_context()).unwrap_or_else(|e| panic!("{source}: {e}"))
}

#[test]
fn call_arguments_skip_collection_only_for_known_values() {
    use nu_protocol::ir::Instruction;
    for (source, expected_collects) in [
        ("let x = 3; echo $x 4 true 'text'", 0),
        ("echo (echo 3)", 1),
        ("echo $in", 1),
        ("def value []: nothing -> int { 3 }; echo (value)", 1),
    ] {
        let engine = runtime::default_context();
        let compiler = compile(source, &engine);
        let mut ws = StateWorkingSet::new(&engine);
        let root = runtime::compile(&compiler, compiler.root.unwrap(), &mut ws).unwrap();
        let ir = ws.get_block(root).ir_block.as_ref().unwrap();
        if source == "echo $in" {
            assert!(
                ir.instructions.windows(2).any(|pair| matches!(pair,
                [Instruction::Clone { dst, .. }, Instruction::Collect { src_dst }]
                    if dst == src_dst)),
                "{source}"
            );
        } else {
            assert_eq!(
                ir.instructions
                    .iter()
                    .filter(|instruction| matches!(instruction, Instruction::Collect { .. }))
                    .count(),
                expected_collects,
                "{source}"
            );
        }
    }
}

fn registered_root_ir(source: &str, engine: &EngineState) -> nu_protocol::ir::IrBlock {
    let compiler = compile(source, engine);
    let mut ws = StateWorkingSet::new(engine);
    let root = runtime::compile(&compiler, compiler.root.unwrap(), &mut ws).unwrap();
    ws.get_block(root).ir_block.as_ref().unwrap().clone()
}

#[test]
fn binary_rhs_skips_collection_only_for_proven_local_value_results() {
    use nu_protocol::ir::Instruction;
    for source in [
        "def f [x: int] { $x * 2 }; 1 + (f 3)",
        "def f [x: int y: int] { $x + $y }; 1 + (f 2 3)",
        "def f [x: int = 2 --plus: int = 3] { $x + $plus }; 1 + (f --plus 4)",
        "def f [...rest: int] { $rest }; [1] ++ (f 2 3)",
        "def f [] { 2 }; 1 + (f)",
        "def f [x: bool] { not $x }; true and (f false)",
        "def f [x: int] { (($x * 2)) }; 1 + ((f 3))",
        "1 + (f 3); def f [x: int] { $x * 2 }",
    ] {
        let ir = registered_root_ir(source, &runtime::default_context());
        assert!(
            ir.instructions.windows(2).any(|pair| matches!(pair,
            [Instruction::Call { src_dst, .. }, Instruction::BinaryOp { rhs, .. }]
                if src_dst == rhs)),
            "{source}"
        );
        new_nu_parser::ir_generator::builder::validate(&ir).unwrap();
    }
}

#[test]
fn binary_rhs_keeps_collection_for_uncertain_producers_and_call_contexts() {
    use nu_protocol::ir::Instruction;
    for source in [
        "1 + (random int 2..2)",
        "def f []: nothing -> number { 1..3 | math sum }; 1 + (f)",
        "def f [] { $in }; 1 + (f)",
        "let x = 3; def f [] { $x * 2 }; 1 + (f)",
        "def f [x: int] { $x * 2 }; alias a = f; 1 + (a 3)",
        "def f [x: int]: int -> int { $x * 2 }; 1 + (2 | f 3)",
        "def f [x: int] { return ($x * 2) }; 1 + (f 3)",
        "def f [x: int] { if true { $x * 2 } else { 0 } }; 1 + (f 3)",
        "def f [x: int] { let y = $x; $y * 2 }; 1 + (f 3)",
        "def f [] { 3; }; null == (f)",
        "def f [x: int] { $x * 2 }; 1 + (f 3 o> /tmp/unused-call-result-test)",
        "def printf [x: int] { $x * 2 }; null == (^printf '%s' 'b')",
    ] {
        let ir = registered_root_ir(source, &runtime::default_context());
        assert!(
            ir.instructions.windows(2).any(|pair| matches!(pair,
            [Instruction::Collect { src_dst }, Instruction::BinaryOp { rhs, .. }]
                if src_dst == rhs)),
            "{source}"
        );
    }

    let mut engine = runtime::default_context();
    run("def earlier [x: int] { $x * 2 }", &mut engine).unwrap();
    let ir = registered_root_ir("1 + (earlier 3)", &engine);
    assert!(ir.instructions.windows(2).any(|pair| matches!(pair,
        [Instruction::Collect { src_dst }, Instruction::BinaryOp { rhs, .. }]
            if src_dst == rhs)));
}

#[test]
fn sourced_command_results_keep_their_collection() {
    use nu_protocol::ir::Instruction;
    let dir = std::env::temp_dir().join(format!("new-nu-result-source-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("read.nu"), "$x").unwrap();
    let source = "def f [x: int] { source read.nu }; 1 + (f 3)";
    let mut engine = runtime::default_context();
    let mut compiler = Compiler::with_engine(&engine);
    compiler.add_file(&dir.join("main.nu").to_string_lossy(), source.as_bytes());
    let (tokens, error) = lex(source.as_bytes(), 0);
    assert!(error.is_ok());
    compiler = Parser::new(compiler, tokens).parse();
    compiler = new_nu_parser::modules::prepare_with_engine(compiler, &[], &dir, &engine);
    assert!(compiler.errors.is_empty(), "{:?}", compiler.errors);
    let mut resolver = Resolver::new(&compiler);
    resolver.resolve();
    compiler.merge_name_bindings(resolver.to_name_bindings());
    let mut checker = Typechecker::new(&compiler);
    checker.typecheck();
    compiler.merge_types(checker.to_types());
    assert!(compiler.errors.is_empty(), "{:?}", compiler.errors);
    let mut ws = StateWorkingSet::new(&engine);
    let (root, bindings) =
        runtime::compile_with_bindings(&compiler, compiler.root.unwrap(), &mut ws).unwrap();
    assert!(bindings.materialized_declarations.is_empty());
    assert!(
        ws.get_block(root)
            .ir_block
            .as_ref()
            .unwrap()
            .instructions
            .windows(2)
            .any(|pair| matches!(pair,
        [Instruction::Collect { src_dst }, Instruction::BinaryOp { rhs, .. }] if src_dst == rhs))
    );
    engine.merge_delta(ws.render()).unwrap();
    let result =
        runtime::evaluate_block(&engine, &mut Stack::new(), root, PipelineData::empty()).unwrap();
    assert_eq!(
        result.body.into_value(Span::unknown()).unwrap(),
        Value::test_int(4)
    );
    nu_protocol::process::check_exit_status_future(result.exit).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn upstream_builtins_flags_rest_spreads_and_nested_calls() {
    assert_eq!(value("echo 1 2 ...[3 4] | length"), Value::test_int(4));
    assert_eq!(
        value("echo (echo 4) (echo 5) | math sum"),
        Value::test_int(9)
    );
    assert_eq!(
        value("'ababa' | str replace --all a z"),
        Value::test_string("zbzbz")
    );
    assert_eq!(value("'AbC' | str contains -i b"), Value::test_bool(true));
    assert_eq!(
        value("echo hello world"),
        Value::test_list(vec![
            Value::test_string("hello"),
            Value::test_string("world")
        ])
    );
}

#[test]
fn input_survives_operands_arguments_initializers_and_earlier_statements() {
    assert_eq!(value("4 | ($in + $in)"), Value::test_int(8));
    assert_eq!(
        value("4 | (echo $in $in)"),
        Value::test_list(vec![Value::test_int(4), Value::test_int(4)])
    );
    assert_eq!(value("4 | (let x = $in; $x + $in)"), Value::test_int(8));
    assert_eq!(value("4 | (let x = 2; $x + $in)"), Value::test_int(6));
    assert_eq!(value("4 | ($in + 1) | ($in + 2)"), Value::test_int(7));
    assert_eq!(
        value("4 | (let x = [$in $in]; $x | math sum)"),
        Value::test_int(8)
    );
}

#[derive(Clone)]
struct Mark {
    log: Arc<Mutex<Vec<i64>>>,
    lazy: bool,
}
impl Command for Mark {
    fn name(&self) -> &str {
        if self.lazy { "lazy" } else { "mark" }
    }
    fn description(&self) -> &str {
        "Record evaluation order"
    }
    fn signature(&self) -> Signature {
        Signature::build(self.name()).required("value", SyntaxShape::Int, "value")
    }
    fn run(
        &self,
        engine: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _: PipelineData,
    ) -> Result<PipelineData, nu_protocol::ShellError> {
        let value: i64 = call.req(engine, stack, 0)?;
        let log = self.log.clone();
        if self.lazy {
            Ok(PipelineData::ListStream(
                ListStream::new(
                    std::iter::once_with(move || {
                        log.lock().unwrap().push(value);
                        Value::test_int(value)
                    }),
                    call.head,
                    Signals::empty(),
                ),
                None,
            ))
        } else {
            log.lock().unwrap().push(value);
            Ok(Value::int(value, call.head).into_pipeline_data())
        }
    }
}
#[derive(Clone)]
struct Args;
impl Command for Args {
    fn name(&self) -> &str {
        "args"
    }
    fn description(&self) -> &str {
        "Return arguments"
    }
    fn signature(&self) -> Signature {
        Signature::build("args")
            .rest("rest", SyntaxShape::Any, "args")
            .named("named", SyntaxShape::Int, "value", Some('v'))
            .switch("quiet", "quiet", Some('q'))
    }
    fn run(
        &self,
        engine: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _: PipelineData,
    ) -> Result<PipelineData, nu_protocol::ShellError> {
        let mut args: Vec<Value> = call.rest(engine, stack, 0)?;
        if let Some(value) = call.get_flag::<i64>(engine, stack, "named")? {
            args.push(Value::test_int(value));
        }
        args.push(Value::test_bool(call.has_flag(engine, stack, "quiet")?));
        Ok(Value::list(args, call.head).into_pipeline_data())
    }
}
#[test]
fn value_call_rhs_keeps_argument_order_and_error_values() {
    let mut engine = runtime::default_context();
    let log = Arc::new(Mutex::new(vec![]));
    let delta = {
        let mut ws = StateWorkingSet::new(&engine);
        ws.add_decl(Box::new(Mark {
            log: log.clone(),
            lazy: false,
        }));
        ws.add_decl(Box::new(Mark {
            log: log.clone(),
            lazy: true,
        }));
        ws.add_decl(Box::new(ErrorValue));
        ws.render()
    };
    engine.merge_delta(delta).unwrap();
    assert_eq!(
        run(
            "def double [x: int] { $x * 2 }; (mark 1) + (double (mark 2))",
            &mut engine
        )
        .unwrap(),
        Value::test_int(5)
    );
    assert_eq!(*log.lock().unwrap(), vec![1, 2]);
    log.lock().unwrap().clear();
    assert_eq!(
        run(
            "def identity [x: list] { $x }; (lazy 1) ++ (identity [(mark 2)])",
            &mut engine
        )
        .unwrap(),
        Value::test_list(vec![Value::test_int(1), Value::test_int(2)])
    );
    assert_eq!(*log.lock().unwrap(), vec![1, 2]);
    assert_eq!(
        run(
            "def identity [x] { $x }; try { 1 + (identity (error-value)) } catch { 7 }",
            &mut engine
        )
        .unwrap(),
        Value::test_int(7)
    );
}

#[test]
fn arguments_run_in_source_order_and_collect_lazy_values_before_later_effects() {
    let mut engine = runtime::default_context();
    let log = Arc::new(Mutex::new(vec![]));
    let delta = {
        let mut ws = StateWorkingSet::new(&engine);
        ws.add_decl(Box::new(Args));
        ws.add_decl(Box::new(Mark {
            log: log.clone(),
            lazy: false,
        }));
        ws.add_decl(Box::new(Mark {
            log: log.clone(),
            lazy: true,
        }));
        ws.render()
    };
    engine.merge_delta(delta).unwrap();
    let result = run(
        "args (mark 1) --named=(mark 2) (mark 3) ...[(mark 4)] -q",
        &mut engine,
    )
    .unwrap();
    assert_eq!(*log.lock().unwrap(), vec![1, 2, 3, 4]);
    assert_eq!(
        result,
        Value::test_list(vec![
            Value::test_int(1),
            Value::test_int(3),
            Value::test_int(4),
            Value::test_int(2),
            Value::test_bool(true)
        ])
    );
    log.lock().unwrap().clear();
    run("args (lazy 5) --named (mark 6)", &mut engine).unwrap();
    assert_eq!(*log.lock().unwrap(), vec![5, 6]);
}
#[test]
fn external_stdout_pipelines_numeric_args_and_exit_status() {
    assert_eq!(value("^printf '%s' 42"), Value::test_string("42"));
    assert_eq!(value("^printf 'hello' | str length"), Value::test_int(5));
    assert_eq!(value("^printf '%s' --hello"), Value::test_string("--hello"));
    let error = run("^sh -c 'exit 7'", &mut runtime::default_context()).unwrap_err();
    assert!(error.contains("non-zero exit code"), "{error}");
    let result = value("^sh -c 'printf out; printf err >&2; exit 7' | complete");
    let record = result.as_record().unwrap();
    assert_eq!(record.get("stdout").unwrap(), &Value::test_string("out"));
    assert_eq!(record.get("stderr").unwrap(), &Value::test_string("err"));
    assert_eq!(record.get("exit_code").unwrap(), &Value::test_int(7));
}
#[test]
fn environment_context_and_updates_use_runtime_environment() {
    assert_eq!(
        value("$env.PWD"),
        Value::test_string(std::env::current_dir().unwrap().to_string_lossy())
    );
    assert!(value("$env.PATH").as_str().unwrap().contains('/'));
    assert_eq!(
        value("$env.TEST_DIRECT_IR = 3; $env.TEST_DIRECT_IR += 4; $env.TEST_DIRECT_IR"),
        Value::test_int(7)
    );
    assert_eq!(
        value(
            "$env.TEST_DIRECT_IR = {value: 2}; $env.TEST_DIRECT_IR.value += 3; $env.TEST_DIRECT_IR.value"
        ),
        Value::test_int(5)
    );
    assert!(value("$nu.pid").as_int().unwrap() > 0);
}

#[derive(Clone)]
struct Numbers(Arc<Mutex<Vec<i64>>>);
impl Command for Numbers {
    fn name(&self) -> &str {
        "numbers"
    }
    fn description(&self) -> &str {
        "Count stream consumption"
    }
    fn signature(&self) -> Signature {
        Signature::build("numbers")
    }
    fn run(
        &self,
        _: &EngineState,
        _: &mut Stack,
        call: &Call,
        _: PipelineData,
    ) -> Result<PipelineData, nu_protocol::ShellError> {
        let log = self.0.clone();
        Ok(PipelineData::ListStream(
            ListStream::new(
                (0..100).map(move |i| {
                    log.lock().unwrap().push(i);
                    Value::test_int(i)
                }),
                call.head,
                Signals::empty(),
            ),
            None,
        ))
    }
}

#[derive(Clone)]
struct TypedNumbers(Numbers);
impl Command for TypedNumbers {
    fn name(&self) -> &str {
        "typed-numbers"
    }
    fn description(&self) -> &str {
        "Advertise a scalar return type while producing a lazy stream"
    }
    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .input_output_types(vec![(nu_protocol::Type::Nothing, nu_protocol::Type::Int)])
    }
    fn run(
        &self,
        engine: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, nu_protocol::ShellError> {
        self.0.run(engine, stack, call, input)
    }
}

#[test]
fn a_scalar_return_annotation_does_not_certify_a_streaming_command() {
    use nu_protocol::ir::Instruction;
    let mut engine = runtime::default_context();
    let log = Arc::new(Mutex::new(vec![]));
    let delta = {
        let mut ws = StateWorkingSet::new(&engine);
        ws.add_decl(Box::new(TypedNumbers(Numbers(log.clone()))));
        ws.render()
    };
    engine.merge_delta(delta).unwrap();
    let ir = registered_root_ir(
        "def apparent []: nothing -> int { typed-numbers }; 1 + (apparent)",
        &engine,
    );
    assert!(ir.instructions.windows(2).any(|pair| matches!(pair,
        [Instruction::Collect { src_dst }, Instruction::BinaryOp { rhs, .. }]
            if src_dst == rhs)));
    assert_eq!(
        run(
            "def apparent []: nothing -> int { typed-numbers }; try { 1 + (apparent) } catch { 7 }",
            &mut engine
        )
        .unwrap(),
        Value::test_int(7)
    );
    assert_eq!(*log.lock().unwrap(), (0..100).collect::<Vec<_>>());
}

#[test]
fn pipelines_remain_lazy_when_later_or_unrelated_nodes_read_input() {
    let mut engine = runtime::default_context();
    let log = Arc::new(Mutex::new(vec![]));
    let delta = {
        let mut ws = StateWorkingSet::new(&engine);
        ws.add_decl(Box::new(Numbers(log.clone())));
        ws.render()
    };
    engine.merge_delta(delta).unwrap();
    assert_eq!(
        run("numbers | first 1 | $in", &mut engine).unwrap(),
        Value::test_list(vec![Value::test_int(0)])
    );
    assert_eq!(*log.lock().unwrap(), vec![0]);
    log.lock().unwrap().clear();
    assert_eq!(
        run("numbers | first 1; $in", &mut engine).unwrap(),
        Value::test_nothing()
    );
    assert_eq!(*log.lock().unwrap(), vec![0]);
    assert_eq!(
        run("9 | $in; 4 | $in; $in", &mut engine).unwrap(),
        Value::test_nothing()
    );
}

#[test]
fn statement_discard_consumes_streams_from_a_branch_bypassing_an_empty_load() {
    let mut engine = runtime::default_context();
    let log = Arc::new(Mutex::new(vec![]));
    let delta = {
        let mut ws = StateWorkingSet::new(&engine);
        ws.add_decl(Box::new(Numbers(log.clone())));
        ws.render()
    };
    engine.merge_delta(delta).unwrap();
    assert_eq!(
        run(
            "if false { let unused = 1 } else { numbers }; 7",
            &mut engine
        )
        .unwrap(),
        Value::test_int(7)
    );
    assert_eq!(*log.lock().unwrap(), (0..100).collect::<Vec<_>>());
}

#[derive(Clone)]
struct ErrorValue;

impl Command for ErrorValue {
    fn name(&self) -> &str {
        "error-value"
    }
    fn description(&self) -> &str {
        "Return an error as a value rather than raising it"
    }
    fn signature(&self) -> Signature {
        Signature::build(self.name())
    }
    fn run(
        &self,
        _: &EngineState,
        _: &mut Stack,
        call: &Call,
        _: PipelineData,
    ) -> Result<PipelineData, nu_protocol::ShellError> {
        Ok(Value::error(
            nu_protocol::ShellError::DivisionByZero { span: call.head },
            call.head,
        )
        .into_pipeline_data())
    }
}

#[test]
fn statement_discard_raises_error_values_from_alternate_branches() {
    let mut engine = runtime::default_context();
    let delta = {
        let mut ws = StateWorkingSet::new(&engine);
        ws.add_decl(Box::new(ErrorValue));
        ws.render()
    };
    engine.merge_delta(delta).unwrap();
    assert!(
        run("if false { null } else { error-value }; 7", &mut engine)
            .unwrap_err()
            .contains("zero")
    );
    assert_eq!(
        run(
            "try { if false { let n = 1 } else { error-value }; 99 } catch { 7 }",
            &mut engine,
        )
        .unwrap(),
        Value::test_int(7)
    );
}

#[derive(Clone)]
struct ShadowPrintf;
impl Command for ShadowPrintf {
    fn name(&self) -> &str {
        "printf"
    }
    fn description(&self) -> &str {
        "Shadow external"
    }
    fn signature(&self) -> Signature {
        Signature::build("printf").rest("args", SyntaxShape::Any, "args")
    }
    fn run(
        &self,
        _: &EngineState,
        _: &mut Stack,
        _: &Call,
        _: PipelineData,
    ) -> Result<PipelineData, nu_protocol::ShellError> {
        Ok(Value::test_string("internal").into_pipeline_data())
    }
}
#[test]
fn caret_forces_external_despite_visible_command_shadowing() {
    let mut engine = runtime::default_context();
    let delta = {
        let mut ws = StateWorkingSet::new(&engine);
        ws.add_decl(Box::new(ShadowPrintf));
        ws.render()
    };
    engine.merge_delta(delta).unwrap();
    assert_eq!(
        run("printf external", &mut engine).unwrap(),
        Value::test_string("internal")
    );
    assert_eq!(
        run("^printf external", &mut engine).unwrap(),
        Value::test_string("external")
    );
}

#[test]
fn cli_runs_real_commands_with_environment_and_reports_subprocess_failure() {
    let path = std::env::temp_dir().join(format!("direct-ir-calls-{}.nu", std::process::id()));
    std::fs::write(&path, "print -n 'hello'; echo ($env.PWD | path basename)").unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_new-nu-parser"))
        .args(["--run", "--no-print"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).starts_with("hellonew-nu-parser"));
    std::fs::write(&path, "^sh -c 'exit 7'").unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_new-nu-parser"))
        .args(["--run", "--no-print"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(!output.status.success());
    std::fs::remove_file(path).unwrap();
}

#[test]
fn unsupported_keywords_diagnose_and_runtime_signatures_check_argument_types() {
    assert_eq!(
        value("[1 2] | collect"),
        Value::test_list(vec![Value::test_int(1), Value::test_int(2)])
    );
    assert_eq!(
        value("[1 2] | collect {|rows| $rows | length}"),
        Value::test_int(2)
    );
    let engine = runtime::default_context();
    let compiler = compile("overlay new unsupported", &engine);
    let mut ws = StateWorkingSet::new(&engine);
    assert!(runtime::compile(&compiler, compiler.root.unwrap(), &mut ws).is_err());
    let mut engine = engine;
    let delta = {
        let mut ws = StateWorkingSet::new(&engine);
        ws.add_decl(Box::new(Args));
        ws.render()
    };
    engine.merge_delta(delta).unwrap();
    let mut compiler = Compiler::with_engine(&engine);
    let source = b"args --named wrong";
    compiler.add_file("invalid.nu", source);
    let (tokens, _) = lex(source, 0);
    compiler = Parser::new(compiler, tokens).parse();
    let mut resolver = Resolver::new(&compiler);
    resolver.resolve();
    compiler.merge_name_bindings(resolver.to_name_bindings());
    let mut checker = Typechecker::new(&compiler);
    checker.typecheck();
    assert!(!checker.errors.is_empty());
}
