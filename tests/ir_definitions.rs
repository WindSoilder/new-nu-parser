use new_nu_parser::{
    compiler::Compiler, lexer::lex, parser::Parser, resolver::Resolver, runtime,
    typechecker::Typechecker,
};

use nu_protocol::{
    PipelineData, Span, Value,
    engine::{EngineState, Stack},
};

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

fn registered_command_ir(source: &str, name: &str) -> nu_protocol::ir::IrBlock {
    let engine = runtime::default_context();
    let compiler = compile(source, &engine);
    let mut ws = nu_protocol::engine::StateWorkingSet::new(&engine);
    runtime::compile(&compiler, compiler.root.unwrap(), &mut ws).unwrap();
    let command = ws.get_decl(ws.find_decl(name.as_bytes()).expect("registered command"));
    ws.get_block(command.block_id().unwrap())
        .ir_block
        .as_ref()
        .unwrap()
        .clone()
}

#[test]
fn self_assignment_moves_only_one_transparent_read() {
    use nu_protocol::ir::Instruction;
    for source in [
        "def target [] { mut xs = []; for i in 1..3 { $xs = $xs ++ [$i] }; $xs }",
        "def target [] { mut xs = [1]; $xs = [0] ++ $xs; $xs }",
        "def target [] { mut n = 1; $n = $n + 2; $n }",
    ] {
        let ir = registered_command_ir(source, "target");
        assert!(
            ir.instructions
                .iter()
                .any(|instruction| matches!(instruction, Instruction::TakeVariable { .. })),
            "{source}"
        );
        new_nu_parser::ir_generator::builder::validate(&ir).unwrap();
    }
    for source in [
        "def target [] { mut xs = [1]; $xs = $xs ++ $xs; $xs }",
        "def target [] { mut xs = [1]; $xs = $xs ++ (echo $xs); $xs }",
        "def target [] { mut xs = [1]; alias read = echo $xs; $xs = $xs ++ (read); $xs }",
        "def target [] { mut xs = [1]; $xs = $xs ++ (if true { $xs } else { [] }); $xs }",
        "def target [] { mut xs: list<any> = [1]; $xs = [$xs {|| 3}]; $xs }",
        "def target [] { mut xs: list<any> = [[1]]; $xs.0 = $xs ++ [2]; $xs }",
    ] {
        let ir = registered_command_ir(source, "target");
        assert!(
            !ir.instructions
                .iter()
                .any(|instruction| matches!(instruction, Instruction::TakeVariable { .. })),
            "{source}"
        );
    }
}

#[test]
fn pure_callees_reuse_registers_and_keep_simultaneous_values() {
    let source = "def target [x: int] { ($x + 1) + ($x + 2) + ($x + 3) + ($x + 4) + ($x + 5) + ($x + 6) + ($x + 7) + ($x + 8) }; target 10";
    let ir = registered_command_ir(source, "target");
    assert_eq!(ir.register_count, 3);
    new_nu_parser::ir_generator::builder::validate(&ir).unwrap();
    assert_eq!(value(source), Value::test_int(116));
    assert_eq!(
        value("def f [x: int y: int] { ($x + $y) * (($x - $y) + ($x * $y)) }; f 9 4"),
        Value::test_int(533)
    );
}

#[test]
fn single_use_parameters_move_without_changing_ir_metadata() {
    use nu_protocol::ir::Instruction;
    for source in [
        "def target [x: int] { $x * 2 }",
        "def target [x: int = 4] { $x + 1 }",
        "def target [--count: int = 4] { $count + 1 }",
        "def target [...rest: int] { $rest | length }",
        "def target [x: list] { $x ++ [1] }",
    ] {
        let ir = registered_command_ir(source, "target");
        assert!(
            ir.instructions
                .iter()
                .any(|instruction| matches!(instruction, Instruction::TakeVariable { .. })),
            "{source}"
        );
        new_nu_parser::ir_generator::builder::validate(&ir).unwrap();
        assert_eq!(ir.instructions.len(), ir.spans.len());
        assert_eq!(ir.instructions.len(), ir.comments.len());
    }

    let engine = runtime::default_context();
    let compiler = compile("[1 2] | each {|x| $x + 1}", &engine);
    let mut ws = nu_protocol::engine::StateWorkingSet::new(&engine);
    runtime::compile(&compiler, compiler.root.unwrap(), &mut ws).unwrap();
    assert!((engine.num_blocks()..ws.num_blocks()).any(|index| {
        let block = ws.get_block(nu_protocol::BlockId::new(index));
        block.signature.name == "closure"
            && block
                .ir_block
                .as_ref()
                .unwrap()
                .instructions
                .iter()
                .any(|instruction| matches!(instruction, Instruction::TakeVariable { .. }))
    }));
}

#[test]
fn parameter_moves_exclude_repeated_deferred_and_origin_sensitive_reads() {
    use nu_protocol::ir::Instruction;
    for source in [
        "def target [x: int] { [$x $x] }",
        "def target [x: int] { for i in 1..2 { $x }; 0 }",
        "def target [x: int] { let later = {|| $x}; [$x (do $later)] }",
        "def target [x: int] { def inner [] { $x }; def through [] { inner }; [$x (through)] }",
        "def target [x: int] { alias read = echo $x; [(read) (read)] }",
        "def target [x: int] { alias read = echo $x; let later = {|| read}; [(read) (do $later)] }",
        "def target [x: int] { metadata $x }",
        "def target [x: int] { let copy = $x; scope variables }",
    ] {
        let ir = registered_command_ir(source, "target");
        assert!(
            !ir.instructions
                .iter()
                .any(|instruction| matches!(instruction, Instruction::TakeVariable { .. })),
            "{source}"
        );
    }
}

#[test]
fn parameter_moves_keep_top_level_values_and_shared_arguments() {
    let engine = runtime::default_context();
    let compiler = compile("let x = 3; $x", &engine);
    let mut ws = nu_protocol::engine::StateWorkingSet::new(&engine);
    let root = runtime::compile(&compiler, compiler.root.unwrap(), &mut ws).unwrap();
    assert!(
        !ws.get_block(root)
            .ir_block
            .as_ref()
            .unwrap()
            .instructions
            .iter()
            .any(|instruction| matches!(
                instruction,
                nu_protocol::ir::Instruction::TakeVariable { .. }
            ))
    );
    assert_eq!(
        value("let x = [1 2]; def add [xs: list] { $xs ++ [3] }; [(add $x) $x]"),
        Value::test_list(vec![
            Value::test_list(vec![
                Value::test_int(1),
                Value::test_int(2),
                Value::test_int(3)
            ]),
            Value::test_list(vec![Value::test_int(1), Value::test_int(2)]),
        ])
    );
    assert_eq!(
        value("let x = 3; def twice [x: int] { $x * 2 }; [(twice $x) $x]"),
        Value::test_list(vec![Value::test_int(6), Value::test_int(3)])
    );
}

#[test]
fn sourced_code_keeps_parameters_available_after_a_direct_read() {
    let dir = std::env::temp_dir().join(format!("new-nu-parameter-source-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("read.nu"), "$x").unwrap();
    let file = dir.join("main.nu");
    let source = "def target [x: int] { let copy = $x; source read.nu }; target 3";
    let mut engine = runtime::default_context();
    let mut compiler = Compiler::with_engine(&engine);
    compiler.add_file(&file.to_string_lossy(), source.as_bytes());
    let (tokens, error) = lex(source.as_bytes(), 0);
    assert!(error.is_ok());
    compiler = Parser::new(compiler, tokens).parse();
    compiler = new_nu_parser::modules::prepare_with_engine(compiler, &[], &dir, &engine);
    assert!(compiler.errors.is_empty(), "{:?}", compiler.errors);
    let mut resolver = Resolver::new(&compiler);
    resolver.resolve();
    compiler.merge_name_bindings(resolver.to_name_bindings());
    assert!(compiler.errors.is_empty(), "{:?}", compiler.errors);
    let mut checker = Typechecker::new(&compiler);
    checker.typecheck();
    compiler.merge_types(checker.to_types());
    assert!(compiler.errors.is_empty(), "{:?}", compiler.errors);
    let mut ws = nu_protocol::engine::StateWorkingSet::new(&engine);
    let root = runtime::compile(&compiler, compiler.root.unwrap(), &mut ws).unwrap();
    let target = ws
        .get_decl(ws.find_decl(b"target").unwrap())
        .block_id()
        .unwrap();
    assert!(
        !ws.get_block(target)
            .ir_block
            .as_ref()
            .unwrap()
            .instructions
            .iter()
            .any(|instruction| matches!(
                instruction,
                nu_protocol::ir::Instruction::TakeVariable { .. }
            ))
    );
    engine.merge_delta(ws.render()).unwrap();
    let result =
        runtime::evaluate_block(&engine, &mut Stack::new(), root, PipelineData::empty()).unwrap();
    assert_eq!(
        result.body.into_value(Span::unknown()).unwrap(),
        Value::test_int(3)
    );
    nu_protocol::process::check_exit_status_future(result.exit).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn custom_commands_forward_recursion_and_return_boundaries() {
    assert_eq!(
        value("def add [x: int y: int] { $x + $y }; add 2 3"),
        Value::test_int(5)
    );
    assert_eq!(
        value("forward 4; def forward [x: int] { $x + 1 }; forward 7"),
        Value::test_int(8)
    );
    assert_eq!(
        value(
            "def fact [n: int]: nothing -> int { if $n <= 1 { return 1 }; $n * (fact ($n - 1)) }; fact 5"
        ),
        Value::test_int(120)
    );
    assert_eq!(
        value("def first [] { return 3 }; first; 9"),
        Value::test_int(9)
    );
    assert_eq!(
        value(
            "def even [n: int]: nothing -> bool { if $n == 0 { true } else { odd ($n - 1) } }; def odd [n: int]: nothing -> bool { if $n == 0 { false } else { even ($n - 1) } }; even 6"
        ),
        Value::test_bool(true)
    );
}

#[test]
fn positional_defaults_flags_rest_and_input() {
    assert_eq!(
        value(
            "def values [x: int = 4 --count(-c): int = 2 --quiet(-q) ...rest: int] { [$x $count $quiet $rest] }; values -c 3 -q 8 9 10"
        ),
        Value::test_list(vec![
            Value::test_int(8),
            Value::test_int(3),
            Value::test_bool(true),
            Value::test_list(vec![Value::test_int(9), Value::test_int(10)])
        ])
    );
    assert_eq!(
        value("def values [x = 4 --count = 2 --quiet] { [$x $count $quiet] }; values"),
        Value::test_list(vec![
            Value::test_int(4),
            Value::test_int(2),
            Value::test_bool(false)
        ])
    );
    assert_eq!(
        value("def sum [x: int] { $in + $x }; 4 | sum 3"),
        Value::test_int(7)
    );
    assert_eq!(
        value("def sum [...rest: int] { $rest | math sum }; sum ...[1 2 3]"),
        Value::test_int(6)
    );
}

#[test]
fn closures_capture_and_work_with_runtime_do_and_each() {
    assert_eq!(
        value("let x = 4; let f = {|y| $x + $y}; do $f 3"),
        Value::test_int(7)
    );
    assert_eq!(
        value("let x = 4; [1 2] | each {|y| $x + $y}"),
        Value::test_list(vec![Value::test_int(5), Value::test_int(6)])
    );
    assert_eq!(
        value("let x = 4; let outer = {|| {|y| $x + $y}}; let inner = do $outer; do $inner 5"),
        Value::test_int(9)
    );
    assert_eq!(
        value("let x = 4; def helper [] { $x }; def caller [] { helper }; caller"),
        Value::test_int(4)
    );
    assert_eq!(
        value("let x = 4; def helper [] { $x }; let f = {|| helper}; do $f"),
        Value::test_int(4)
    );
}

#[test]
fn aliases_nested_prefix_order_externals_and_known_externs() {
    assert_eq!(
        value("alias first = echo 1; alias second = first 2; second 3"),
        Value::test_list(vec![
            Value::test_int(1),
            Value::test_int(2),
            Value::test_int(3)
        ])
    );
    assert_eq!(
        value("alias p = ^printf '%s'; p 4"),
        Value::test_string("4")
    );
    assert_eq!(
        value("extern printf [format: string ...args: any]; printf '%s' 5"),
        Value::test_string("5")
    );
    assert_eq!(
        value("def echo [x: int] { $x + 1 }; echo 4"),
        Value::test_int(5)
    );
}

#[test]
fn environment_and_nested_shadowing() {
    assert_eq!(
        value("def --env change [] { $env.TASK6_ENV = 5 }; change; $env.TASK6_ENV"),
        Value::test_int(5)
    );
    assert_eq!(
        value(
            "def local [] { 1 }; let f = {|| def local [] { 2 }; local}; [(local) (do $f) (local)]"
        ),
        Value::test_list(vec![
            Value::test_int(1),
            Value::test_int(2),
            Value::test_int(1)
        ])
    );
    assert_eq!(
        value("let x = 1; let f = {|| let x = 2; let g = {|| $x}; do $g}; do $f"),
        Value::test_int(2)
    );
}

fn diagnostics(source: &str) -> Vec<new_nu_parser::errors::SourceError> {
    let engine = runtime::default_context();
    let mut compiler = Compiler::with_engine(&engine);
    compiler.add_file("invalid-definitions.nu", source.as_bytes());
    let (tokens, _) = lex(source.as_bytes(), 0);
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
    if compiler.errors.is_empty() {
        let mut ws = nu_protocol::engine::StateWorkingSet::new(&engine);
        if let Err(errors) = runtime::compile(&compiler, compiler.root.unwrap(), &mut ws) {
            return errors;
        }
    }
    compiler.errors
}

#[test]
fn invalid_definitions_report_diagnostics() {
    for source in [
        "def bad [x: int = 'wrong'] { $x }; bad",
        "def bad [--flag: int = 'wrong'] { $flag }; bad",
        "def bad []: nothing -> int { 'wrong' }; bad",
        "def bad []: nothing -> int { return 'wrong' }; bad",
        "def same [] { 1 }; def same [] { 2 }; same",
        "alias a = b; alias b = a; a",
        "alias a = b; alias b = a",
        "mut x = 1; let f = { $x }; do $f",
        "let x = 4; def bad [y = $x] { $y }; bad",
        "@unknown 'metadata'\ndef bad [] { 1 }; bad",
    ] {
        assert!(
            !diagnostics(source).is_empty(),
            "expected diagnostic: {source}"
        );
    }
}

#[test]
fn generic_identity_and_lexical_alias_bindings() {
    assert_eq!(
        value("def identity<T> [x: T]: nothing -> T { $x }; identity 5"),
        Value::test_int(5)
    );
    assert_eq!(
        value("let x = 1; alias a = echo $x; let f = {|| let x = 2; a}; do $f"),
        Value::test_int(1)
    );
    assert_eq!(
        value("def target [] { 1 }; alias a = target; let f = {|| def target [] { 2 }; a}; do $f"),
        Value::test_int(1)
    );
    assert_eq!(
        value("let f = {|x| {|y| $x + $y}}; let g = do $f 3; do $g 4"),
        Value::test_int(7)
    );
    assert_eq!(
        value("let x = 4; let f = { $x }; let g = { do $f }; do $g"),
        Value::test_int(4)
    );
}

#[test]
fn signatures_attributes_completions_and_executable_envelopes() {
    let mut engine = runtime::default_context();
    let source = "def choices [] { [1 2] }\n@example 'works' { greet 'Bob' } --result 'Hi Bob'\n@deprecated 'Use newer'\n@category examples\n@search-terms one two\n@complete choices\ndef greet [name: string@choices --count: int@choices = 2] { $\"Hi ($name)\" }; greet Bob";
    let compiler = compile(source, &engine);
    let mut ws = nu_protocol::engine::StateWorkingSet::new(&engine);
    let root = runtime::compile(&compiler, compiler.root.unwrap(), &mut ws).unwrap();
    engine.merge_delta(ws.render()).unwrap();
    let id = engine.find_decl(b"greet", &[]).unwrap();
    let command = engine.get_decl(id);
    let signature = command.signature();
    assert_eq!(
        signature.category,
        nu_protocol::Category::Custom("examples".into())
    );
    assert_eq!(signature.search_terms, vec!["one", "two"]);
    assert!(signature.complete.is_some());
    assert!(signature.required_positional[0].completion.is_some());
    assert!(
        signature
            .get_long_flag("count")
            .unwrap()
            .completion
            .is_some()
    );
    assert_eq!(
        signature.get_long_flag("count").unwrap().default_value,
        Some(Value::test_int(2))
    );
    assert_eq!(command.attributes()[0].0, "deprecated");
    assert_eq!(command.examples()[0].example, "greet 'Bob'");
    assert_eq!(
        command.examples()[0].result,
        Some(Value::test_string("Hi Bob"))
    );
    let block = engine.get_block(command.block_id().unwrap());
    assert!(block.pipelines.is_empty());
    assert!(block.ir_block.is_some());
    assert_eq!(
        engine
            .get_var(block.signature.required_positional[0].var_id.unwrap())
            .name
            .as_deref(),
        Some(b"$name".as_slice())
    );
    assert!(engine.get_block(root).scope_bindings.is_some());
    assert_eq!(
        runtime::evaluate_block(
            &engine,
            &mut Stack::new().collect_value(),
            root,
            PipelineData::empty()
        )
        .unwrap()
        .body
        .into_value(Span::unknown())
        .unwrap(),
        Value::test_string("Hi Bob")
    );
}

#[test]
fn native_annotations_preserve_runtime_types_and_argument_shapes() {
    use nu_protocol::{SyntaxShape as Shape, Type};
    let mut engine = runtime::default_context();
    let source = "type Location = path; def shapes [p: path d: directory g: glob cp: cell-path dt: datetime du: duration fs: filesize bytes: binary alias: Location paths: list<path>] { null }";
    let compiler = compile(source, &engine);
    let mut working_set = nu_protocol::engine::StateWorkingSet::new(&engine);
    runtime::compile(&compiler, compiler.root.unwrap(), &mut working_set).unwrap();
    engine.merge_delta(working_set.render()).unwrap();
    let signature = engine
        .get_decl(engine.find_decl(b"shapes", &[]).unwrap())
        .signature();
    let shapes = [
        Shape::Filepath,
        Shape::Directory,
        Shape::GlobPattern,
        Shape::CellPath,
        Shape::DateTime,
        Shape::Duration,
        Shape::Filesize,
        Shape::Binary,
        Shape::Filepath,
        Shape::List(Box::new(Shape::Filepath)),
    ];
    let types = [
        Type::String,
        Type::String,
        Type::Glob,
        Type::CellPath,
        Type::Date,
        Type::Duration,
        Type::Filesize,
        Type::Binary,
        Type::String,
        Type::List(Box::new(Type::String)),
    ];
    for ((param, shape), ty) in signature.required_positional.iter().zip(shapes).zip(types) {
        assert_eq!(param.shape, shape, "{}", param.name);
        assert_eq!(
            engine.get_var(param.var_id.unwrap()).ty,
            ty,
            "{}",
            param.name
        );
    }
}

#[test]
fn nested_declarations_do_not_leak_into_engine_global_scope() {
    let engine = runtime::default_context();
    let compiler = compile(
        "def outer [] { def hidden [] { 2 }; hidden }; outer",
        &engine,
    );
    let mut ws = nu_protocol::engine::StateWorkingSet::new(&engine);
    let root = runtime::compile(&compiler, compiler.root.unwrap(), &mut ws).unwrap();
    assert!(ws.find_decl(b"hidden").is_none());
    let outer = ws
        .get_decl(ws.find_decl(b"outer").unwrap())
        .block_id()
        .unwrap();
    assert!(
        ws.get_block(outer)
            .scope_bindings
            .as_ref()
            .unwrap()
            .decls
            .contains_key(b"hidden".as_slice())
    );
    assert!(ws.get_block(root).ir_block.is_some());
}

#[test]
fn wrapped_arguments_closure_defaults_scoped_variables_and_cli() {
    assert_eq!(
        value("def --wrapped args [...rest] { $rest }; args --foo value -xyz"),
        Value::test_list(vec![
            Value::test_string("--foo"),
            Value::test_string("value"),
            Value::test_string("-xyz")
        ])
    );
    assert_eq!(
        value("let f = {|x: int = 3| $x}; do $f"),
        Value::test_int(3)
    );
    assert_eq!(
        value("def outer [] { return (do { return 3 }) }; outer; 8"),
        Value::test_int(8)
    );
    let path =
        std::env::temp_dir().join(format!("direct-ir-definitions-{}.nu", std::process::id()));
    std::fs::write(
        &path,
        "def hello [name: string = 'world'] { $\"Hello ($name)\" }; hello",
    )
    .unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_new-nu-parser"))
        .args(["--run", "--no-print"])
        .arg(&path)
        .output()
        .unwrap();
    std::fs::remove_file(path).unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "Hello world"
    );
}

#[test]
fn declared_externals_remain_executable_in_later_compilations() {
    let mut engine = runtime::default_context();
    assert_eq!(
        run(
            "extern printf [format: string ...args: any]; printf '%s' 5",
            &mut engine
        )
        .unwrap(),
        Value::test_string("5")
    );
    assert_eq!(
        run("printf '%s' 6", &mut engine).unwrap(),
        Value::test_string("6")
    );
}

#[test]
fn alias_prefixes_contribute_input_and_transitive_capture_dependencies() {
    assert_eq!(value("alias a = echo $in; 4 | a"), Value::test_int(4));
    assert_eq!(
        value("let x = 4; alias a = echo $x; let f = { a }; do $f"),
        Value::test_int(4)
    );
    assert_eq!(
        value("let x = 4; alias a = echo {|y| $x + $y}; let f = { a }; let g = do $f; do $g 3"),
        Value::test_int(7)
    );
}

#[test]
fn capture_dependencies_propagate_through_recursive_commands_and_alias_arguments() {
    assert_eq!(
        value("def outer [x: int] { def inner [] { $x }; inner }; outer 9"),
        Value::test_int(9)
    );
    assert_eq!(
        value(
            "let x = 17; def first [n: int]: nothing -> int { second $n }; def second [n: int]: nothing -> int { if $n == 0 { $x } else { first ($n - 1) } }; first 3"
        ),
        Value::test_int(17)
    );
    assert_eq!(
        value(
            "let x = 7; def read [] { $x }; alias a = echo (read); alias b = a; let f = {|| b}; do $f"
        ),
        Value::test_int(7)
    );
    assert_eq!(
        value(
            "let x = 4; alias a = echo {|y| $x + $y}; alias b = a; alias c = b; let f = {|| c}; let g = do $f; do $g 3"
        ),
        Value::test_int(7)
    );
}

#[test]
fn compilation_analysis_is_fresh_for_each_submission() {
    let mut engine = runtime::default_context();
    assert_eq!(
        run("def first [] { 1 }; first", &mut engine).unwrap(),
        Value::test_int(1)
    );
    assert_eq!(
        run("def second [] { $in + $in }; 4 | second", &mut engine).unwrap(),
        Value::test_int(8)
    );
    assert_eq!(
        run("def third [] { first }; third", &mut engine).unwrap(),
        Value::test_int(1)
    );

    let mut host = new_nu_parser::repl::ReplHost::new().unwrap();
    host.submit("def first [] { 1 }").unwrap();
    host.submit("def second [] { $in + $in }; $env.INPUT_RESULT = (4 | second)")
        .unwrap();
    assert_eq!(
        host.stack()
            .get_env_var(host.engine(), "INPUT_RESULT")
            .unwrap()
            .as_int()
            .unwrap(),
        8
    );
    host.submit("$env.INPUT_RESULT = (first)").unwrap();
    assert_eq!(
        host.stack()
            .get_env_var(host.engine(), "INPUT_RESULT")
            .unwrap()
            .as_int()
            .unwrap(),
        1
    );
}

#[test]
fn inlined_blocks_carry_local_command_scope_regions() {
    let engine = runtime::default_context();
    let compiler = compile(
        "if true { def inside [] { 4 }; inside } else { 0 }",
        &engine,
    );
    let mut ws = nu_protocol::engine::StateWorkingSet::new(&engine);
    let root = runtime::compile(&compiler, compiler.root.unwrap(), &mut ws).unwrap();
    assert!(ws.find_decl(b"inside").is_none());
    assert!(
        ws.get_block(root)
            .ir_block
            .as_ref()
            .unwrap()
            .scope_regions
            .iter()
            .any(|region| region.bindings.decls.contains_key(b"inside".as_slice()))
    );
}
