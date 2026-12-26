use new_nu_parser::{
    compiler::Compiler,
    completions::{
        CompletionCandidate, CompletionRequest, CompletionSession, complete,
        complete_with_diagnostics,
    },
    lexer::lex,
    parser::Parser,
    resolver::Resolver,
    runtime::{self, RuntimeBindings},
    typechecker::Typechecker,
};
use nu_protocol::{
    PipelineData, Span, Type, Value,
    engine::{EngineState, Stack, StateWorkingSet},
};
use std::{
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT: AtomicU64 = AtomicU64::new(0);
struct Host {
    engine: EngineState,
    stack: Stack,
    session: CompletionSession,
    directory: PathBuf,
}
impl Host {
    fn new() -> Self {
        let directory = std::env::temp_dir().join(format!(
            "new-nu-session-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("red.txt"), "").unwrap();
        let mut engine = runtime::default_context();
        engine.add_env_var(
            "PWD".into(),
            Value::test_string(directory.to_string_lossy()),
        );
        engine.add_env_var("PATH".into(), Value::test_list(Vec::new()));
        let stack = Stack::new();
        let session = CompletionSession::from_engine(&engine, &stack).unwrap();
        Self {
            engine,
            stack,
            session,
            directory,
        }
    }
    fn compile(&self, source: &str) -> Result<Compiler, String> {
        let mut compiler = Compiler::with_engine(&self.engine);
        let offset = compiler.span_offset();
        compiler.add_file("submission.nu", source.as_bytes());
        let (tokens, error) = lex(source.as_bytes(), offset);
        error.map_err(|error| format!("{error:?}"))?;
        compiler = Parser::new(compiler, tokens).parse();
        if !compiler.errors.is_empty() {
            return Err(format!("{:?}", compiler.errors));
        }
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
    fn submit(&mut self, source: &str) -> Result<(Value, Compiler, RuntimeBindings), String> {
        let compiler = self.compile(source)?;
        let root = compiler.root.ok_or("no root")?;
        let mut working_set = StateWorkingSet::new(&self.engine);
        let (block, bindings) = runtime::compile_with_bindings(&compiler, root, &mut working_set)
            .map_err(|errors| format!("{errors:?}"))?;
        self.engine
            .merge_delta(working_set.render())
            .map_err(|error| error.to_string())?;
        let result =
            runtime::evaluate_block(&self.engine, &mut self.stack, block, PipelineData::empty())
                .map_err(|error| error.to_string())?
                .body
                .into_value(Span::unknown())
                .map_err(|error| error.to_string())?;
        self.session
            .record_submission(&compiler, &bindings, &self.engine, &self.stack)?;
        Ok((result, compiler, bindings))
    }
    fn complete(&self, line: &str) -> Vec<CompletionCandidate> {
        complete(
            CompletionRequest {
                line,
                cursor: line.len(),
            },
            &self.session,
        )
    }
    fn sizes(&self) -> (usize, usize, usize, usize) {
        (
            self.engine.num_vars(),
            self.engine.num_decls(),
            self.engine.num_blocks(),
            self.engine.num_files(),
        )
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}
fn names(candidates: &[CompletionCandidate]) -> Vec<&str> {
    candidates
        .iter()
        .map(|candidate| candidate.replacement.as_str())
        .collect()
}

#[test]
fn accepted_submissions_keep_variables_commands_aliases_and_actual_runtime_ids() {
    let mut host = Host::new();
    host.submit("let saved = {name: 'Ada', nested: {age: 42}}; def fetch [] { $saved }; alias listing = ls --all").unwrap();
    assert_eq!(names(&host.complete("$saved.")), ["name", "nested"]);
    assert_eq!(names(&host.complete("$saved.nested.")), ["age"]);
    assert!(names(&host.complete("fet")).contains(&"fetch"));
    assert!(names(&host.complete("list")).contains(&"listing"));
    assert!(!names(&host.complete("listing --")).contains(&"--all"));
    // A later compilation calls the registered command, whose capture uses the
    // first submission's runtime variable ID, rather than a reused local ID.
    let (value, _, _) = host.submit("fetch").unwrap();
    assert_eq!(
        value
            .as_record()
            .unwrap()
            .get("name")
            .unwrap()
            .as_str()
            .unwrap(),
        "Ada"
    );
    let sizes = host.sizes();
    for _ in 0..3 {
        assert!(!host.complete("$saved.").is_empty());
    }
    assert_eq!(host.sizes(), sizes);
    assert!(host.submit("def speculative [] {}; let broken = ").is_err());
    assert!(!names(&host.complete("spec")).contains(&"speculative"));
    assert_eq!(host.sizes(), sizes);
}

#[test]
fn committed_aliases_consume_prefix_arguments_and_capture_old_hints() {
    let mut host = Host::new();
    host.submit("def pair [first: string, second: int] {}; alias chosen = pair fixed")
        .unwrap();
    assert!(
        host.complete("chosen ").is_empty(),
        "integer second argument has no file fallback"
    );
    host.submit("def pair [first: string, second: string] {}")
        .unwrap();
    assert!(
        host.complete("chosen ").is_empty(),
        "alias keeps definition-site parameter metadata"
    );
    host.submit("def chosen [file: string] {}").unwrap();
    assert!(names(&host.complete("chosen red")).contains(&"red.txt"));
}

#[test]
fn refresh_tracks_mutated_values_environment_generations_and_external_shadowing() {
    let mut host = Host::new();
    let (_, compiler, bindings) = host
        .submit("mut changing = {before: 1}; alias listing = ls --all")
        .unwrap();
    let root = compiler.root.unwrap();
    let name = compiler
        .scope
        .iter()
        .find(|frame| frame.node_id == root)
        .unwrap()
        .variables[b"changing".as_slice()];
    let id = bindings.variables[&compiler.var_resolution[&name]];
    host.stack.add_var(
        id,
        Value::record(
            [("after".into(), Value::test_int(2))].into_iter().collect(),
            Span::unknown(),
        ),
    );
    let generation = host.session.generation();
    host.engine
        .add_env_var("EXAMPLE".into(), Value::test_string("now"));
    host.session.refresh(&host.engine, &host.stack).unwrap();
    assert!(host.session.generation() > generation);
    assert_eq!(names(&host.complete("$changing.")), ["after"]);
    assert!(names(&host.complete("$env.EX")).contains(&"EXAMPLE"));
    let mut working_set = StateWorkingSet::new(&host.engine);
    let new = working_set.add_variable(b"changing".to_vec(), Span::unknown(), Type::String, false);
    host.engine.merge_delta(working_set.render()).unwrap();
    host.stack.add_var(new, Value::test_string("shadow"));
    host.session.refresh(&host.engine, &host.stack).unwrap();
    assert!(host.complete("$changing.").is_empty());
    host.session.remove_variable("changing");
    assert!(!names(&host.complete("$cha")).contains(&"$changing"));
    host.session.remove_command("listing");
    assert!(!names(&host.complete("list")).contains(&"listing"));
}

#[test]
fn unregistered_or_wrong_variable_mappings_cannot_be_recorded() {
    let mut host = Host::new();
    let compiler = host.compile("let missing = 1").unwrap();
    let mut working_set = StateWorkingSet::new(&host.engine);
    let (_, bindings) =
        runtime::compile_with_bindings(&compiler, compiler.root.unwrap(), &mut working_set)
            .unwrap();
    assert!(
        host.session
            .record_submission(&compiler, &bindings, &host.engine, &host.stack)
            .is_err()
    );
    let (_, _, wrong) = host.submit("let other = 2").unwrap();
    assert!(
        host.session
            .record_submission(&compiler, &wrong, &host.engine, &host.stack)
            .is_err()
    );
    assert!(!names(&host.complete("$miss")).contains(&"$missing"));
}

#[test]
fn member_completion_uses_literals_tables_nested_types_and_safe_field_edits() {
    let host = Host::new();
    for (line, expected) in [
        (
            "let r = {name: 1, nested: {age: 2}}; $r.",
            vec!["name", "nested"],
        ),
        (
            "let r = {name: 1, nested: {age: 2}}; $r.nested.",
            vec!["age"],
        ),
        (
            "let table = [[name age]; ['Ada' 42]]; $table.",
            vec!["age", "name"],
        ),
        (
            "let rows = [{nested: {value: 1}}]; $rows.0.nested.",
            vec!["value"],
        ),
    ] {
        assert_eq!(names(&host.complete(line)), expected, "{line}");
    }
    let line = "let r = {'two words': 1, '123': 2}; $r.";
    let candidates = host.complete(line);
    assert_eq!(names(&candidates), ["\"123\"", "\"two words\""]);
    assert!(
        candidates
            .iter()
            .all(|candidate| candidate.range.start == line.len())
    );
    assert!(host.complete("(1 / 0).").is_empty());
}

#[test]
fn registered_custom_completers_receive_ast_context_and_do_not_run_the_target() {
    let mut host = Host::new();
    host.submit("def choices [token place buffer] { let result = $\"($token.text)|($place.index)|($buffer)\"; [$result] }; def 'paint color' [shade: string@choices] { 1 / 0 }").unwrap();
    let sizes = host.sizes();
    let line = "paint color r";
    let response = complete_with_diagnostics(
        CompletionRequest {
            line,
            cursor: line.len(),
        },
        &host.session,
    );
    assert!(
        response.diagnostics.is_empty(),
        "{:?}",
        response.diagnostics
    );
    assert_eq!(names(&response.candidates), ["\"r|0|paint color r\""]);
    assert_eq!(host.sizes(), sizes);
    let local =
        "def choices [] { [red blue] }; def paint [shade: string@choices] { 1 / 0 }; paint r";
    assert_eq!(names(&host.complete(local)), ["red"]);
}

#[test]
fn custom_empty_decline_and_errors_have_distinct_fallback_behavior() {
    let mut host = Host::new();
    host.submit("def empty [] { [] }; def decline [] { null }; def broken [] { 1 / 0 }; def a [v: string@empty] {}; def b [v: string@decline] {}; def c [v: string@broken] {}").unwrap();
    assert!(host.complete("a red").is_empty());
    assert_eq!(names(&host.complete("b red")), ["red.txt"]);
    let line = "c red";
    let response = complete_with_diagnostics(
        CompletionRequest {
            line,
            cursor: line.len(),
        },
        &host.session,
    );
    assert!(response.candidates.is_empty());
    assert!(!response.diagnostics.is_empty());
    assert!(
        !host.complete("b red").is_empty(),
        "host remains usable after a completer failure"
    );
}

#[test]
fn registered_command_wide_completion_preserves_nested_variable_routing() {
    let mut host = Host::new();
    host.submit(
        "def choices [] { [red '--ready'] }\n@complete choices\ndef paint [shade: string] {}",
    )
    .unwrap();
    assert_eq!(names(&host.complete("paint r")), ["red"]);
    assert_eq!(names(&host.complete("paint --r")), ["--ready"]);
    assert!(names(&host.complete("paint $en")).contains(&"$env"));
}

#[cfg(feature = "reedline")]
#[test]
fn editor_adapter_keeps_edits_safe_and_validator_uses_structured_status() {
    use new_nu_parser::completions::reedline::{AstValidator, ReedlineCompleter};
    use reedline::{Completer, Validator};
    fn send<T: Send>() {}
    send::<ReedlineCompleter>();
    let host = Host::new();
    let mut adapter = ReedlineCompleter::new(host.session.clone());
    let line = "open \"red\"";
    let result = adapter.complete(line, line.len() - 1);
    assert!(
        result
            .suggestions()
            .iter()
            .any(|candidate| candidate.value == "red.txt" && !candidate.append_whitespace)
    );
    assert!(matches!(
        AstValidator.validate("def f [] {"),
        reedline::ValidationResult::Incomplete
    ));
    assert!(matches!(
        AstValidator.validate(")"),
        reedline::ValidationResult::Complete
    ));
}
