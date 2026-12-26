use new_nu_parser::{
    compiler::Compiler, lexer::lex, parser::Parser, resolver::Resolver, runtime,
    typechecker::Typechecker,
};
use nu_protocol::{
    IntoPipelineData, PipelineData, ShellError, Signature, Span, SyntaxShape, Value,
    debugger::WithoutDebug,
    engine::{Argument, Call, Command, EngineState, Stack, StateWorkingSet},
};

fn frontend(source: &str, engine: &EngineState) -> Compiler {
    let mut compiler = Compiler::with_engine(engine);
    compiler.add_file("integration.nu", source.as_bytes());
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

fn execute(source: &str, upstream: bool, mut engine: EngineState) -> Result<Value, String> {
    let mut stack = Stack::new().collect_value();
    let result = if upstream {
        // Parse the original source independently. Our AST never enters the oracle.
        let mut ws = StateWorkingSet::new(&engine);
        let block = nu_parser::parse(&mut ws, Some("oracle.nu"), source.as_bytes(), false);
        assert!(
            ws.parse_errors.is_empty(),
            "{source}: {:?}",
            ws.parse_errors
        );
        engine.merge_delta(ws.render()).unwrap();
        nu_engine::eval_block::<WithoutDebug>(&engine, &mut stack, &block, PipelineData::empty())
            .map_err(|error| error.to_string())?
    } else {
        let compiler = frontend(source, &engine);
        assert!(
            compiler.errors.is_empty(),
            "{source}: {:?}",
            compiler.errors
        );
        runtime::evaluate(
            &compiler,
            compiler.root.unwrap(),
            &mut engine,
            &mut stack,
            PipelineData::empty(),
        )
        .map_err(|error| error.to_string())?
    };
    let value = result
        .body
        .into_value(Span::unknown())
        .map_err(|error| error.to_string())?;
    nu_protocol::process::check_exit_status_future(result.exit)
        .map_err(|error| error.to_string())?;
    value.unwrap_error().map_err(|error| error.to_string())
}

#[test]
fn independent_upstream_parser_agrees_on_values_streams_errors_and_effects() {
    let cases = [
        "1 + 2 * 3",
        "mut n = 0; for i in 1..4 { if $i == 2 { continue }; $n += $i }; $n",
        "def add [n: int = 3 --extra(-e): int = 2] { $n + $extra }; add -e 5",
        "let x = 7; let f = {|n| $x + $n}; do $f 2",
        "alias sum = math sum; [1 2 3] | sum",
        "1..100 | first 3 | each {|x| $x * 2}",
        "try { 1 / 0 } catch { 8 }",
        "match [1 4] { [1 $x] => $x, _ => 0 }",
        "mut r = {a: 1}; $r.b = 2; [$r.a $r.b]",
        "$env.DIRECT_IR_DIFFERENTIAL = 'test'; ^sh -c 'printf %s \"$DIRECT_IR_DIFFERENTIAL\"'",
        "^printf '%s' --name=hello",
        "let x = 'hello world'; ^printf '%s' --name=$x",
        "^printf '%s' --name=(echo hello)",
        "^printf '%s' --name='hello world'",
        "^sh -c 'exit 7' | complete",
    ];
    for source in cases {
        let engine = runtime::default_context();
        assert_eq!(
            execute(source, false, engine.clone()),
            execute(source, true, engine),
            "{source}"
        );
    }
    for source in ["1 / 0", "^sh -c 'exit 7'"] {
        let ours = execute(source, false, runtime::default_context()).unwrap_err();
        let oracle = execute(source, true, runtime::default_context()).unwrap_err();
        assert_eq!(ours, oracle, "{source}");
    }
}

#[cfg(unix)]
#[test]
fn quoted_and_path_external_heads_execute_as_one_word() {
    use std::os::unix::fs::PermissionsExt;
    let directory = std::env::temp_dir().join(format!(
        "new-nu-external-head-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&directory).unwrap();
    let path = directory.join("safe tool");
    std::fs::write(&path, "#!/bin/sh\nprintf 'external-head-ok'\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    let quoted = format!("^'{}'", path.display());
    let result = execute(&quoted, false, runtime::default_context());
    std::fs::remove_dir_all(&directory).unwrap();
    assert_eq!(result.unwrap().as_str(), Ok("external-head-ok"));
    assert_eq!(
        execute(
            "^/bin/sh -c 'printf path-head-ok'",
            false,
            runtime::default_context()
        )
        .unwrap()
        .as_str(),
        Ok("path-head-ok")
    );
}

#[test]
fn bare_path_arguments_remain_single_values_after_command_resolution() {
    assert_eq!(
        execute(
            "def echo-path [path: string] { $path }; echo-path file-123.txt",
            false,
            runtime::default_context(),
        )
        .unwrap()
        .as_str(),
        Ok("file-123.txt")
    );
    assert_eq!(
        execute(
            "def text [] { 'inside' }; $\"(text)\"",
            false,
            runtime::default_context(),
        )
        .unwrap()
        .as_str(),
        Ok("inside")
    );
}

#[test]
fn file_targets_are_literals_and_side_effects_match_upstream() {
    let directory =
        std::env::temp_dir().join(format!("direct-ir-integration-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("output.with.dots");
    let source = format!(
        "'first' o> {}; 'second' o>> {}; open --raw '{}'",
        path.display(),
        path.display(),
        path.display()
    );
    let ours = execute(&source, false, runtime::default_context()).unwrap();
    let oracle = execute(&source, true, runtime::default_context()).unwrap();
    assert_eq!(ours, oracle);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "firstsecond");
    let source = "'relative' o> ./relative.with.dots; open --raw './relative.with.dots'";
    for upstream in [false, true] {
        let mut engine = runtime::default_context();
        engine.add_env_var(
            "PWD".into(),
            Value::test_string(directory.to_string_lossy()),
        );
        assert_eq!(
            execute(source, upstream, engine).unwrap(),
            Value::test_string("relative")
        );
    }
    std::fs::remove_dir_all(directory).unwrap();
}

#[derive(Clone)]
struct ShortFlags;
impl Command for ShortFlags {
    fn name(&self) -> &str {
        "short-flags"
    }
    fn description(&self) -> &str {
        "Inspect short-only arguments"
    }
    fn signature(&self) -> Signature {
        let mut signature = Signature::build(self.name());
        signature.named.push(nu_protocol::Flag {
            long: String::new(),
            short: Some('q'),
            arg: None,
            required: false,
            desc: String::new(),
            var_id: None,
            default_value: None,
            completion: None,
        });
        signature.named.push(nu_protocol::Flag {
            long: String::new(),
            short: Some('n'),
            arg: Some(SyntaxShape::Int),
            required: false,
            desc: String::new(),
            var_id: None,
            default_value: None,
            completion: None,
        });
        signature
    }
    fn run(
        &self,
        _: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let values = call
            .arguments(stack)
            .iter()
            .map(|arg| match arg {
                Argument::Flag { data, short, .. } => {
                    Value::test_string(String::from_utf8_lossy(&data[*short]))
                }
                Argument::Named { val, .. } => val.clone(),
                _ => panic!("unexpected argument"),
            })
            .collect();
        Ok(Value::list(values, call.head).into_pipeline_data())
    }
}

#[test]
fn short_only_flags_preserve_indices_and_runtime_arguments() {
    let mut engine = runtime::default_context();
    let mut ws = StateWorkingSet::new(&engine);
    ws.add_decl(Box::new(ShortFlags));
    engine.merge_delta(ws.render()).unwrap();
    let source = "short-flags -q -n 4";
    assert_eq!(
        execute(source, false, engine.clone()).unwrap(),
        Value::test_list(vec![Value::test_string("q"), Value::test_int(4)])
    );
    assert_eq!(
        execute(source, false, engine.clone()),
        execute(source, true, engine.clone())
    );
    assert!(
        !frontend("short-flags -q -n wrong", &engine)
            .errors
            .is_empty()
    );
}

#[test]
fn mismatched_engines_and_unknown_blocks_return_errors() {
    let engine = runtime::default_context();
    let compiler = frontend("echo 3", &engine);
    let empty = EngineState::new();
    let mut ws = StateWorkingSet::new(&empty);
    let error = runtime::compile(&compiler, compiler.root.unwrap(), &mut ws).unwrap_err();
    assert!(error[0].message.contains("supplied engine"));
    assert!(
        runtime::evaluate_block(
            &empty,
            &mut Stack::new(),
            nu_protocol::BlockId::new(999),
            PipelineData::empty()
        )
        .is_err()
    );
    assert!(
        !frontend("mut r = {a: 1}; $r.a = 'wrong'", &engine)
            .errors
            .is_empty()
    );
}

#[test]
fn cli_streams_before_producer_finishes_and_stops_a_bounded_pipeline() {
    use std::{
        io::{BufRead, BufReader},
        process::{Command, Stdio},
        sync::mpsc,
        time::Duration,
    };
    let directory =
        std::env::temp_dir().join(format!("direct-ir-cli-stream-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let gate = directory.join("continue");
    let script = directory.join("stream.nu");
    std::fs::write(&script, format!("^sh -c 'printf \"first\\n\"; while [ ! -f \"{}\" ]; do sleep 0.05; done; printf \"second\\n\"' | lines", gate.display())).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_new-nu-parser"))
        .args(["--run", "--no-print"])
        .arg(&script)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (send, receive) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut lines = BufReader::new(stdout).lines();
        send.send(lines.next().transpose().unwrap()).unwrap();
        lines.collect::<Result<Vec<_>, _>>().unwrap()
    });
    let first = receive.recv_timeout(Duration::from_secs(10));
    // Always release the subprocess before asserting, including on failure.
    std::fs::write(&gate, "continue").unwrap();
    let rest = reader.join().unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(first.unwrap(), Some("first".into()));
    assert_eq!(rest, vec!["second"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    std::fs::write(&script, "1..1000000000 | first 3").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_new-nu-parser"))
        .args(["--run", "--no-print"])
        .arg(&script)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8_lossy(&output.stdout), "1\n2\n3\n");
    std::fs::write(&script, "null").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_new-nu-parser"))
        .args(["--run", "--no-print"])
        .arg(&script)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stdout.is_empty());
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn external_bare_globs_expand_after_quoted_arguments_and_quotes_stay_literal() {
    let directory = std::env::temp_dir().join(format!("direct-ir-globs-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("one.txt"), "one").unwrap();
    std::fs::write(directory.join("two.txt"), "two").unwrap();
    for source in [
        "^printf '%s\\n' *.txt",
        "^printf '%s\\n' 'prefix' *.txt",
        "^printf '%s' '*.txt'",
        "^printf '%s' \"*.txt\"",
    ] {
        let mut engine = runtime::default_context();
        engine.add_env_var(
            "PWD".into(),
            Value::test_string(directory.to_string_lossy()),
        );
        assert_eq!(
            execute(source, false, engine.clone()),
            execute(source, true, engine),
            "{source}"
        );
    }
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn documented_cli_example_runs_with_mixed_language_features() {
    let directory = std::env::temp_dir().join(format!("direct-ir-example-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let script = directory.join("execute.nu");
    std::fs::write(&script, include_str!("../examples/execute.nu")).unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_new-nu-parser"))
        .args(["--run", "--no-print"])
        .arg(&script)
        .current_dir(&directory)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "total=12, completed=true"
    );
    assert_eq!(
        std::fs::read_to_string(directory.join("direct-ir-example.txt")).unwrap(),
        "total=12, completed=true"
    );
    std::fs::remove_dir_all(directory).unwrap();
}
