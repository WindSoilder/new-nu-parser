use new_nu_parser::{
    compiler::Compiler,
    completions::{SiteKind, analyze},
    lexer::lex,
    parser::{AstNode, Parser},
    repl::{ReplHost, SubmissionOutcome},
    resolver::Resolver,
    runtime,
    typechecker::{BOTTOM_TYPE, Typechecker},
};
use nu_protocol::{
    PipelineData, PipelineExecutionData, ShellError, Signals, Signature, Span, Value,
    engine::{
        Call, Command as RuntimeCommand, EngineState, Job, Stack, StateWorkingSet, ThreadJob,
    },
    process::{ExitStatusFuture, ExitStatusGuard},
};
use std::{
    process::Command,
    sync::{Arc, Mutex, atomic::Ordering},
};

fn compile(source: &str, engine: &EngineState) -> Compiler {
    let mut compiler = Compiler::with_engine(engine);
    compiler.add_file("exit.nu", source.as_bytes());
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

fn command(source: &str) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_new-nu-parser"))
        .args(["-c", source])
        .output()
        .expect("run CLI")
}

#[test]
fn exit_has_dedicated_syntax_and_a_nonreturning_type() {
    let engine = runtime::default_context();
    for (source, code, abort) in [
        ("exit", false, false),
        ("exit 3 + 4 --abort", true, true),
        ("exit --abort 7", true, true),
    ] {
        let compiler = compile(source, &engine);
        assert!(
            compiler.errors.is_empty(),
            "{source}: {:?}",
            compiler.errors
        );
        assert!(compiler.ast_nodes.iter().any(|node| matches!(node,
            AstNode::Exit { code: value, abort: flag } if value.is_some() == code && *flag == abort)));
        assert_eq!(
            compiler.node_types[compiler.root.unwrap().get()],
            BOTTOM_TYPE
        );
        assert!(
            compiler.calls.is_empty(),
            "exit is not a generic command call"
        );
    }
}

#[test]
fn exit_reports_malformed_syntax_and_invalid_status_types() {
    let engine = runtime::default_context();
    for source in [
        "exit 1 2",
        "exit --abort --abort",
        "exit --unknown",
        "exit --abort=false",
        "exit --",
        "exit -x",
        "exit 'bad'",
        "exit true",
        "exit $missing",
    ] {
        let compiler = compile(source, &engine);
        assert!(!compiler.errors.is_empty(), "{source} must be diagnosed");
    }
}

#[test]
fn exit_reservation_keeps_other_command_words_and_data_available() {
    let engine = runtime::default_context();
    for source in [
        "def exit [] {}",
        "extern exit []",
        "alias exit = echo",
        "def 'exit status' [] {}",
    ] {
        let compiler = compile(source, &engine);
        assert!(
            compiler
                .errors
                .iter()
                .any(|error| error.message.contains("reserved syntax")),
            "{source}: {:?}",
            compiler.errors
        );
    }
    assert_eq!(
        evaluate("def exit-status [] { 42 }; exit-status").unwrap(),
        Value::test_int(42)
    );
    assert_eq!(evaluate("echo exit").unwrap(), Value::test_string("exit"));
    assert_eq!(
        evaluate("{exit: 'kept'}.exit").unwrap(),
        Value::test_string("kept")
    );
    let compiler = compile("^exit 7", &engine);
    assert!(compiler.errors.is_empty(), "{:?}", compiler.errors);
    assert!(
        !compiler
            .ast_nodes
            .iter()
            .any(|node| matches!(node, AstNode::Exit { .. }))
    );
    assert!(compiler.calls.iter().any(|call| call.has_caret));
}

#[test]
fn runtime_exit_preserves_status_expressions_and_integer_conversion() {
    for (source, expected) in [
        ("exit", 0),
        ("exit 7", 7),
        ("exit 3 + 4 --abort", 7),
        ("exit -1", -1),
        ("exit -1 + 8", 7),
        ("exit 4294967303", 7),
        ("7 | exit $in", 7),
    ] {
        assert!(
            matches!(evaluate(source), Err(ShellError::Exit { code, .. }) if code == expected),
            "{source}"
        );
    }
    assert!(
        matches!(evaluate("exit (1 mod 0)"), Err(error) if !matches!(error, ShellError::Exit { .. }))
    );
}

#[test]
fn exit_unwinds_functions_loops_and_lazy_closures() {
    for source in [
        "def stop [] { exit 7 }; stop; 99",
        "loop { exit 7 }; 99",
        "for n in [1 2] { exit 7 }; 99",
        "do { exit 7 }; 99",
        "[1 2] | each {|n| exit 7 }",
        "[1 2] | each {|n| exit 7 } | to text",
        "do --ignore-errors { [1 2] | each {|n| exit 7 } }",
    ] {
        assert!(
            matches!(evaluate(source), Err(ShellError::Exit { code: 7, .. })),
            "{source}"
        );
    }
}

#[test]
fn host_returns_exit_outcomes_without_terminating_its_caller() {
    for source in [
        "exit 7",
        "7 | exit $in",
        "[1 2] | each {|n| exit 7 }",
        "[1 2] | each {|n| exit 7 } | to text",
    ] {
        let mut host = ReplHost::new().unwrap();
        assert_eq!(
            host.submit(source).unwrap(),
            SubmissionOutcome::Exit {
                code: 7,
                abort: false
            },
            "{source}"
        );
        assert_eq!(
            host.stack()
                .get_env_var(host.engine(), "LAST_EXIT_CODE")
                .unwrap()
                .as_int()
                .unwrap(),
            7
        );
    }
}

#[derive(Clone)]
struct DeferredExit;

impl RuntimeCommand for DeferredExit {
    fn name(&self) -> &str {
        "deferred-exit"
    }
    fn description(&self) -> &str {
        "Return an exit signal in deferred process status metadata"
    }
    fn signature(&self) -> Signature {
        Signature::build(self.name())
    }
    fn run(
        &self,
        _: &EngineState,
        _: &mut Stack,
        _: &Call,
        _: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        Ok(PipelineData::empty())
    }
    fn run_with_exit_status(
        &self,
        _: &EngineState,
        _: &mut Stack,
        _: &Call,
        _: PipelineData,
    ) -> Result<PipelineExecutionData, ShellError> {
        Ok(PipelineExecutionData {
            body: PipelineData::empty(),
            exit: vec![Some(ExitStatusGuard::new(
                Arc::new(Mutex::new(ExitStatusFuture::Finished(Err(Box::new(
                    ShellError::Exit {
                        code: 11,
                        abort: false,
                    },
                ))))),
                Arc::new(Mutex::new(false)),
            ))],
            early_return: false,
        })
    }
}

#[test]
fn deferred_exit_status_remains_structured_at_the_host_boundary() {
    let mut engine = runtime::default_context();
    let delta = {
        let mut working_set = StateWorkingSet::new(&engine);
        working_set.add_decl(Box::new(DeferredExit));
        working_set.render()
    };
    engine.merge_delta(delta).unwrap();
    let mut host = ReplHost::with_context(engine, Stack::new()).unwrap();
    assert_eq!(
        host.submit("deferred-exit").unwrap(),
        SubmissionOutcome::Exit {
            code: 11,
            abort: false
        }
    );
}

#[cfg(feature = "plugin")]
#[test]
fn explicit_exit_stops_running_plugins_before_returning_to_the_embedder() {
    let Some(executable) = std::env::var_os("NU_PLUGIN_INC") else {
        return;
    };
    let options = new_nu_parser::plugins::PluginOptions {
        registry: None,
        executables: vec![executable.into()],
    };
    let mut host = ReplHost::with_plugins(&options).unwrap();
    host.submit("5 | inc").unwrap();
    assert!(
        host.engine()
            .plugins()
            .iter()
            .any(|plugin| plugin.is_running())
    );
    assert_eq!(
        host.submit("exit 7").unwrap(),
        SubmissionOutcome::Exit {
            code: 7,
            abort: false
        }
    );
    assert!(
        host.engine()
            .plugins()
            .iter()
            .all(|plugin| !plugin.is_running())
    );
}

#[test]
fn catch_cannot_swallow_exit_and_finally_runs_unless_aborted() {
    for abort in [false, true] {
        let mut host = ReplHost::new().unwrap();
        let source = format!(
            "try {{ exit 7 {} }} catch {{ $env.EXIT_CAUGHT = true }} finally {{ $env.EXIT_FINALLY = true }}",
            if abort { "--abort" } else { "" }
        );
        assert_eq!(
            host.submit(&source).unwrap(),
            SubmissionOutcome::Exit { code: 7, abort }
        );
        assert!(
            host.stack()
                .get_env_var(host.engine(), "EXIT_CAUGHT")
                .is_none()
        );
        assert_eq!(
            host.stack()
                .get_env_var(host.engine(), "EXIT_FINALLY")
                .is_some(),
            !abort
        );
    }
}

#[test]
fn live_jobs_warn_once_then_are_cleaned_up_before_exit_returns() {
    let engine = runtime::default_context();
    let signals = Signals::new(Default::default());
    let (sender, _receiver) = std::sync::mpsc::channel();
    engine
        .jobs
        .lock()
        .unwrap()
        .add_job(Job::Thread(ThreadJob::new(
            signals.clone(),
            None,
            false,
            sender,
        )));
    let mut host = ReplHost::with_context(engine, Stack::new()).unwrap();
    assert!(host.engine().is_repl);
    assert_eq!(host.submit("exit 7").unwrap(), SubmissionOutcome::Executed);
    assert!(host.engine().exit_warning_given.load(Ordering::SeqCst));
    assert!(!signals.interrupted());
    assert_eq!(
        host.submit("exit 7").unwrap(),
        SubmissionOutcome::Exit {
            code: 7,
            abort: false
        }
    );
    assert!(signals.interrupted());
    assert!(host.engine().jobs.lock().unwrap().is_empty());
}

#[test]
fn editing_exit_preserves_operand_sites_and_never_executes() {
    let analysis = analyze("exit $sta", 9);
    assert_eq!(analysis.site.kind, SiteKind::Variable);
    assert_eq!(analysis.site.prefix, "$sta");
    for source in [
        "exit --",
        "exit --abort=",
        "exit (",
        "exit -",
        "exit 1 --abort",
        "exit # comment\n42",
    ] {
        for cursor in 0..=source.len() {
            let analysis = analyze(source, cursor);
            assert!(analysis.site.replacement.end <= source.len(), "{source}");
        }
    }
}

#[test]
fn cli_exits_with_the_requested_status_and_skips_later_output() {
    for (source, expected) in [
        ("exit; print 'later'", 0),
        ("exit 3 + 4; print 'later'", 7),
        ("[1 2] | each {|n| exit 7 }; print 'later'", 7),
        ("[1 2] | each {|n| exit 7 } | to text", 7),
    ] {
        let output = command(source);
        assert_eq!(
            output.status.code(),
            Some(expected),
            "{source}: {:?}",
            output
        );
        assert!(output.stdout.is_empty(), "{source}: {:?}", output.stdout);
        assert!(output.stderr.is_empty(), "{source}: {:?}", output.stderr);
    }
    let output = command(
        "try { exit 7 } catch { print 'caught' } finally { print 'cleanup' }; print 'later'",
    );
    assert_eq!(output.status.code(), Some(7));
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "cleanup\n");
    let output = command("try { exit --abort 7 } finally { print 'cleanup' }");
    assert_eq!(output.status.code(), Some(7));
    assert!(output.stdout.is_empty());
}

#[test]
fn exiting_a_script_skips_subsequent_files() {
    struct Fixture(std::path::PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let fixture = Fixture(
        std::env::temp_dir().join(format!("new-nu-parser-exit-files-{}", std::process::id())),
    );
    std::fs::create_dir_all(&fixture.0).unwrap();
    let first = fixture.0.join("first.nu");
    let second = fixture.0.join("second.nu");
    std::fs::write(&first, "exit 7; print 'later in first'").unwrap();
    std::fs::write(&second, "print 'second file'").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_new-nu-parser"))
        .arg("--run")
        .arg(&first)
        .arg(&second)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(7));
    assert!(output.stdout.is_empty(), "{:?}", output.stdout);
    assert!(output.stderr.is_empty(), "{:?}", output.stderr);
}

#[cfg(unix)]
#[test]
fn cli_preserves_upstream_signed_status_conversion() {
    assert_eq!(command("exit -1").status.code(), Some(255));
    assert_eq!(command("exit 4294967303").status.code(), Some(7));
    let output = command("^printf '%s' '-7'");
    assert!(output.status.success(), "{:?}", output);
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "-7");
}
