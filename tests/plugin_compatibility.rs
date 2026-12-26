#![cfg(feature = "plugin")]

use new_nu_parser::{
    compiler::Compiler, lexer::lex, parser::Parser, plugin_imports, plugins, resolver::Resolver,
    runtime, typechecker::Typechecker,
};
use nu_protocol::{
    PipelineData, Span, Value,
    engine::{EngineState, Stack, StateWorkingSet},
};
use std::{
    path::PathBuf,
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant},
};

struct Host {
    engine: EngineState,
    stack: Stack,
}

impl Host {
    fn load(variable: &str) -> Self {
        let mut host = Self {
            engine: runtime::default_context(),
            stack: Stack::new().collect_value(),
        };
        host.add(variable);
        host
    }

    fn add(&mut self, variable: &str) {
        plugins::load_executable(
            &mut self.engine,
            &mut self.stack,
            executable(variable),
            None,
        )
        .unwrap();
    }

    fn run(&mut self, source: &str) -> Result<Value, String> {
        let mut compiler = Compiler::with_engine(&self.engine);
        compiler.add_file("plugin-compatibility.nu", source.as_bytes());
        let (tokens, error) = lex(source.as_bytes(), 0);
        error.map_err(|error| format!("lex: {error:?}"))?;
        compiler = Parser::new(compiler, tokens).parse();
        if !compiler.errors.is_empty() {
            return Err(format!("parse: {:?}", compiler.errors));
        }
        let mut working_set = StateWorkingSet::new(&self.engine);
        plugin_imports::prepare(&mut compiler, &mut working_set)
            .map_err(|error| format!("imports: {error:?}"))?;
        let mut resolver = Resolver::new(&compiler);
        resolver.resolve();
        compiler.merge_name_bindings(resolver.to_name_bindings());
        if !compiler.errors.is_empty() {
            return Err(format!("resolve: {:?}", compiler.errors));
        }
        let mut checker = Typechecker::new(&compiler);
        checker.typecheck();
        compiler.merge_types(checker.to_types());
        if !compiler.errors.is_empty() {
            return Err(format!("typecheck: {:?}", compiler.errors));
        }
        let block = runtime::compile(&compiler, compiler.root.unwrap(), &mut working_set)
            .map_err(|error| format!("compile: {error:?}"))?;
        self.engine
            .merge_delta(working_set.render())
            .map_err(|error| error.to_string())?;
        runtime::evaluate_block(&self.engine, &mut self.stack, block, PipelineData::empty())
            .and_then(|output| output.body.into_value(Span::unknown()))
            .map_err(|error| error.to_string())
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = plugins::stop_plugins(&self.engine);
    }
}

fn executable(variable: &str) -> PathBuf {
    std::env::var_os(variable)
        .unwrap_or_else(|| panic!("set {variable} to its built sibling plugin"))
        .into()
}

fn wait_with_deadline(mut child: Child) -> Output {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if child.try_wait().unwrap().is_some() {
            return child.wait_with_output().unwrap();
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("plugin command did not finish within ten seconds");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
#[ignore = "requires NU_PLUGIN_EXAMPLE"]
fn upstream_callbacks_find_and_call_local_declarations_and_read_source_spans() {
    let mut host = Host::load("NU_PLUGIN_EXAMPLE");
    assert_eq!(host.run("def double [x: int, --plus: int = 0] { $x * 2 + $plus }; example call-decl double {plus: 1} 21").unwrap(), Value::test_int(43));
    assert_eq!(
        host.run("[1 2 3] | example call-decl 'reduce' {fold: 10} {|it, acc| $it + $acc}")
            .unwrap(),
        Value::test_int(16)
    );
    assert_eq!(
        host.run("'original source' | example view span").unwrap(),
        Value::test_string("'original source'")
    );
    assert_eq!(
        host.run("do { def double [x: int] { $x * 3 }; example call-decl double {} 4 }")
            .unwrap(),
        Value::test_int(12)
    );
    assert_eq!(
        host.run("if true { def triple [x: int] { $x * 3 }; example call-decl triple {} 4 }")
            .unwrap(),
        Value::test_int(12)
    );
    assert_eq!(
        host.run("example call-decl double {} 4").unwrap(),
        Value::test_int(8)
    );
    assert!(
        host.engine.find_decl(b"triple", &[]).is_none(),
        "scoped callback views must not publish names"
    );
}

#[test]
#[ignore = "requires NU_PLUGIN_EXAMPLE"]
fn upstream_streams_keep_values_and_support_early_consumers_and_captured_closures() {
    let mut host = Host::load("NU_PLUGIN_EXAMPLE");
    assert_eq!(
        host.run("example seq 1 10000 | length").unwrap(),
        Value::test_int(10000)
    );
    assert_eq!(
        host.run("example seq 1 100000 | first").unwrap(),
        Value::test_int(1)
    );
    assert_eq!(
        host.run("[1 2 3] | example sum").unwrap(),
        Value::test_int(6)
    );
    let bytes = host.run("['ab' 'cd'] | example collect-bytes").unwrap();
    assert_eq!(bytes.coerce_into_binary().unwrap(), b"abcd");
    assert_eq!(host.run("let stride = 2; example generate 0 {|i| if $i <= 6 { {out: $i, next: ($i + $stride)} } }").unwrap(), Value::test_list([0, 2, 4, 6].into_iter().map(Value::test_int).collect()));
    assert_eq!(
        host.run("example seq 2 4 | example sum").unwrap(),
        Value::test_int(9)
    );
}

#[test]
#[ignore = "requires NU_PLUGIN_CUSTOM_VALUES and NU_PLUGIN_INC"]
fn opaque_plugin_values_roundtrip_through_variables_arguments_callbacks_and_owner_checks() {
    let mut host = Host::load("NU_PLUGIN_CUSTOM_VALUES");
    assert_eq!(
        host.run("custom-value generate | custom-value update | into value")
            .unwrap(),
        Value::test_string("I used to be a custom value! My data was (abcxyz)")
    );
    assert_eq!(
        host.run("let item = (custom-value generate); custom-value update-arg $item | into value")
            .unwrap(),
        Value::test_string("I used to be a custom value! My data was (abcxyz)")
    );
    assert_eq!(host.run("let suffix = '!'; 'Hello' | custom-value handle make | custom-value handle update {|value: string| $value + $suffix} | custom-value handle get").unwrap(), Value::test_string("Hello!"));
    assert_eq!(
        host.run("(custom-value generate).cool").unwrap(),
        Value::test_string("abc")
    );
    host.add("NU_PLUGIN_INC");
    let error = host.run("custom-value generate | inc --major").unwrap_err();
    assert!(error.contains("cannot be sent to plugin"), "{error}");
}

#[test]
#[ignore = "requires NU_PLUGIN_STRESS_INTERNALS"]
fn protocol_failures_return_errors_without_hanging_or_panicking() {
    let bin = env!("CARGO_BIN_EXE_new-nu-parser");
    for variable in [
        "STRESS_EXIT_BEFORE_HELLO",
        "STRESS_EXIT_EARLY",
        "STRESS_WRONG_VERSION",
    ] {
        let child = Command::new(bin)
            .arg("--plugins")
            .arg(executable("NU_PLUGIN_STRESS_INTERNALS"))
            .args(["-c", "stress_internals"])
            .env(variable, "1")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let output = wait_with_deadline(child);
        assert!(!output.status.success(), "{variable} should fail");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!stderr.contains("panicked"), "{variable}: {stderr}");
        if variable == "STRESS_WRONG_VERSION" {
            assert!(stderr.contains("version"), "{stderr}");
        }
    }
}

#[cfg(unix)]
#[test]
#[ignore = "requires NU_PLUGIN_EXAMPLE and the Unix kill command"]
fn cli_ctrl_c_interrupts_a_running_plugin_pipeline() {
    use std::{
        io::{BufRead, BufReader},
        sync::mpsc,
    };
    let mut child = Command::new(env!("CARGO_BIN_EXE_new-nu-parser"))
        .arg("--plugins")
        .arg(executable("NU_PLUGIN_EXAMPLE"))
        .args(["-c", "print ready; example seq 1 1000000000 | example sum"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (sender, receiver) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut stdout = BufReader::new(stdout);
        let mut line = String::new();
        let result = stdout.read_line(&mut line).map(|_| line);
        let _ = sender.send(result);
        stdout
    });
    match receiver.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok(line)) if line.trim() == "ready" => {}
        other => {
            let _ = child.kill();
            let _ = child.wait();
            panic!("plugin command did not become ready: {other:?}");
        }
    }
    let status = Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    let output = wait_with_deadline(child);
    let _ = reader.join().unwrap();
    assert!(!output.status.success(), "an interrupted command must fail");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("panicked"), "{stderr}");
}
