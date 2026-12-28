use new_nu_parser::{
    compiler::Compiler,
    completions::{CompletionRequest, CompletionSession, analyze, complete_with_diagnostics},
    errors::InputCompleteness,
    lexer::lex,
    parser::{AstNode, Parser},
    repl::{ReplHost, SubmissionOutcome},
    resolver::Resolver,
    runtime,
    typechecker::Typechecker,
};
use nu_protocol::{
    PipelineData, ShellError, Span, Value,
    engine::{EngineState, Stack, StateWorkingSet},
    ir::Instruction,
};

fn compile(source: &str, engine: &EngineState) -> Compiler {
    let mut compiler = Compiler::with_engine(engine);
    let offset = compiler.span_offset();
    compiler.add_file("pipeline-keywords.nu", source.as_bytes());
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

fn evaluate(source: &str) -> Result<Value, ShellError> {
    let mut engine = runtime::default_context();
    let compiler = compile(source, &engine);
    assert!(
        compiler.errors.is_empty(),
        "{source}: {:?}",
        compiler.errors
    );
    let mut working_set = StateWorkingSet::new(&engine);
    let block = runtime::compile(&compiler, compiler.root.unwrap(), &mut working_set)
        .unwrap_or_else(|errors| panic!("{source}: {errors:?}"));
    engine.merge_delta(working_set.render()).unwrap();
    let result = runtime::evaluate_block(&engine, &mut Stack::new(), block, PipelineData::empty())?;
    let value = result.body.into_value(Span::unknown())?;
    nu_protocol::process::check_exit_status_future(result.exit)?;
    Ok(value)
}

fn value(source: &str) -> Value {
    evaluate(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

#[test]
fn pipeline_keywords_have_dedicated_syntax_and_direct_ir() {
    let engine = runtime::default_context();
    let compiler = compile("1..3 | collect {|xs| $xs} | where $it > 1", &engine);
    assert!(compiler.errors.is_empty(), "{:?}", compiler.errors);
    assert!(
        compiler
            .ast_nodes
            .iter()
            .any(|node| matches!(node, AstNode::Collect { .. }))
    );
    assert!(
        compiler
            .ast_nodes
            .iter()
            .any(|node| matches!(node, AstNode::Where { .. }))
    );
    assert!(
        compiler
            .ast_nodes
            .iter()
            .any(|node| matches!(node, AstNode::RowCondition { .. }))
    );
    let mut working_set = StateWorkingSet::new(&engine);
    let block = runtime::compile(&compiler, compiler.root.unwrap(), &mut working_set).unwrap();
    let ir = working_set.get_block(block).ir_block.as_ref().unwrap();
    assert!(
        ir.instructions
            .iter()
            .any(|instruction| matches!(instruction, Instruction::CheckedCollect { .. }))
    );
    let calls: Vec<_> = ir
        .instructions
        .iter()
        .filter_map(|instruction| match instruction {
            Instruction::Call { decl_id, .. } => Some(working_set.get_decl(*decl_id).name()),
            _ => None,
        })
        .collect();
    assert_eq!(calls, ["do", "where"]);
}

#[test]
fn collect_materializes_input_and_calls_its_closure_once() {
    assert_eq!(
        value("1..3 | collect"),
        Value::test_list(vec![
            Value::test_int(1),
            Value::test_int(2),
            Value::test_int(3)
        ])
    );
    assert_eq!(value("1..3 | collect {|xs| $xs.1}"), Value::test_int(2));
    assert_eq!(
        value("1..3 | collect { $in | math sum }"),
        Value::test_int(6)
    );
    assert_eq!(
        value("let f = {|xs| $xs | math sum}; 1..3 | collect $f"),
        Value::test_int(6)
    );
    assert_eq!(
        value("let f = {|xs| 42}; $f | collect $in"),
        Value::test_int(42)
    );
    assert_eq!(
        value("const flag = not false; $flag"),
        Value::test_bool(true)
    );
    assert_eq!(
        value("1..3 | collect {}"),
        Value::test_list(vec![
            Value::test_int(1),
            Value::test_int(2),
            Value::test_int(3)
        ])
    );
    assert_eq!(
        value(
            "$env.COLLECT_COUNT = 0; 1..3 | collect --keep-env {|xs| $env.COLLECT_COUNT = $env.COLLECT_COUNT + 1; $xs}; $env.COLLECT_COUNT"
        ),
        Value::test_int(1)
    );
}

#[test]
fn collect_environment_changes_are_explicit() {
    assert_eq!(
        value(
            "$env.COLLECT_ENV = 'before'; [1 2] | collect {|xs| $env.COLLECT_ENV = 'after'; $xs}; $env.COLLECT_ENV"
        ),
        Value::test_string("before")
    );
    assert_eq!(
        value(
            "$env.COLLECT_ENV = 'before'; [1 2] | collect {|xs| $env.COLLECT_ENV = 'after'; $xs} --keep-env; $env.COLLECT_ENV"
        ),
        Value::test_string("after")
    );
}

#[test]
fn row_conditions_normalize_fields_but_keep_comparison_values() {
    for (source, expected) in [
        ("[{a: 1} {a: 2}] | where a > 1 | length", 1),
        (
            "[{type: file} {type: dir}] | where type == file | length",
            1,
        ),
        ("[{a: {b: 1}} {a: {b: 3}}] | where a.b > 1 | length", 1),
        ("[{a: 'a'} {a: 'b'}] | where a == a | length", 1),
        ("[1 2 3] | where $it > 1 | length", 2),
        ("[1 2 3] | where $in > 1 | length", 2),
        ("let limit = 2; [1 2 3] | where $it > $limit | length", 1),
        ("let it = 42; [1 2] | where $it > 1; $it", 42),
    ] {
        assert_eq!(value(source), Value::test_int(expected), "{source}");
    }
}

#[test]
fn row_logic_has_precedence_negation_and_short_circuiting() {
    for (source, expected) in [
        (
            "[{a: true b: false} {a: false b: false}] | where a and not b | length",
            1,
        ),
        (
            "[{a: true b: true} {a: false b: false}] | where not a and not b | length",
            1,
        ),
        ("[1 2 3] | where not $it == 2 | length", 2),
        ("[1 2 3] | where $it == 1 or $it == 2 and false | length", 1),
        ("[1 2] | where true or (1 / 0 == 0) | length", 2),
        ("[1 2] | where false and (1 / 0 == 0) | length", 0),
        ("[{a: true}] | where not not a | length", 1),
    ] {
        assert_eq!(value(source), Value::test_int(expected), "{source}");
    }
}

#[test]
fn explicit_predicates_keep_closure_parameters_input_and_captures() {
    for (source, expected) in [
        ("[1 2 3] | where {|row| $row > 1} | length", 2),
        ("[1 2 3] | where { $in > 1 } | length", 2),
        (
            "let limit = 2; let cond = {|row| $row > $limit}; [1 2 3] | where $cond | length",
            1,
        ),
        (
            "let options = {cond: {|row| $row > 1}}; [1 2 3] | where $options.cond | length",
            2,
        ),
        (
            "let cond = {|row| $row > 1}; [1 2] | where (do { $cond }) | length",
            0,
        ),
        ("[1 2 3] | where ($it > 1) | length", 2),
        ("[1 2] | where {} | length", 0),
        ("[1 2] | where (true) | length", 2),
        ("[1 2] | where {|row| not $row == 1} | length", 1),
    ] {
        assert_eq!(value(source), Value::test_int(expected), "{source}");
    }
    let compiler = compile("[1 2] | where { $it > 1 }", &runtime::default_context());
    assert!(
        !compiler.errors.is_empty(),
        "explicit closures do not gain implicit $it"
    );
}

#[test]
fn predicates_remain_lazy_and_propagate_errors_and_exit() {
    assert_eq!(
        value("1..1000000000 | where $it > 2 | first"),
        Value::test_int(3)
    );
    let mut engine = runtime::default_context();
    let compiler = compile("1..1000000000 | where $it > 2", &engine);
    let mut working_set = StateWorkingSet::new(&engine);
    let block = runtime::compile(&compiler, compiler.root.unwrap(), &mut working_set).unwrap();
    engine.merge_delta(working_set.render()).unwrap();
    let output =
        runtime::evaluate_block(&engine, &mut Stack::new(), block, PipelineData::empty()).unwrap();
    assert!(matches!(output.body, PipelineData::ListStream(..)));
    assert!(evaluate("[1] | where { 1 / 0 }").is_err());
    for source in [
        "[1] | where { exit 7 }",
        "[1] | collect { exit 7 }",
        "[1] | each { exit 7 } | collect",
    ] {
        let mut host = ReplHost::new().unwrap();
        assert_eq!(
            host.submit(source).unwrap(),
            SubmissionOutcome::Exit {
                code: 7,
                abort: false
            }
        );
    }
}

#[cfg(unix)]
#[test]
fn collect_checks_failed_process_status_before_later_effects() {
    let mut host = ReplHost::new().unwrap();
    let error = host.submit("^sh -c 'printf data; exit 7' | collect; $env.COLLECT_LATER = true");
    assert!(error.is_err());
    assert!(
        host.stack()
            .get_env_var(host.engine(), "COLLECT_LATER")
            .is_none()
    );
    assert!(evaluate("try { ^sh -c 'exit 7' | collect } catch { 42 }") == Ok(Value::test_int(42)));
}

#[test]
fn malformed_operands_flags_and_keyword_names_are_diagnostics() {
    let engine = runtime::default_context();
    for source in [
        "collect 42",
        "collect {} {}",
        "collect --unknown",
        "collect --keep-env=true",
        "collect --keep-env --keep-env",
        "where",
        "where a >",
        "where 42",
        "where a > 1 extra",
        "where a>1",
        "def where [] {}",
        "def collect [] {}",
        "def not [] {}",
    ] {
        let compiler = compile(source, &engine);
        assert!(!compiler.errors.is_empty(), "{source}");
    }
    assert_eq!(
        value("def where-info [] { 42 }; where-info"),
        Value::test_int(42)
    );
    assert_eq!(
        value("def collect-info [] { 42 }; collect-info"),
        Value::test_int(42)
    );
    assert_eq!(
        value("echo collect where"),
        Value::test_list(vec![
            Value::test_string("collect"),
            Value::test_string("where")
        ])
    );
}

#[test]
fn editing_predicates_and_closures_are_bounded_and_show_local_names() {
    for source in ["where", "where a >", "where not"] {
        assert_eq!(
            analyze(source, source.len()).completeness,
            InputCompleteness::Incomplete,
            "{source}"
        );
    }
    for source in [
        "collect",
        "collect --",
        "collect {|xs| $xs.",
        "where",
        "where a >",
        "where not",
        "where $it.",
        "where a and not b",
        "where {|row| $row.",
    ] {
        for cursor in 0..=source.len() {
            let analysis = analyze(source, cursor);
            assert!(analysis.site.replacement.end <= source.len(), "{source}");
        }
    }
    let line = "[1 2] | where $i";
    let deeply_nested = format!("where {}true", "not ".repeat(256));
    let analysis = analyze(&deeply_nested, deeply_nested.len());
    assert!(
        analysis
            .compiler
            .errors
            .iter()
            .any(|error| error.message.contains("nesting limit"))
    );
    let session = CompletionSession::new(std::env::current_dir().unwrap());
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
            .any(|candidate| candidate.replacement == "$it")
    );
}
