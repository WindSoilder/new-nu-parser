use new_nu_parser::{
    compiler::Compiler,
    completions::{
        CompletionKind, CompletionRequest, CompletionResponse, CompletionSession, analyze,
        analyze_with_compiler, complete_analysis, complete_with_diagnostics,
    },
    runtime,
};
use nu_protocol::{
    DynamicCompletionCallRef, DynamicSuggestion, PipelineData, ShellError, Signature, Span,
    SyntaxShape, Value,
    ast::{Call as MetadataCall, Expr},
    engine::{ArgType, Call, Command, CommandType, EngineState, Stack, StateWorkingSet},
    shell_error::generic::GenericError,
};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug)]
struct Seen {
    parameter: String,
    call: MetadataCall,
    cursor: usize,
    source: Vec<u8>,
}

#[derive(Clone, Copy)]
enum Reply {
    Items,
    Empty,
    Decline,
    Error,
    WholeCall,
    InvalidSpan,
    Unicode,
    UnicodeToken,
}

#[derive(Clone)]
struct DynamicCommand {
    reply: Reply,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Command for DynamicCommand {
    fn name(&self) -> &str {
        "dynamic test"
    }

    fn description(&self) -> &str {
        "Test plugin completion without executing source"
    }

    fn command_type(&self) -> CommandType {
        CommandType::Plugin
    }

    fn signature(&self) -> Signature {
        Signature::new(self.name())
            .required(
                "first",
                if matches!(self.reply, Reply::Empty | Reply::Decline | Reply::Error) {
                    SyntaxShape::Boolean
                } else {
                    SyntaxShape::String
                },
                "first",
            )
            .optional("second", SyntaxShape::String, "second")
            .rest("rest", SyntaxShape::String, "rest")
            .named("output", SyntaxShape::String, "output", Some('o'))
            .switch("all", "all", Some('a'))
    }

    fn run(
        &self,
        _: &EngineState,
        _: &mut Stack,
        _: &Call,
        _: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        panic!("dynamic completion must never execute the target command")
    }

    #[expect(deprecated, reason = "test the upstream plugin completion API")]
    fn get_dynamic_completion(
        &self,
        engine: &EngineState,
        _: &mut Stack,
        call: DynamicCompletionCallRef,
        arg_type: &ArgType,
        _: nu_protocol::engine::ExperimentalMarker,
    ) -> Result<Option<Vec<DynamicSuggestion>>, ShellError> {
        self.seen.lock().unwrap().push(Seen {
            parameter: match arg_type {
                ArgType::Flag(name) => format!("flag:{name}"),
                ArgType::Positional(index) => format!("pos:{index}"),
            },
            call: call.call.clone(),
            cursor: call.pos,
            source: engine.get_span_contents(call.call.span()).to_vec(),
        });
        let item = |value: &str| DynamicSuggestion {
            value: value.into(),
            description: Some("from plugin".into()),
            ..Default::default()
        };
        Ok(match self.reply {
            Reply::Items => Some(vec![item("alpha"), item("alpine")]),
            Reply::Empty => Some(vec![]),
            Reply::Decline => None,
            Reply::Error => {
                return Err(
                    GenericError::new_internal("completion failed", "fixture error").into(),
                );
            }
            Reply::WholeCall => Some(vec![DynamicSuggestion {
                span: Some(call.call.span()),
                ..item("replacement command")
            }]),
            Reply::InvalidSpan => Some(vec![DynamicSuggestion {
                span: Some(Span::new(usize::MAX - 1, usize::MAX)),
                ..item("alpha")
            }]),
            Reply::Unicode => Some(vec![DynamicSuggestion {
                span: Some(Span::new(call.call.span().end - 1, call.call.span().end)),
                ..item("éclair")
            }]),
            Reply::UnicodeToken => Some(vec![item("éclair")]),
        })
    }
}

fn make_session(reply: Reply) -> (EngineState, CompletionSession, Arc<Mutex<Vec<Seen>>>) {
    let mut engine = runtime::default_context();
    engine.add_env_var("PATH".into(), Value::test_list(Vec::new()));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut working_set = StateWorkingSet::new(&engine);
    working_set.add_decl(Box::new(DynamicCommand {
        reply,
        seen: seen.clone(),
    }));
    engine.merge_delta(working_set.render()).unwrap();
    let session = CompletionSession::from_engine(&engine, &Stack::new()).unwrap();
    (engine, session, seen)
}

fn complete(marked: &str, session: &CompletionSession) -> (String, CompletionResponse) {
    let cursor = marked.find("<TAB>").unwrap();
    let line = marked.replacen("<TAB>", "", 1);
    let response = complete_with_diagnostics(
        CompletionRequest {
            line: &line,
            cursor,
        },
        session,
    );
    (line, response)
}

#[test]
fn plugin_callback_receives_positional_rest_and_canonical_flag_slots() {
    let (engine, session, seen) = make_session(Reply::Items);
    let files = engine.num_files();
    for (source, parameter, expected) in [
        ("dynamic test al<TAB>", "pos:0", "dynamic test alpha "),
        (
            "dynamic test first al<TAB>",
            "pos:1",
            "dynamic test first alpha ",
        ),
        (
            "dynamic test first second third al<TAB>",
            "pos:3",
            "dynamic test first second third alpha ",
        ),
        (
            "dynamic test --output al<TAB>",
            "flag:output",
            "dynamic test --output alpha ",
        ),
        (
            "dynamic test --output=al<TAB>",
            "flag:output",
            "dynamic test --output=alpha ",
        ),
        (
            "dynamic test -o=al<TAB>",
            "flag:output",
            "dynamic test -o=alpha ",
        ),
        (
            "dynamic test -ao al<TAB>",
            "flag:output",
            "dynamic test -ao alpha ",
        ),
    ] {
        let (line, response) = complete(source, &session);
        assert!(
            response.diagnostics.is_empty(),
            "{:?}",
            response.diagnostics
        );
        let candidate = response
            .candidates
            .iter()
            .find(|candidate| candidate.replacement == "alpha")
            .unwrap_or_else(|| panic!("{source}: {:?}", response.candidates));
        assert_eq!(candidate.apply(&line).unwrap(), expected);
        assert_eq!(candidate.description.as_deref(), Some("from plugin"));
        assert_eq!(candidate.kind, CompletionKind::Value);
        assert_eq!(seen.lock().unwrap().last().unwrap().parameter, parameter);
    }
    assert_eq!(engine.num_files(), files);
}

#[test]
fn plugin_completion_is_authoritative_but_none_and_errors_allow_fallback() {
    for (reply, empty, errors) in [
        (Reply::Empty, true, false),
        (Reply::Decline, false, false),
        (Reply::Error, false, true),
    ] {
        let (_, session, _) = make_session(reply);
        let (_, response) = complete("dynamic test <TAB>", &session);
        assert_eq!(response.candidates.is_empty(), empty, "{response:?}");
        assert_eq!(!response.diagnostics.is_empty(), errors);
    }
}

#[test]
fn dynamic_completion_uses_literals_and_unknown_metadata_without_running_arguments() {
    let (_, session, seen) = make_session(Reply::Items);
    let (_, response) = complete(
        "dynamic test (error make {msg: boom}) --output al<TAB>",
        &session,
    );
    assert!(response.diagnostics.is_empty());
    let seen = seen.lock().unwrap();
    let last = seen.last().unwrap();
    assert!(matches!(
        last.call.positional_iter().next().unwrap().expr,
        Expr::Garbage
    ));
    assert_eq!(last.parameter, "flag:output");
    assert!(last.source.starts_with(b"dynamic test"));
    assert!(last.source.ends_with(b"al"));
    assert_eq!(last.cursor, last.call.span().end);
}

#[test]
fn dynamic_edits_preserve_quotes_and_validate_explicit_spans() {
    let (_, session, _) = make_session(Reply::Items);
    let (line, response) = complete("dynamic test 'al<TAB>' tail", &session);
    let candidate = response
        .candidates
        .iter()
        .find(|c| c.replacement == "alpha")
        .unwrap();
    assert_eq!(candidate.apply(&line).unwrap(), "dynamic test 'alpha' tail");

    let (_, session, _) = make_session(Reply::WholeCall);
    let (line, response) = complete("dynamic test <TAB>", &session);
    assert_eq!(response.candidates[0].range, 0..line.len());
    assert_eq!(
        response.candidates[0].apply(&line).unwrap(),
        "replacement command "
    );

    let (_, session, _) = make_session(Reply::InvalidSpan);
    let (_, response) = complete("dynamic test al<TAB>", &session);
    assert!(response.candidates.is_empty());
}

#[test]
fn nonzero_frontend_offsets_are_mapped_back_to_the_current_buffer() {
    let (_, session, seen) = make_session(Reply::WholeCall);
    let mut compiler = Compiler::new();
    compiler.add_file("prior.nu", b"let previous = 1");
    let line = "dynamic test ";
    let analysis = analyze_with_compiler(compiler, line, line.len());
    let candidates = complete_analysis(&analysis, line, &session);
    assert_eq!(candidates[0].range, 0..line.len());
    let seen = seen.lock().unwrap();
    assert!(seen.last().unwrap().call.head.start >= analysis.buffer_span.start);
}

#[test]
fn inline_alias_arguments_reach_the_plugin_without_extending_its_edit_into_the_definition() {
    let (_, session, seen) = make_session(Reply::WholeCall);
    let (line, response) = complete("alias d = dynamic test first; d <TAB>", &session);
    assert_eq!(seen.lock().unwrap().last().unwrap().parameter, "pos:1");
    let candidate = response.candidates.first().unwrap();
    assert_eq!(candidate.range, line.rfind("d ").unwrap()..line.len());
    assert_eq!(
        candidate.apply(&line).unwrap(),
        "alias d = dynamic test first; replacement command "
    );
}

#[test]
fn local_command_shadowing_and_command_heads_do_not_call_plugins() {
    let (_, session, seen) = make_session(Reply::Items);
    for source in [
        "dynamic tes<TAB>",
        "def 'dynamic test' [first: string] {}; dynamic test <TAB>",
        "^dynamic test <TAB>",
        "dynamic test --<TAB>",
    ] {
        complete(source, &session);
    }
    assert!(seen.lock().unwrap().is_empty());
}

#[test]
fn utf8_edits_never_split_a_character() {
    let (_, session, _) = make_session(Reply::Unicode);
    let line = "dynamic test é";
    let analysis = analyze(line, line.len());
    let candidates = complete_analysis(&analysis, line, &session);
    assert!(candidates.is_empty());

    let (_, session, _) = make_session(Reply::UnicodeToken);
    let (line, response) = complete("dynamic test é<TAB>", &session);
    assert_eq!(response.candidates.len(), 1);
    assert_eq!(
        response.candidates[0].apply(&line).unwrap(),
        "dynamic test éclair "
    );
}

#[test]
fn authoritative_empty_plugin_result_does_not_leak_longer_command_names() {
    let (_, mut session, _) = make_session(Reply::Empty);
    session.insert_command(Signature::new("dynamic test subcommand"));
    let (_, response) = complete("dynamic test <TAB>", &session);
    assert!(response.candidates.is_empty(), "{response:?}");
}

#[cfg(feature = "plugin")]
#[test]
#[ignore = "requires NU_PLUGIN_EXAMPLE pointing to the sibling SDK example binary"]
fn real_example_plugin_dynamic_completion_handles_flags_positionals_and_explicit_edits() {
    let executable = std::env::var_os("NU_PLUGIN_EXAMPLE")
        .expect("set NU_PLUGIN_EXAMPLE to a built nu_plugin_example executable");
    let mut engine = runtime::default_context();
    let mut stack = Stack::new();
    new_nu_parser::plugins::load_executable(&mut engine, &mut stack, executable, None).unwrap();
    let session = CompletionSession::from_engine(&engine, &stack).unwrap();
    for source in [
        "example arg-completion value -f <TAB>",
        "example arg-completion value --future-timestamp=<TAB>",
    ] {
        let (line, response) = complete(source, &session);
        assert!(
            response.diagnostics.is_empty(),
            "{:?}",
            response.diagnostics
        );
        assert_eq!(
            response.candidates.len(),
            10,
            "{source}: {:?}",
            response.candidates
        );
        assert!(response.candidates.iter().all(|candidate| {
            candidate.replacement.parse::<u64>().is_ok()
                && candidate.range == (line.len()..line.len())
        }));
    }
    let (_, response) = complete("example arg-completion first <TAB>", &session);
    assert_eq!(response.candidates.len(), 10);
    assert!(
        response
            .candidates
            .iter()
            .all(|candidate| candidate.replacement.starts_with("arg1:"))
    );

    let (line, response) = complete("example arg-completion <TAB>", &session);
    assert_eq!(response.candidates.len(), 10);
    assert!(response.candidates.iter().all(|candidate| {
        candidate.range == (0..line.len()) && candidate.replacement.parse::<u64>().is_ok()
    }));
    new_nu_parser::plugins::stop_plugins(&engine).unwrap();
}
