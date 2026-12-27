use new_nu_parser::{
    completions::{
        CompletionCandidate, CompletionKind, CompletionRequest, CompletionSession, complete,
    },
    runtime,
};
use nu_protocol::{
    BuiltinCompletion, Completion, Signature, Span, SyntaxShape, Type, Value, engine::Stack,
};
use std::{
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT: AtomicU64 = AtomicU64::new(0);
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "new-nu-completion-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        std::fs::create_dir(path.join("folder")).unwrap();
        for name in [
            "file.txt",
            ".hidden",
            "two words.txt",
            "odd'quote.txt",
            "-dash",
            "module.nu",
        ] {
            std::fs::write(path.join(name), "").unwrap();
        }
        Self(path)
    }
    fn session(&self) -> CompletionSession {
        let mut session = CompletionSession::new(&self.0);
        session.insert_command(Signature::new("cd").optional(
            "path",
            SyntaxShape::Directory,
            "directory",
        ));
        session.insert_command(Signature::new("open").required(
            "path",
            SyntaxShape::Filepath,
            "file",
        ));
        session.insert_command(Signature::new("count").required(
            "number",
            SyntaxShape::Int,
            "count",
        ));
        session.insert_command(Signature::new("str join").optional(
            "separator",
            SyntaxShape::String,
            "separator",
        ));
        session.insert_command(
            Signature::new("cmd")
                .required("first", SyntaxShape::Filepath, "file")
                .named("output", SyntaxShape::Filepath, "output", Some('o'))
                .switch("all", "all", Some('a'))
                .switch("verbose", "verbose", Some('v')),
        );
        session
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn suggestions(marked: &str, session: &CompletionSession) -> (String, Vec<CompletionCandidate>) {
    let cursor = marked.find("<TAB>").unwrap();
    let line = marked.replacen("<TAB>", "", 1);
    let candidates = complete(
        CompletionRequest {
            line: &line,
            cursor,
        },
        session,
    );
    (line, candidates)
}
fn names(candidates: &[CompletionCandidate]) -> Vec<&str> {
    candidates
        .iter()
        .map(|candidate| candidate.replacement.as_str())
        .collect()
}

#[test]
fn command_heads_complete_multiword_names_and_local_hoisted_definitions() {
    let fixture = Fixture::new();
    let session = fixture.session();
    for (source, expected, applied) in [
        ("str jo<TAB>in; print hi", "join", "str join; print hi"),
        ("str <TAB>", "join", "str join "),
        ("fo<TAB>; def foo [] {}", "foo", "foo; def foo [] {}"),
        (
            "alias short = str join; sh<TAB>",
            "short",
            "alias short = str join; short ",
        ),
    ] {
        let (line, candidates) = suggestions(source, &session);
        let candidate = candidates
            .iter()
            .find(|candidate| candidate.replacement == expected)
            .unwrap_or_else(|| panic!("{source}: {candidates:?}"));
        assert_eq!(candidate.apply(&line).unwrap(), applied);
    }
}

#[test]
fn argument_shapes_work_for_empty_slots_and_block_inappropriate_fallback() {
    let fixture = Fixture::new();
    let session = fixture.session();
    let (_, dirs) = suggestions("cd <TAB>", &session);
    assert_eq!(names(&dirs), vec!["folder/"]);
    assert_eq!(dirs[0].kind, CompletionKind::Directory);
    let (_, files) = suggestions("open fi<TAB>", &session);
    assert_eq!(names(&files), vec!["file.txt"]);
    assert!(suggestions("count <TAB>", &session).1.is_empty());
    assert!(suggestions("count 1 <TAB>", &session).1.is_empty());
}

#[test]
fn flags_preserve_long_short_names_used_flags_and_attached_value_edits() {
    let fixture = Fixture::new();
    let session = fixture.session();
    let (_, flags) = suggestions("cmd --<TAB>", &session);
    assert_eq!(names(&flags), vec!["--all", "--output", "--verbose"]);
    assert!(
        flags
            .iter()
            .all(|candidate| candidate.description.is_some())
    );
    let (_, flags) = suggestions("cmd -a --<TAB>", &session);
    assert!(!names(&flags).contains(&"--all"));
    for source in [
        "cmd --output=fi<TAB>zzz",
        "cmd --output fi<TAB>zzz",
        "cmd -o=fi<TAB>zzz",
        "cmd -ao fi<TAB>zzz",
    ] {
        let (line, candidates) = suggestions(source, &session);
        let candidate = candidates
            .iter()
            .find(|candidate| candidate.replacement == "file.txt")
            .unwrap_or_else(|| panic!("{source}: {candidates:?}"));
        assert_eq!(
            candidate.apply(&line).unwrap(),
            line.replace("fizzz", "file.txt") + " "
        );
        assert_eq!(candidate.range.end, line.len());
    }
}

#[test]
fn local_signatures_and_alias_prefix_arguments_supply_metadata() {
    let fixture = Fixture::new();
    let session = fixture.session();
    let (_, flags) = suggestions(
        "def custom [--output(-o): string, --all(-a)] {}; custom --<TAB>",
        &session,
    );
    assert_eq!(names(&flags), vec!["--all", "--output"]);
    let (_, files) = suggestions("alias short = cmd; short --output=fi<TAB>", &session);
    assert_eq!(names(&files), vec!["file.txt"]);
    let (_, values) = suggestions(
        "def custom [first: string, second: int] {}; alias short = custom prefilled; short <TAB>",
        &session,
    );
    assert!(
        values.is_empty(),
        "alias prefix occupies first positional: {values:?}"
    );
    assert!(
        suggestions("alias one = two; alias two = one; one --<TAB>", &session)
            .1
            .is_empty()
    );
}

#[test]
fn lexical_variables_obey_shadowing_initializer_visibility_and_definition_scope() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    session.insert_variable("shadow", Type::Int, None);
    let (_, candidates) = suggestions("let shadow = $<TAB>", &session);
    assert_eq!(
        candidates
            .iter()
            .find(|candidate| candidate.replacement == "$shadow")
            .unwrap()
            .description
            .as_deref(),
        Some("int")
    );
    let (_, candidates) = suggestions(
        "let outer = 1; do { let shadow = 'inner'; $<TAB> }; let later = 2",
        &session,
    );
    assert!(names(&candidates).contains(&"$outer"));
    assert!(!names(&candidates).contains(&"$later"));
    assert_eq!(
        candidates
            .iter()
            .find(|candidate| candidate.replacement == "$shadow")
            .unwrap()
            .description
            .as_deref(),
        Some("string")
    );
    let (_, candidates) = suggestions("def show [] { $<TAB> }; let later = 2", &session);
    assert!(!names(&candidates).contains(&"$later"));
    assert!(!names(&suggestions("do { let inner = 1 }; $<TAB>", &session).1).contains(&"$inner"));
}

#[test]
fn parameters_defaults_loops_and_match_arms_have_cursor_local_visibility() {
    let fixture = Fixture::new();
    let session = fixture.session();
    let (_, candidates) = suggestions(
        "def f [first: int = 1, second: int = $<TAB>, later: int = 2] {}",
        &session,
    );
    assert!(names(&candidates).contains(&"$first"));
    assert!(!names(&candidates).contains(&"$second"));
    assert!(!names(&candidates).contains(&"$later"));
    assert!(names(&suggestions("do { |param| $<TAB> }", &session).1).contains(&"$param"));
    assert!(names(&suggestions("for item in [1 2] { $<TAB> }", &session).1).contains(&"$item"));
    assert!(!names(&suggestions("for item in $<TAB> {}", &session).1).contains(&"$item"));
    assert!(
        names(&suggestions("match 1 { $matched => { $<TAB> } }", &session).1).contains(&"$matched")
    );
    let guard = names(
        &suggestions(
            "match 1 { $matched if $<TAB> == 1 => 1, $other => 2 }",
            &session,
        )
        .1,
    )
    .into_iter()
    .map(str::to_owned)
    .collect::<Vec<_>>();
    assert!(guard.iter().any(|name| name == "$matched"));
    assert!(!guard.iter().any(|name| name == "$other"));
    assert!(
        names(
            &suggestions(
                "match [1 2] { [$first ..$rest] if $<TAB> != [] => 1 }",
                &session
            )
            .1
        )
        .contains(&"$rest")
    );
    assert!(
        !names(&suggestions("match 1 { $matched if true => 1 }; $<TAB>", &session).1)
            .contains(&"$matched")
    );
}

#[test]
fn paths_quote_safely_and_preserve_existing_delimiters() {
    let fixture = Fixture::new();
    let session = fixture.session();
    for (source, expected) in [
        ("open two<TAB>", "open \"two words.txt\" "),
        ("open 'two<TAB>'", "open 'two words.txt'"),
        ("open \"two<TAB>\"", "open \"two words.txt\""),
        ("open 'odd<TAB>'", "open \"odd'quote.txt\""),
        ("open \"two<TAB>", "open \"two words.txt\""),
        ("open <TAB>", "open \"-dash\" "),
    ] {
        let (line, candidates) = suggestions(source, &session);
        assert!(
            candidates
                .iter()
                .any(|candidate| candidate.apply(&line).as_deref() == Some(expected)),
            "{source}: {candidates:?}"
        );
    }
    assert!(!names(&suggestions("open <TAB>", &session).1).contains(&".hidden"));
    assert_eq!(
        names(&suggestions("open .h<TAB>", &session).1),
        vec![".hidden"]
    );
    let (_, redirect) = suggestions("print hi o> fi<TAB>", &session);
    assert_eq!(names(&redirect), vec!["file.txt"]);
}

#[test]
fn static_and_builtin_completions_are_authoritative_even_when_empty() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let mut signature = Signature::new("choose").required("value", SyntaxShape::String, "value");
    signature.required_positional[0].completion = Some(Completion::new_list(&["first", "second"]));
    session.insert_command(signature);
    assert_eq!(
        names(&suggestions("choose f<TAB>", &session).1),
        vec!["first"]
    );
    assert!(suggestions("choose z<TAB>", &session).1.is_empty());
    let mut signature = Signature::new("empty").required("value", SyntaxShape::String, "value");
    signature.required_positional[0].completion = Some(Completion::new_list(&[]));
    session.insert_command(signature);
    assert!(suggestions("empty <TAB>", &session).1.is_empty());
    let mut signature = Signature::new("hide-env").rest("name", SyntaxShape::String, "name");
    signature.rest_positional.as_mut().unwrap().completion =
        Some(Completion::Builtin(BuiltinCompletion::EnvVar));
    session.insert_command(signature);
    session.set_environment("EXAMPLE", Value::test_string("value"));
    assert_eq!(
        names(&suggestions("hide-env EX<TAB>", &session).1),
        vec!["EXAMPLE"]
    );
}

#[test]
fn runtime_snapshot_keeps_exact_directory_hints_and_has_no_completion_side_effects() {
    let fixture = Fixture::new();
    let mut engine = runtime::default_context();
    engine.add_env_var(
        "PWD".into(),
        Value::string(fixture.0.to_string_lossy(), Span::unknown()),
    );
    engine.add_env_var("PATH".into(), Value::list(Vec::new(), Span::unknown()));
    let stack = Stack::new();
    let session = CompletionSession::from_engine(&engine, &stack).unwrap();
    let sizes = (
        engine.num_vars(),
        engine.num_decls(),
        engine.num_blocks(),
        engine.num_files(),
    );
    let generation = session.generation();
    for _ in 0..3 {
        assert_eq!(names(&suggestions("cd <TAB>", &session).1), vec!["folder/"]);
        assert!(names(&suggestions("str jo<TAB>", &session).1).contains(&"join"));
        assert!(
            suggestions("def speculative [] {}; spec<TAB>", &session)
                .1
                .iter()
                .any(|candidate| candidate.replacement == "speculative")
        );
    }
    assert!(!names(&suggestions("spec<TAB>", &session).1).contains(&"speculative"));
    assert_eq!(
        sizes,
        (
            engine.num_vars(),
            engine.num_decls(),
            engine.num_blocks(),
            engine.num_files()
        )
    );
    assert_eq!(generation, session.generation());
}

#[cfg(unix)]
#[test]
fn executable_path_and_caret_completion_use_the_session_environment() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let bin = fixture.0.join("bin");
    std::fs::create_dir(&bin).unwrap();
    std::fs::write(bin.join("fake-tool"), "").unwrap();
    std::fs::set_permissions(
        bin.join("fake-tool"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    std::fs::write(bin.join("fake-data"), "").unwrap();
    session.set_path(vec![bin]);
    assert_eq!(
        names(&suggestions("^fake-<TAB>", &session).1),
        vec!["fake-tool"]
    );
    assert!(suggestions("^str<TAB>", &session).1.is_empty());
    session.set_environment("PATH", Value::list(Vec::new(), Span::unknown()));
    assert!(suggestions("^fake-<TAB>", &session).1.is_empty());
}

#[cfg(unix)]
#[test]
fn executable_words_are_quoted_and_explicit_paths_keep_command_ownership() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let bin = fixture.0.join("bin");
    std::fs::create_dir(&bin).unwrap();
    for name in ["fake tool", "fake;tool"] {
        std::fs::write(bin.join(name), "").unwrap();
        std::fs::set_permissions(bin.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    session.set_path(vec![bin]);
    for (source, expected) in [
        ("^fake<TAB>", "^\"fake tool\" "),
        ("fake<TAB>", "^\"fake tool\" "),
        ("^./bin/fake<TAB>", "^\"./bin/fake tool\" "),
        ("^\"./bin/fake<TAB>\"", "^\"./bin/fake tool\""),
    ] {
        let (line, candidates) = suggestions(source, &session);
        assert!(
            candidates
                .iter()
                .any(|candidate| candidate.apply(&line).as_deref() == Some(expected)),
            "{source}: {candidates:?}"
        );
    }
}

#[test]
fn completed_flag_values_do_not_consume_the_next_positional_slot() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    session.insert_command(
        Signature::new("separate")
            .required("number", SyntaxShape::Int, "number")
            .named("output", SyntaxShape::Filepath, "output", Some('o')),
    );
    for source in ["separate --output=fi<TAB>", "separate --output fi<TAB>"] {
        assert_eq!(names(&suggestions(source, &session).1), ["file.txt"]);
    }
    for source in [
        "separate --output=file.txt <TAB>",
        "separate --output file.txt <TAB>",
    ] {
        assert!(suggestions(source, &session).1.is_empty(), "{source}");
    }
}

#[test]
fn path_punctuation_and_numeric_suffixes_stay_in_one_ast_word() {
    let fixture = Fixture::new();
    let session = fixture.session();
    std::fs::write(fixture.0.join("file-123.txt"), "").unwrap();
    for (source, expected) in [
        ("open fi<TAB>le.txt", "file.txt"),
        ("open file-1<TAB>23.txt", "file-123.txt"),
    ] {
        let (line, candidates) = suggestions(source, &session);
        let candidate = candidates
            .iter()
            .find(|candidate| candidate.replacement == expected)
            .unwrap_or_else(|| panic!("{source}: {candidates:?}"));
        let edited = candidate.apply(&line).unwrap();
        let analysis = new_nu_parser::completions::analyze(&edited, usize::MAX);
        let call = analysis
            .compiler
            .get_call(analysis.site.enclosing_call.unwrap());
        assert_eq!(call.parts.len(), 2);
        assert_eq!(analysis.compiler.node_as_str(call.parts[1]), expected);
    }
}
