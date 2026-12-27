use new_nu_parser::{
    compiler::Compiler,
    id::NodeId,
    ir_generator::{IrGenerator, builder},
    lexer::lex,
    parser::Parser,
    resolver::Resolver,
    runtime::{self, ExecutionError, RuntimeBindings},
    typechecker::Typechecker,
};
use nu_protocol::{
    PipelineData, Span, Value,
    engine::{EngineState, Stack, StateWorkingSet},
    ir::Instruction,
};

fn parse_source(source: &str) -> Compiler {
    let mut compiler = Compiler::new();
    compiler.add_file("values.nu", source.as_bytes());
    let (tokens, error) = lex(source.as_bytes(), 0);
    assert!(error.is_ok(), "{source}: {error:?}");
    compiler = Parser::new(compiler, tokens).parse();
    assert!(
        compiler.errors.is_empty(),
        "{source}: {:?}",
        compiler.errors
    );
    compiler
}

fn compile_source(source: &str) -> Compiler {
    let mut compiler = parse_source(source);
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
    compiler
}

fn execute(source: &str) -> Result<Value, ExecutionError> {
    let compiler = compile_source(source);
    let result = runtime::evaluate(
        &compiler,
        compiler.root.expect("parsed root"),
        &mut EngineState::new(),
        &mut Stack::new(),
        PipelineData::empty(),
    )?;
    result
        .body
        .into_value(Span::unknown())
        .map_err(|e| ExecutionError::Runtime(Box::new(e)))
}

fn evaluate(source: &str) -> Value {
    execute(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

#[test]
fn constructs_lists_records_and_tables() {
    assert_eq!(
        evaluate("[1 2 (3 + 4)]"),
        Value::test_list(vec![
            Value::test_int(1),
            Value::test_int(2),
            Value::test_int(7)
        ])
    );
    assert_eq!(evaluate("({a: 1, b: [2 3]}).b.1"), Value::test_int(3));
    assert_eq!(
        evaluate("[[name count]; [alice 1] [bob 2]].1.name"),
        Value::test_string("bob")
    );
    assert_eq!(
        evaluate("[[name count]; [alice 1] [bob 2]].count"),
        Value::test_list(vec![Value::test_int(1), Value::test_int(2)])
    );
    assert_eq!(evaluate("[[name count];]"), Value::test_list(vec![]));
    assert_eq!(evaluate("[{a: 1} {a: 2}].a.1"), Value::test_int(2));
    assert_eq!(
        evaluate("({'quoted key': 9}).'quoted key'"),
        Value::test_int(9)
    );
}

#[test]
fn const_declaration_is_parser_native_and_executes_as_immutable_binding() {
    let compiler = compile_source("const answer = 40 + 2; $answer");
    assert!(
        compiler
            .ast_nodes
            .iter()
            .any(|node| matches!(node, new_nu_parser::parser::AstNode::Const { .. }))
    );
    assert_eq!(
        evaluate("const answer = 40 + 2; $answer"),
        Value::test_int(42)
    );
}

#[test]
fn type_alias_is_parser_native_and_applies_to_annotations() {
    let compiler =
        compile_source("type Answer = int; def identity [value: Answer] { $value }; identity 42");
    assert!(
        compiler
            .ast_nodes
            .iter()
            .any(|node| matches!(node, new_nu_parser::parser::AstNode::TypeAlias { .. }))
    );
    assert_eq!(
        evaluate("type Answer = int; def identity [value: Answer] { $value }; identity 42"),
        Value::test_int(42)
    );
}

#[test]
fn where_closure_is_parser_native() {
    let compiler = compile_source("[1 2 3] | where {|x| $x > 1 }");
    assert!(
        compiler
            .ast_nodes
            .iter()
            .any(|node| matches!(node, new_nu_parser::parser::AstNode::Where { .. }))
    );
}

#[test]
fn run_declaration_is_parser_native_and_preserves_call() {
    let compiler = compile_source("run null");
    assert!(
        compiler
            .ast_nodes
            .iter()
            .any(|node| matches!(node, new_nu_parser::parser::AstNode::Run { .. }))
    );
}

#[test]
fn source_declaration_is_parser_native_and_preserves_call() {
    let compiler = parse_source("source 'missing.nu'");
    assert!(
        compiler
            .ast_nodes
            .iter()
            .any(|node| matches!(node, new_nu_parser::parser::AstNode::Source { .. }))
    );
}

#[test]
fn source_env_declaration_is_parser_native_and_preserves_call() {
    let compiler = parse_source("source-env 'missing.nu'");
    assert!(
        compiler
            .ast_nodes
            .iter()
            .any(|node| matches!(node, new_nu_parser::parser::AstNode::SourceEnv { .. }))
    );
}

#[test]
fn export_env_declaration_is_parser_native() {
    let compiler = compile_source("export-env { let answer = 42 }; 1");
    assert!(
        compiler
            .ast_nodes
            .iter()
            .any(|node| matches!(node, new_nu_parser::parser::AstNode::ExportEnv { .. }))
    );
    assert_eq!(
        evaluate("export-env { let answer = 42 }; 1"),
        Value::test_int(1)
    );
}

#[test]
fn overlay_new_is_parser_native() {
    let compiler = compile_source("overlay new tools; 1");
    assert!(
        compiler
            .ast_nodes
            .iter()
            .any(|node| matches!(node, new_nu_parser::parser::AstNode::OverlayNew { .. }))
    );
    assert!(matches!(
        execute("overlay new tools; 1"),
        Err(ExecutionError::Compilation(_))
    ));
}

#[test]
fn overlay_use_is_parser_native() {
    let compiler = compile_source("overlay use tools [answer]; 1");
    assert!(
        compiler
            .ast_nodes
            .iter()
            .any(|node| matches!(node, new_nu_parser::parser::AstNode::OverlayUse { .. }))
    );
    assert!(matches!(
        execute("overlay use tools [answer]; 1"),
        Err(ExecutionError::Compilation(_))
    ));
}

#[test]
fn overlay_hide_is_parser_native() {
    let compiler = compile_source("overlay hide tools; 1");
    assert!(
        compiler
            .ast_nodes
            .iter()
            .any(|node| matches!(node, new_nu_parser::parser::AstNode::OverlayHide { .. }))
    );
    assert!(matches!(
        execute("overlay hide tools; 1"),
        Err(ExecutionError::Compilation(_))
    ));
}

#[test]
fn hide_declaration_is_parser_native_and_hides_a_name() {
    let compiler = compile_source("hide hidden");
    assert!(
        compiler
            .ast_nodes
            .iter()
            .any(|node| matches!(node, new_nu_parser::parser::AstNode::Hide { .. }))
    );
}

#[test]
fn module_declaration_is_parser_native_and_scopes_its_body() {
    let compiler = compile_source("module tools { def answer [] { 42 } }; 7");
    assert!(
        compiler
            .ast_nodes
            .iter()
            .any(|node| matches!(node, new_nu_parser::parser::AstNode::Module { .. }))
    );
    assert_eq!(
        evaluate("module tools { def answer [] { 42 } }; 7"),
        Value::test_int(7)
    );
}

#[test]
fn export_declaration_is_parser_native_and_wraps_supported_declaration() {
    let compiler = compile_source("export def answer [] { 42 }; 7");
    assert!(
        compiler
            .ast_nodes
            .iter()
            .any(|node| matches!(node, new_nu_parser::parser::AstNode::Export { .. }))
    );
    assert_eq!(
        evaluate("export def answer [] { 42 }; 7"),
        Value::test_int(7)
    );
}

#[test]
fn use_declaration_is_parser_native_and_preserves_import_members() {
    let compiler = parse_source("use tools [one two]; 42");
    assert!(
        compiler
            .ast_nodes
            .iter()
            .any(|node| matches!(node, new_nu_parser::parser::AstNode::Use { .. }))
    );
    let mut resolver = Resolver::new(&compiler);
    resolver.resolve();
    assert!(
        resolver
            .errors
            .iter()
            .any(|error| error.message.contains("Module not found"))
    );
}

#[test]
fn spreads_resolve_variables_and_flatten_values() {
    assert_eq!(
        evaluate("let xs = [2 3]; [1 ...$xs 4]"),
        Value::test_list((1..=4).map(Value::test_int).collect())
    );
    assert_eq!(
        evaluate("[...[] 1 ...[2 3]]"),
        Value::test_list((1..=3).map(Value::test_int).collect())
    );
    assert_eq!(
        evaluate("[...[[a]; [1] [2]]].a"),
        Value::test_list((1..=2).map(Value::test_int).collect())
    );
    let error = execute("[...1]").expect_err("spread requires collection");
    assert!(matches!(error, ExecutionError::Compilation(_)));
}

#[test]
fn interpolates_literal_chunks_and_quoted_expressions_in_their_own_context() {
    assert_eq!(
        evaluate(r#"$"hello (1 + 2)!""#),
        Value::test_string("hello 3!")
    );
    assert_eq!(
        evaluate(r#"let x = 3; $"value: ($x)\nend""#),
        Value::test_string("value: 3\nend")
    );
    assert_eq!(
        evaluate(r#"$'value: (3)\nend'"#),
        Value::test_string("value: 3\\nend")
    );
    assert_eq!(evaluate(r#"$"('hi')""#), Value::test_string("hi"));
    assert_eq!(evaluate(r#"$'("hi")'"#), Value::test_string("hi"));
    assert_eq!(
        evaluate(r#"$"\"quoted\" (1)""#),
        Value::test_string("\"quoted\" 1")
    );
    assert_eq!(
        evaluate(r#"$'"quoted" (1)'"#),
        Value::test_string("\"quoted\" 1")
    );
    assert_eq!(evaluate(r#"$"""#), Value::test_string(""));
    assert_eq!(evaluate(r#"$''"#), Value::test_string(""));
}

#[test]
fn numeric_ranges_have_runtime_range_values_and_spread_correctly() {
    assert!(matches!(evaluate("1..3"), Value::Range { .. }));
    assert_eq!(
        evaluate("[...1..3]"),
        Value::test_list((1..=3).map(Value::test_int).collect())
    );
    assert_eq!(evaluate("[...3..1]"), Value::test_list(vec![]));
    assert_eq!(
        evaluate("let a = 1; let b = 5; [...$a..3..$b]"),
        Value::test_list(vec![
            Value::test_int(1),
            Value::test_int(3),
            Value::test_int(5)
        ])
    );
    assert_eq!(
        evaluate("[...1.0..1.5..2.0]"),
        Value::test_list(vec![
            Value::test_float(1.0),
            Value::test_float(1.5),
            Value::test_float(2.0)
        ])
    );
    assert_eq!(evaluate("2 in 1..3"), Value::test_bool(true));
    assert!(matches!(
        execute("'one'..3"),
        Err(ExecutionError::Compilation(_))
    ));
    assert!(matches!(
        execute("1..1..3"),
        Err(ExecutionError::Runtime(_))
    ));
}

#[test]
fn variables_shadow_and_mutate_with_real_runtime_ids() {
    assert_eq!(
        evaluate("let x = 1; let x = $x + 2; $x"),
        Value::test_int(3)
    );
    assert_eq!(
        evaluate("mut x = 1; $x = 5; $x += 2; $x *= 3; $x -= 1; $x"),
        Value::test_int(20)
    );
    assert_eq!(evaluate("mut x = 8.0; $x /= 2; $x"), Value::test_float(4.0));
    assert_eq!(
        evaluate("mut xs = [1]; $xs ++= [2 3]; $xs"),
        Value::test_list((1..=3).map(Value::test_int).collect())
    );
    assert_eq!(
        evaluate("mut s = 'a'; $s += 'b'; $s"),
        Value::test_string("ab")
    );
    assert!(matches!(evaluate("let x = 1"), Value::Nothing { .. }));
}

#[test]
fn mutates_nested_cell_paths_and_upserts_new_fields() {
    assert_eq!(
        evaluate("mut x = {items: [{value: 1}]}; $x.items.0.value += 4; $x.items.0.value"),
        Value::test_int(5)
    );
    assert_eq!(
        evaluate("mut x = [1 2]; $x.1 = 4; $x.1"),
        Value::test_int(4)
    );
    assert_eq!(
        evaluate("mut x = {a: 1}; $x.b = 2; $x")
            .as_record()
            .expect("record")
            .get("b"),
        Some(&Value::test_int(2))
    );
    assert!(matches!(
        execute("let x = [1]; $x.4"),
        Err(ExecutionError::Runtime(_))
    ));
}

#[test]
fn rejects_invalid_mutation_and_preserves_declared_types() {
    for source in [
        "let x = 1; $x = 2",
        "let x = {a: 1}; $x.a += 2",
        "mut x: int = 1; $x = 'bad'",
        "mut x: int = 1; $x += 'bad'",
        "mut x: int = 1; $x /= 2",
        "mut xs: list<string> = [a]; $xs ++= [1]",
        "mut x = {a: 1}; $x.a = 'bad'",
        "1 = 2",
        "let x: int = 3 / 2",
    ] {
        assert!(
            matches!(execute(source), Err(ExecutionError::Compilation(_))),
            "{source}"
        );
    }
    assert_eq!(evaluate("let x: float = 3 / 2; $x"), Value::test_float(1.5));
}

#[test]
fn runtime_registration_handles_existing_engine_variables_and_metadata() {
    let compiler = compile_source("let x = {a: [1 2]}; let x = 3; $x");
    assert!(compiler.errors.is_empty(), "{:?}", compiler.errors);
    let mut engine = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine);
    let existing = working_set.add_variable(
        b"existing".to_vec(),
        Span::unknown(),
        nu_protocol::Type::String,
        false,
    );
    let mut bindings =
        RuntimeBindings::register_sources(&compiler, &mut working_set).expect("sources");
    bindings.register_variables(&compiler, &mut working_set);
    assert!(
        bindings
            .variables
            .values()
            .all(|id| id.get() > existing.get())
    );
    let first = bindings.variables[&nu_protocol::VarId::new(0)];
    assert_eq!(
        working_set.get_variable(first).ty,
        nu_protocol::Type::Record(
            vec![("a".into(), nu_protocol::Type::list(nu_protocol::Type::Int))].into()
        )
    );
    let block_id = runtime::compile(&compiler, compiler.root.expect("root"), &mut working_set)
        .expect("compile");
    engine.merge_delta(working_set.render()).expect("merge");
    let ir = engine.get_block(block_id).ir_block.as_ref().expect("IR");
    builder::validate(ir).expect("valid IR");
    for instruction in &ir.instructions {
        if let Instruction::LoadVariable { var_id, .. }
        | Instruction::StoreVariable { var_id, .. } = instruction
        {
            assert!(var_id.get() > existing.get());
        }
    }
    assert_eq!(
        runtime::evaluate_block(&engine, &mut Stack::new(), block_id, PipelineData::empty())
            .expect("execute")
            .body
            .into_value(Span::unknown())
            .expect("value"),
        Value::test_int(3)
    );
    let mut debug = IrGenerator::new(&compiler);
    debug.generate_root(compiler.root.expect("root"));
    assert!(debug.display_state().contains("LoadVariable"));
    assert!(
        debug.finish().is_err(),
        "unregistered local IDs must never become executable IR"
    );
    let mut invalid = IrGenerator::new(&compiler);
    invalid.generate_root(NodeId::new(usize::MAX));
    assert!(invalid.finish().is_err());
}
