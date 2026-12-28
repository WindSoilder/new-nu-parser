use new_nu_parser::{
    compiler::Compiler,
    completions::analyze,
    lexer::lex,
    parser::{AstNode, Parser},
    repl::{ReplHost, SubmissionOutcome},
    resolver::Resolver,
    runtime, source_loading,
    typechecker::Typechecker,
};
use nu_protocol::{
    PipelineData, Span, Value,
    engine::{EngineState, Stack, StateWorkingSet},
};
use std::{
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

struct Files(PathBuf);
impl Files {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "local-source-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn write(&self, name: &str, source: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, source).unwrap();
        path
    }
    fn path(&self, name: &str) -> String {
        self.0.join(name).to_string_lossy().replace('\\', "/")
    }
}
impl Drop for Files {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn compile(
    source: &str,
    filename: &str,
    engine: &EngineState,
    stack: &Stack,
) -> Result<Compiler, String> {
    let mut compiler = Compiler::with_engine(engine);
    let offset = compiler.span_offset();
    compiler.add_file(filename, source.as_bytes());
    let (tokens, error) = lex(source.as_bytes(), offset);
    error.map_err(|error| format!("{error:?}"))?;
    compiler = Parser::new(compiler, tokens).parse();
    let mut working_set = StateWorkingSet::new(engine);
    source_loading::prepare_with_stack(&mut compiler, &mut working_set, stack)
        .map_err(|errors| format!("{errors:?}"))?;
    let mut resolver = Resolver::new(&compiler);
    resolver.resolve();
    compiler.merge_name_bindings(resolver.to_name_bindings());
    if !compiler.errors.is_empty() {
        return Err(format!("{:?}", compiler.errors));
    }
    let mut checker = Typechecker::new(&compiler);
    checker.typecheck();
    compiler.merge_types(checker.to_types());
    if !compiler.errors.is_empty() {
        return Err(format!("{:?}", compiler.errors));
    }
    Ok(compiler)
}

fn evaluate(source: &str) -> Value {
    let mut engine = runtime::default_context();
    let mut stack = Stack::new();
    let compiler = compile(source, "<source-test>", &engine, &stack)
        .unwrap_or_else(|error| panic!("{source}: {error}"));
    let output = runtime::evaluate(
        &compiler,
        compiler.root.unwrap(),
        &mut engine,
        &mut stack,
        PipelineData::empty(),
    )
    .unwrap_or_else(|error| panic!("{source}: {error}"));
    let value = output.body.into_value(Span::unknown()).unwrap();
    nu_protocol::process::check_exit_status_future(output.exit).unwrap();
    value
}

#[test]
fn source_uses_local_syntax_and_exposes_declarations_at_its_site() {
    let files = Files::new();
    files.write(
        "defs.nu",
        "const base = 41; type Number = int; let visible = 9; def plus [x: Number] { $x + $base }",
    );
    let source = format!(
        "source '{}'; let n: Number = plus 1; [$n $visible]",
        files.path("defs.nu")
    );
    assert_eq!(
        evaluate(&source),
        Value::test_list(vec![Value::test_int(42), Value::test_int(9)])
    );
    let engine = runtime::default_context();
    let compiler = compile(&source, "<source-test>", &engine, &Stack::new()).unwrap();
    assert!(
        compiler
            .ast_nodes
            .iter()
            .any(|node| matches!(node, AstNode::Source { env: false, .. }))
    );
    assert!(
        compiler
            .file_offsets
            .iter()
            .any(|(name, ..)| name.ends_with("defs.nu"))
    );
    assert!(
        compile(
            &format!("const before = $base; source '{}'", files.path("defs.nu")),
            "<source-test>",
            &engine,
            &Stack::new()
        )
        .is_err()
    );
}

#[test]
fn nested_paths_are_source_relative_and_constants_are_compile_time() {
    let files = Files::new();
    files.write("nested/value.nu", "const result = 42");
    files.write("nested/root.nu", "const path = 'value.nu'; source $path");
    assert_eq!(
        evaluate(&format!(
            "source '{}'; $result",
            files.path("nested/root.nu")
        )),
        Value::test_int(42)
    );
    let engine = runtime::default_context();
    assert!(
        compile(
            &format!(
                "let path = '{}'; source $path",
                files.path("nested/root.nu")
            ),
            "<source-test>",
            &engine,
            &Stack::new()
        )
        .err()
        .unwrap()
        .contains("runtime variable")
    );
    let entry = files.path("entry.nu");
    let compiler = compile(
        "source 'nested/value.nu'; $result",
        &entry,
        &engine,
        &Stack::new(),
    )
    .unwrap();
    assert!(compiler.errors.is_empty());
}

#[test]
fn library_directories_use_current_stack_and_local_constants() {
    let files = Files::new();
    files.write("libs/library.nu", "const result = 42");
    let engine = runtime::default_context();
    let mut stack = Stack::new();
    stack.add_env_var(
        "NU_LIB_DIRS".into(),
        Value::list(
            vec![Value::string(files.path("libs"), Span::unknown())],
            Span::unknown(),
        ),
    );
    assert!(
        compile(
            "source library.nu; $result",
            "<source-test>",
            &engine,
            &stack
        )
        .is_ok()
    );
    assert_eq!(
        evaluate(&format!(
            "const NU_LIB_DIRS = ['{}']; source library.nu; $result",
            files.path("libs")
        )),
        Value::test_int(42)
    );
    assert!(
        compile(
            &format!(
                "source library.nu; const NU_LIB_DIRS = ['{}']",
                files.path("libs")
            ),
            "<source-test>",
            &engine,
            &Stack::new()
        )
        .is_err()
    );
}

#[test]
fn source_env_isolates_definitions_but_applies_environment_changes() {
    let files = Files::new();
    files.write(
        "env.nu",
        "def private [] {42}; let private_value = 7; $env.LOCAL_SOURCE_ENV = 'changed'",
    );
    let mut host = ReplHost::new().unwrap();
    host.submit(&format!("source-env '{}'", files.path("env.nu")))
        .unwrap();
    assert_eq!(
        host.stack()
            .get_env_var(host.engine(), "LOCAL_SOURCE_ENV")
            .unwrap()
            .as_str(),
        Ok("changed")
    );
    assert!(host.submit("$private_value").is_err());
    assert!(host.engine().find_decl(b"private", &[]).is_none());
}

#[test]
fn run_keeps_script_scope_and_environment_private_and_binds_main_arguments() {
    let files = Files::new();
    files.write("main.nu", "def helper [n: int] { $n + 1 }; def main [n: int --extra(-e): int = 1] { $env.RUN_PRIVATE = true; (helper $n) + $extra + $in }");
    assert_eq!(
        evaluate(&format!("2 | run '{}' -e 3 36", files.path("main.nu"))),
        Value::test_int(42)
    );
    assert_eq!(
        evaluate(&format!("2 | run -- '{}' -e 3 36", files.path("main.nu"))),
        Value::test_int(42)
    );
    files.write(
        "flags.nu",
        "def main [--full-reparse(-f)] { $full_reparse }",
    );
    assert_eq!(
        evaluate(&format!("run '{}' -f", files.path("flags.nu"))),
        Value::test_bool(true)
    );
    assert_eq!(
        evaluate(&format!("run '{}' --full-reparse", files.path("flags.nu"))),
        Value::test_bool(true)
    );
    let mut host = ReplHost::new().unwrap();
    host.submit(&format!("2 | run '{}' 39", files.path("main.nu")))
        .unwrap();
    assert!(
        host.stack()
            .get_env_var(host.engine(), "RUN_PRIVATE")
            .is_none()
    );
    assert!(host.engine().find_decl(b"main", &[]).is_none());
    assert!(host.engine().find_decl(b"helper", &[]).is_none());
    assert!(
        host.submit(&format!("run '{}' wrong", files.path("main.nu")))
            .is_err()
    );
    files.write("plain.nu", "$in + 1");
    assert_eq!(
        evaluate(&format!("41 | run '{}'", files.path("plain.nu"))),
        Value::test_int(42)
    );
    files.write(
        "names.nu",
        "def private [] {42}; def main [] { which private | length }",
    );
    assert_eq!(
        evaluate(&format!("run '{}'", files.path("names.nu"))),
        Value::test_int(1)
    );
}

#[test]
fn cached_run_and_local_full_reparse_have_distinct_reload_behavior() {
    let files = Files::new();
    files.write("value.nu", "1");
    let mut host = ReplHost::new().unwrap();
    host.submit(&format!(
        "def cached [] {{ run '{}' }}; def fresh [] {{ run --full-reparse '{}' }}",
        files.path("value.nu"),
        files.path("value.nu")
    ))
    .unwrap();
    files.write("value.nu", "2");
    host.submit("let old = cached; let new = fresh").unwrap();
    assert_eq!(
        host.completion_session().variables()["old"].value.as_ref(),
        Some(&Value::test_int(1))
    );
    assert_eq!(
        host.completion_session().variables()["new"].value.as_ref(),
        Some(&Value::test_int(2))
    );
}

#[test]
fn file_context_is_restored_after_errors_and_exit() {
    let files = Files::new();
    files.write("context.nu", "[$env.FILE_PWD $env.CURRENT_FILE]");
    let context = evaluate(&format!("run '{}'", files.path("context.nu")));
    assert_eq!(
        context.as_list().unwrap()[0].as_str().unwrap(),
        files.0.to_string_lossy()
    );
    assert_eq!(
        context.as_list().unwrap()[1].as_str().unwrap(),
        files.path("context.nu")
    );
    files.write("error.nu", "1 / 0");
    files.write("exit.nu", "exit 7");
    for keyword in ["source", "source-env", "run"] {
        let mut host = ReplHost::new().unwrap();
        assert!(
            host.submit(&format!("{keyword} '{}'", files.path("error.nu")))
                .is_err()
        );
        assert!(
            host.stack()
                .get_env_var(host.engine(), "FILE_PWD")
                .is_none()
        );
        assert!(
            host.stack()
                .get_env_var(host.engine(), "CURRENT_FILE")
                .is_none()
        );
        assert_eq!(
            host.submit(&format!("{keyword} '{}'", files.path("exit.nu")))
                .unwrap(),
            SubmissionOutcome::Exit {
                code: 7,
                abort: false
            }
        );
        assert!(
            host.stack()
                .get_env_var(host.engine(), "FILE_PWD")
                .is_none()
        );
    }
}

#[test]
fn failures_do_not_publish_imported_state_and_editing_never_loads_files() {
    let files = Files::new();
    files.write("bad.nu", "def leaked [] {42}; let invalid: int = 'bad'");
    files.write("cycle.nu", "source 'cycle.nu'");
    let mut host = ReplHost::new().unwrap();
    let count = host.engine().num_blocks();
    assert!(
        host.submit(&format!("source '{}'", files.path("bad.nu")))
            .is_err()
    );
    assert_eq!(host.engine().num_blocks(), count);
    assert!(host.engine().find_decl(b"leaked", &[]).is_none());
    let error = host
        .submit(&format!("source '{}'", files.path("cycle.nu")))
        .unwrap_err();
    assert!(error.message.contains("Circular"));
    for text in [
        "source",
        "source-env",
        "source $",
        "source missing.nu",
        "run",
        "run --",
        "run 'missing.nu'",
    ] {
        let analysis = analyze(text, text.len());
        assert!(analysis.compiler.prepared_sources.is_empty());
        assert!(analysis.site.replacement.end <= text.len());
    }
}

#[test]
fn imported_diagnostics_and_source_limits_are_reported_locally() {
    let files = Files::new();
    files.write("bad.nu", "let invalid: int = 'bad'");
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_new-nu-parser"))
        .args(["-c", &format!("source '{}'", files.path("bad.nu"))])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains(&files.path("bad.nu")), "{error}");
    assert!(error.contains("Expected int, got string"), "{error}");
    for index in 0..=source_loading::MAX_SOURCE_DEPTH {
        files.write(
            &format!("depth{index}.nu"),
            &format!("source 'depth{}.nu'", index + 1),
        );
    }
    let engine = runtime::default_context();
    let error = compile(
        &format!("source '{}'", files.path("depth0.nu")),
        "<source-test>",
        &engine,
        &Stack::new(),
    )
    .err()
    .unwrap();
    assert!(error.contains("nesting limit"), "{error}");
    let oversized = files.0.join("oversized.nu");
    std::fs::File::create(&oversized)
        .unwrap()
        .set_len(source_loading::MAX_SOURCE_BYTES + 1)
        .unwrap();
    let error = compile(
        &format!("run '{}'", oversized.display()),
        "<source-test>",
        &engine,
        &Stack::new(),
    )
    .err()
    .unwrap();
    assert!(error.contains("size limit"), "{error}");
}

#[test]
fn sourced_constants_types_and_commands_survive_later_repl_submissions() {
    let files = Files::new();
    files.write("persistent.nu", "const base = 41; type Number = int; def answer [x: Number] { $x + $base }; let ordinary = 7");
    let mut host = ReplHost::new().unwrap();
    host.submit(&format!("source '{}'", files.path("persistent.nu")))
        .unwrap();
    host.submit("let result: Number = answer 1").unwrap();
    assert_eq!(
        host.completion_session().variables()["result"]
            .value
            .as_ref(),
        Some(&Value::test_int(42))
    );
    host.submit("let later = $ordinary").unwrap();
}

#[test]
fn null_sources_and_run_keep_their_chosen_pipeline_behavior() {
    assert_eq!(evaluate("source null; 42"), Value::test_int(42));
    assert_eq!(evaluate("source-env null; 42"), Value::test_int(42));
    assert_eq!(evaluate("42 | run null"), Value::test_int(42));
}
