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
    compiler.add_file("advanced.nu", source.as_bytes());
    let (tokens, error) = lex(source.as_bytes(), 0);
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
fn run(source: &str) -> Result<Value, String> {
    let mut engine = runtime::default_context();
    let compiler = compile(source, &engine);
    runtime::evaluate(
        &compiler,
        compiler.root.unwrap(),
        &mut engine,
        &mut Stack::new().collect_value(),
        PipelineData::empty(),
    )
    .map_err(|e| e.to_string())?
    .body
    .into_value(Span::unknown())
    .map_err(|e| e.to_string())
}
fn value(source: &str) -> Value {
    run(source).unwrap_or_else(|e| panic!("{source}: {e}"))
}

#[test]
fn try_success_swallow_catch_rethrow_and_error_input() {
    assert_eq!(value("try { 4 }"), Value::test_int(4));
    assert!(matches!(value("try { 1 / 0 }"), Value::Nothing { .. }));
    assert_eq!(value("try { 1 / 0 } catch { 8 }"), Value::test_int(8));
    assert_eq!(value("try { 4 } catch { 8 }"), Value::test_int(4));
    assert!(
        value("try { 1 / 0 } catch { $in | describe }")
            .as_str()
            .unwrap()
            .starts_with("record<msg: string")
    );
    assert!(run("try { 1 / 0 } catch { error make {msg: 'again'} }").is_err());
}

#[test]
fn finally_preserves_values_and_runs_on_errors_and_catch_errors() {
    assert_eq!(value("try { 4 } finally { 99 }"), Value::test_int(4));
    assert_eq!(
        value("mut n = 0; let x = try { 1 / 0 } catch { 8 } finally { $n = 3 }; [$x $n]"),
        Value::test_list(vec![Value::test_int(8), Value::test_int(3)])
    );
    assert_eq!(
        value("mut n = 0; try { try { 1 / 0 } finally { $n = 5 } } catch {}; $n"),
        Value::test_int(5)
    );
    assert_eq!(
        value("mut n = 0; try { try { 1 / 0 } catch { 2 / 0 } finally { $n = 6 } } catch {}; $n"),
        Value::test_int(6)
    );
    assert!(run("try { 4 } finally { 1 / 0 }").is_err());
}

#[test]
fn finally_unwinds_returns_and_overrides_pending_return_with_error() {
    assert_eq!(
        value("def f [] { try { return 7 } finally { 99 }; 0 }; f"),
        Value::test_int(7)
    );
    assert_eq!(
        value("try { try { return 7 } finally { error make {msg: 'override'} } } catch { 8 }"),
        Value::test_int(8)
    );
    assert_eq!(
        value("try { try { return 7 } finally { return 8 } } finally { 99 }"),
        Value::test_int(8)
    );
}

#[test]
fn finally_unwinds_break_continue_at_correct_lexical_handler_depth() {
    assert_eq!(
        value(
            "mut n = 0; for i in 1..3 { try { if $i == 2 { continue }; if $i == 3 { break } } finally { $n += 1 } }; $n"
        ),
        Value::test_int(3)
    );
    assert_eq!(
        value(
            "mut n = 0; try { for i in 1..3 { if $i == 2 { continue }; if $i == 3 { break }; $n += 1 }; $n += 10 } finally { $n += 100 }; $n"
        ),
        Value::test_int(111)
    );
    assert_eq!(
        value(
            "mut n = 0; loop { try { try { break } finally { $n += 1 } } catch {} finally { $n += 10 } }; $n"
        ),
        Value::test_int(11)
    );
    assert_eq!(
        value(
            "mut n = 0; loop { try { break } finally { for i in 1..3 { if $i == 2 { continue }; if $i == 3 { break }; $n += 1 } } }; $n"
        ),
        Value::test_int(1)
    );
}

#[test]
fn match_literals_wildcard_and_no_match_follow_upstream() {
    assert_eq!(
        value("match 2 { 1 => 'one', 2 => 'two', _ => 'other' }"),
        Value::test_string("two")
    );
    assert_eq!(
        value("match true { false => 0, true => 1 }"),
        Value::test_int(1)
    );
    assert_eq!(
        value("match 'abc' { 'abc' => 1, _ => 0 }"),
        Value::test_int(1)
    );
    assert!(matches!(value("match 3 { 1 => 2 }"), Value::Nothing { .. }));
    assert!(run("match (1 / 0) { _ => 2 }").is_err());
    assert!(run("match 1 { _ => (1 / 0) }").is_err());
}

#[test]
fn match_structures_ranges_and_scoped_bindings() {
    assert_eq!(
        value("match [1 4] { [1 $x] => $x, _ => 0 }"),
        Value::test_int(4)
    );
    assert_eq!(
        value("match {a: 3, b: [1 5]} { {a: $a, b: [1 $b]} => ($a + $b), _ => 0 }"),
        Value::test_int(8)
    );
    assert_eq!(value("match 3 { 1..4 => 9, _ => 0 }"), Value::test_int(9));
    assert_eq!(value("match 6 { 1..4 => 9, _ => 0 }"), Value::test_int(0));
    assert_eq!(
        value("let x = 10; let y = match 2 { $x => $x }; [$x $y]"),
        Value::test_list(vec![Value::test_int(10), Value::test_int(2)])
    );
    assert!(run("match 1 { $x => $x }; $x").is_err());
    assert!(run("match 1 { 'one' => 1, _ => 0 }").is_err());
}

#[test]
fn stdout_stderr_and_combined_subprocess_pipes() {
    assert_eq!(
        value("^sh -c 'printf hello' | str length"),
        Value::test_int(5)
    );
    assert_eq!(
        value("^sh -c 'printf problem >&2' e>| str length"),
        Value::test_int(7)
    );
    assert_eq!(
        value("^sh -c 'printf out; printf err >&2' o+e>| str length"),
        Value::test_int(6)
    );
    assert!(run("echo hi e>| str length").is_err());
    assert_eq!(
        value("try { ^sh -c 'printf hello' } finally { 9 } | str length"),
        Value::test_int(5)
    );
}

#[test]
fn overwrite_append_internal_values_and_variable_file_targets() {
    let path =
        std::env::temp_dir().join(format!("new-nu-parser-advanced-{}.txt", std::process::id()));
    let path = path.to_string_lossy();
    assert!(matches!(
        value(&format!("'first' o> '{path}'")),
        Value::Nothing { .. }
    ));
    assert_eq!(std::fs::read_to_string(path.as_ref()).unwrap(), "first");
    value(&format!("let path = '{path}'; 'second' o>> $path"));
    assert_eq!(
        std::fs::read_to_string(path.as_ref()).unwrap(),
        "firstsecond"
    );
    value(&format!(
        "^sh -c 'printf out; printf err >&2' o+e> '{path}'"
    ));
    assert_eq!(std::fs::read_to_string(path.as_ref()).unwrap(), "outerr");
    assert_eq!(
        value(&format!(
            "^sh -c 'printf out; printf err >&2' o> '{path}' e>| str length"
        )),
        Value::test_int(3)
    );
    assert_eq!(std::fs::read_to_string(path.as_ref()).unwrap(), "out");
    assert!(run("'x' o> (3)").is_err());
    assert!(run("'x' o> '/nonexistent-dir-new-nu-parser/file'").is_err());
    std::fs::remove_file(path.as_ref()).unwrap();
}

#[test]
fn finally_keeps_separate_streams_exit_status_and_nested_results() {
    let source = "try { ^sh -c 'printf out; printf err >&2' } finally { 99 } | complete";
    let result = value(source);
    let record = result.as_record().unwrap();
    assert_eq!(record.get("stdout").unwrap(), &Value::test_string("out"));
    assert_eq!(record.get("stderr").unwrap(), &Value::test_string("err"));
    assert_eq!(record.get("exit_code").unwrap(), &Value::test_int(0));
    assert_eq!(
        value("try { try { 4 } finally { 5 } } finally { 6 }"),
        Value::test_int(4)
    );
    assert!(matches!(
        value("try { error make {msg: 'boom'} } finally {} | ignore --stderr"),
        Value::Nothing { .. }
    ));
    assert_eq!(
        value("try { ^sh -c 'exit 7' } catch { 7 } finally { 99 }"),
        Value::test_int(7)
    );
    assert_eq!(
        value("mut n = 0; let x = try { 4 } finally { $n = $in }; [$x $n]"),
        Value::test_list(vec![Value::test_int(4), Value::test_int(4)])
    );
    assert_eq!(
        value("mut n = 0; for i in 1..3 { try { continue } finally { $n += 1 } }; $n"),
        Value::test_int(3)
    );
}

#[test]
fn match_failed_structures_blocks_and_diagnostics() {
    assert_eq!(
        value("match [1 2] { [1 2 3] => 3, _ => 4 }"),
        Value::test_int(4)
    );
    assert_eq!(
        value("match {a: 1} { {missing: $x} => $x, _ => 4 }"),
        Value::test_int(4)
    );
    assert_eq!(
        value("match {a: 1, b: 2} { {a: $x} => { let y = $x + 3; $y }, _ => 0 }"),
        Value::test_int(4)
    );
    assert_eq!(
        value("match [1 2] { [$x 3] => $x, [$x 2] => $x }"),
        Value::test_int(1)
    );
    assert_eq!(
        value("match 3.5 { 1.0..4.0 => 9, _ => 0 }"),
        Value::test_int(9)
    );
    assert_eq!(value("match '_' { '_' => 9, _ => 0 }"), Value::test_int(9));
    for source in [
        "match 1 { $env => 2 }",
        "match [1 2] { [$x $x] => 1 }",
        "match 3 { 1..2..5 => 1 }",
        "match 1 { (1 + 2) => 3 }",
    ] {
        assert!(run(source).is_err(), "{source}");
    }
}

#[test]
fn file_redirection_separate_streams_caught_errors_and_conflicts() {
    let path = std::env::temp_dir().join(format!(
        "new-nu-parser-advanced-errors-{}.txt",
        std::process::id()
    ));
    let path = path.to_string_lossy();
    assert_eq!(
        value(&format!(
            "^sh -c 'printf out; printf err >&2' e> '{path}' | str length"
        )),
        Value::test_int(3)
    );
    assert_eq!(std::fs::read_to_string(path.as_ref()).unwrap(), "err");
    value(&format!("^sh -c 'printf err >&2' e>> '{path}'"));
    assert_eq!(std::fs::read_to_string(path.as_ref()).unwrap(), "errerr");
    assert_eq!(
        value(&format!("try {{ (1 / 0) o> '{path}' }} catch {{ 7 }}")),
        Value::test_int(7)
    );
    value(&format!("'after' o> '{path}'"));
    assert_eq!(std::fs::read_to_string(path.as_ref()).unwrap(), "after");
    assert_eq!(
        value(&format!("try {{ 42 }} finally {{ 99 }} o> '{path}'")),
        Value::nothing(Span::unknown())
    );
    assert_eq!(std::fs::read_to_string(path.as_ref()).unwrap(), "42");
    assert_eq!(
        value(&format!("echo x o> '{path}' | is-empty")),
        Value::test_bool(true)
    );
    assert!(run(&format!("echo x e> '{path}' e>| str length")).is_err());
    assert!(run("echo hi e>| str length").is_err());
    std::fs::remove_file(path.as_ref()).unwrap();
}
