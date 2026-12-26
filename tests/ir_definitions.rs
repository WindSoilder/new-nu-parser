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
