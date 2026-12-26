use new_nu_parser::{repl::ReplHost, runtime};
use nu_protocol::{
    PipelineData, ShellError, Signature, Span,
    config::{TableMode, UseAnsiColoring},
    engine::{Call, Command, EngineState, Stack, StateWorkingSet},
    shell_error::generic::GenericError,
};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

struct DirectoryFixture(PathBuf);

impl DirectoryFixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "new-nu-repl-table-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).expect("fixture directory");
        std::fs::write(path.join("sample.txt"), "sample").expect("fixture file");
        Self(path)
    }
}

impl Drop for DirectoryFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn capture_host() -> ReplHost {
    let mut engine = runtime::default_context();
    assert!(engine.table_decl_id.is_some(), "table must be registered");
    let mut config = engine.get_config().as_ref().clone();
    config.use_ansi_coloring = UseAnsiColoring::False;
    config.table.mode = TableMode::Basic;
    engine.set_config(config);
    // Capture actual terminal writes without changing process-wide stdout.
    engine.set_editor_owned_output(true);
    engine.job_output.hold_for_test();
    ReplHost::with_context(engine, Stack::new()).expect("capture context")
}

fn rendered(host: &mut ReplHost, source: &str) -> String {
    host.submit(source).expect("submission");
    host.engine().job_output.drain().unwrap_or_default()
}

#[test]
fn structured_results_use_the_real_table_renderer() {
    let directory = DirectoryFixture::new();
    let mut host = capture_host();
    host.submit(&directory.0.to_string_lossy())
        .expect("fixture cwd");
    for source in [
        "{name: 'Ada', age: 42}",
        "[{name: 'Ada', age: 42} {name: 'Bob', age: 31}]",
        "[{name: 'Ada', age: 42}] | each {|row| $row}",
    ] {
        let output = rendered(&mut host, source);
        for expected in ["name", "age", "Ada", "42", "+", "|"] {
            assert!(output.contains(expected), "{source}: {output:?}");
        }
        assert!(!output.contains('\u{1b}'), "ANSI colors are disabled");
    }
    let listing = rendered(&mut host, "ls");
    for expected in ["name", "type", "size", "+", "|"] {
        assert!(listing.contains(expected), "{listing:?}");
    }
    assert!(listing.contains("sample.txt"), "{listing:?}");
}

#[test]
fn scalar_empty_and_already_formatted_results_keep_their_output() {
    let mut host = capture_host();
    assert_eq!(rendered(&mut host, "42"), "42\n");
    assert_eq!(rendered(&mut host, "'hello'"), "hello\n");
    assert_eq!(rendered(&mut host, "null"), "");
    assert_eq!(rendered(&mut host, "let silent = 1"), "");
    let automatic = rendered(&mut host, "[{name: 'Ada'}]");
    let explicit = rendered(&mut host, "[{name: 'Ada'}] | table");
    assert_eq!(explicit, automatic, "an explicit table is rendered once");
}

#[derive(Clone)]
struct RecordingTable {
    inputs: Arc<Mutex<Vec<PipelineData>>>,
    fail: bool,
}

impl Command for RecordingTable {
    fn name(&self) -> &str {
        "recording-table"
    }

    fn description(&self) -> &str {
        "Record the original pipeline passed to the display command."
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
    }

    fn run(
        &self,
        _engine: &EngineState,
        _stack: &mut Stack,
        _call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        if self.fail {
            return Err(GenericError::new_internal("display failed", "test renderer").into());
        }
        self.inputs.lock().expect("recording lock").push(input);
        Ok(PipelineData::empty())
    }
}

fn recording_host(fail: bool) -> (ReplHost, Arc<Mutex<Vec<PipelineData>>>) {
    let mut engine = runtime::default_context();
    let inputs = Arc::new(Mutex::new(Vec::new()));
    let mut working_set = StateWorkingSet::new(&engine);
    let id = working_set.add_decl(Box::new(RecordingTable {
        inputs: inputs.clone(),
        fail,
    }));
    engine.merge_delta(working_set.render()).expect("register");
    engine.table_decl_id = Some(id);
    (
        ReplHost::with_context(engine, Stack::new()).expect("recording context"),
        inputs,
    )
}

#[test]
fn table_receives_original_values_streams_and_metadata() {
    let directory = DirectoryFixture::new();
    let (mut host, inputs) = recording_host(false);
    host.submit(&directory.0.to_string_lossy())
        .expect("fixture cwd");
    host.submit("{name: 'Ada'}").expect("record");
    host.submit("ls").expect("row stream");
    host.submit("null").expect("nothing");
    let mut inputs = inputs.lock().expect("recording lock");
    assert_eq!(inputs.len(), 2, "nothing should not invoke the table");
    assert!(matches!(inputs[0], PipelineData::Value(..)));
    assert!(matches!(inputs[1], PipelineData::ListStream(..)));
    assert!(
        inputs[1].metadata_ref().is_some(),
        "ls metadata is retained"
    );
    let record = inputs.remove(0).into_value(Span::unknown()).expect("value");
    assert_eq!(
        record.as_record().unwrap().get("name").unwrap().as_str(),
        Ok("Ada")
    );
}

#[test]
fn display_errors_set_failure_status_without_rolling_back_execution() {
    let (mut host, _) = recording_host(true);
    let error = host
        .submit("let saved = 7; {name: 'Ada'}")
        .expect_err("display should fail");
    assert_eq!(error.stage, "output");
    assert!(error.message.contains("display failed"));
    assert_eq!(
        host.stack()
            .get_env_var(host.engine(), "LAST_EXIT_CODE")
            .and_then(|value| value.as_int().ok()),
        Some(1)
    );
    assert!(host.completion_session().variables().contains_key("saved"));
    // Resolve and execute the committed variable before the renderer fails again.
    assert_eq!(host.submit("$saved").expect_err("display").stage, "output");
}

#[cfg(unix)]
#[test]
fn external_text_keeps_bytes_and_failure_reporting() {
    const CHILD: &str = "NEW_NU_REPL_TABLE_EXTERNAL_TEST";
    const START: &str = "<external-start>";
    const MIDDLE: &str = "<external-middle>";
    const END: &str = "<external-end>";
    // External commands may inherit stdout directly. Capture the entire child
    // test process to test bytes on that path, without redirecting global stdout.
    if std::env::var_os(CHILD).is_some() {
        use std::io::Write;
        let mut host = capture_host();
        let mut stdout = std::io::stdout();
        stdout.write_all(START.as_bytes()).unwrap();
        stdout.flush().unwrap();
        host.submit("^sh -c 'printf hello'").expect("external text");
        stdout.write_all(MIDDLE.as_bytes()).unwrap();
        stdout.flush().unwrap();
        host.submit("^sh -c 'printf \"hello\\n\"'")
            .expect("external newline");
        stdout.write_all(END.as_bytes()).unwrap();
        stdout.flush().unwrap();
        assert!(host.submit("^sh -c 'exit 7'").is_err());
        assert_eq!(
            host.stack()
                .get_env_var(host.engine(), "LAST_EXIT_CODE")
                .and_then(|value| value.as_int().ok()),
            Some(1)
        );
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "external_text_keeps_bytes_and_failure_reporting",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .output()
        .expect("external output fixture");
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let (_, output) = stdout.split_once(START).expect("start marker");
    let (without_newline, output) = output.split_once(MIDDLE).expect("middle marker");
    let (with_newline, _) = output.split_once(END).expect("end marker");
    assert_eq!(without_newline, "hello");
    assert_eq!(with_newline, "hello\n");
}
