use new_nu_parser::{
    compiler::Compiler, completions::analyze, lexer::lex, parser::Parser, repl::ReplHost,
    resolver::Resolver, runtime, source_loading, typechecker::Typechecker,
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
            "local-overlays-{}-{}",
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
fn overlays_have_explicit_actions_and_ordered_visibility() {
    assert_eq!(
        evaluate("overlay new a; def f [] {42}; overlay hide a; which f | length"),
        Value::test_int(0)
    );
    assert_eq!(
        evaluate("overlay new a; def f [] {42}; overlay hide a; overlay use a; f"),
        Value::test_int(42)
    );
    assert_eq!(
        evaluate(
            "module a {export def f [] {1}};module b {export def f [] {2}};overlay use a;overlay use b;let before = f;overlay use a;[$before (f)]"
        ),
        Value::test_list(vec![Value::test_int(2), Value::test_int(1)])
    );
    assert_eq!(
        evaluate(
            "module m {export def f [] {42};export const n = 7};overlay use m as x --prefix;[(x f) $x.n]"
        ),
        Value::test_list(vec![Value::test_int(42), Value::test_int(7)])
    );
}
#[test]
fn overlay_environment_is_activated_once_and_retained_selectively() {
    assert_eq!(
        evaluate(
            "module a {export-env {$env.OVERLAY_COUNTER = ((try {$env.OVERLAY_COUNTER} catch {0}) + 1)}};overlay use a;overlay use a;overlay hide a;overlay use a;$env.OVERLAY_COUNTER"
        ),
        Value::test_int(1)
    );
    assert_eq!(
        evaluate(
            "overlay new a;$env.OVERLAY_KEPT = 42;overlay hide a --keep-env [OVERLAY_KEPT];$env.OVERLAY_KEPT"
        ),
        Value::test_int(42)
    );
}
#[test]
fn overlays_persist_across_prompts_and_restore_hidden_names() {
    let mut host = ReplHost::new().unwrap();
    host.submit("overlay new saved; const count = 40; type N = int; def f [] {42}; alias a = echo 42; let n = 7").unwrap();
    host.submit("overlay hide saved").unwrap();
    assert!(host.engine().find_decl(b"f", &[]).is_none());
    assert!(host.submit("$count").is_err());
    assert!(host.submit("$n").is_err());
    host.submit("overlay use saved").unwrap();
    host.submit("let actual: N = a;let total = $count + 2")
        .unwrap();
    let id = StateWorkingSet::new(host.engine())
        .find_variable(b"$actual")
        .unwrap();
    assert_eq!(
        host.stack()
            .get_var(id, Span::unknown())
            .unwrap()
            .as_int()
            .unwrap(),
        42
    );
}

#[test]
fn custom_retention_errors_and_nested_visibility_are_lexical() {
    assert_eq!(
        evaluate(
            "overlay new a;const c = 42;type N = int;def f [] {42};overlay hide a --keep-custom;let x: N = f;$x"
        ),
        Value::test_int(42)
    );
    assert_eq!(
        evaluate(
            "module m {export def f [] {1}};overlay use m;def f [] {2};overlay hide m --keep-custom;which f | length"
        ),
        Value::test_int(0)
    );
    assert_eq!(
        evaluate(
            "module m {export def f [] {42}};overlay use m;do {let x = 5;overlay hide m;$x};f"
        ),
        Value::test_int(42)
    );
    assert_eq!(
        evaluate("module m {export def f [] {42}};do {overlay use m;f};which f | length"),
        Value::test_int(0)
    );
    let engine = runtime::default_context();
    for source in [
        "overlay hide zero",
        "overlay hide missing",
        "overlay new x;overlay hide x;overlay hide x",
        "module m {};overlay use m --prefix;overlay hide m;overlay use m",
        "overlay new x;overlay use x as y",
        "let x = 'a';overlay new $x",
        "overlay new x;const c = 42;overlay hide x --keep-custom;$c",
    ] {
        assert!(
            compile(source, "<overlay-errors>", &engine, &Stack::new()).is_err(),
            "{source}"
        );
    }
}
#[test]
fn file_overlays_reload_locally_and_remove_dropped_exports() {
    let files = Files::new();
    files.write(
        "m.nu",
        "export def f [] {1};export const n = 1;export-env {$env.FILE_VERSION = 1}",
    );
    let mut host = ReplHost::new().unwrap();
    host.submit(&format!("overlay use '{}' as saved", files.path("m.nu")))
        .unwrap();
    host.submit("let before = f").unwrap();
    files.write(
        "m.nu",
        "export def g [] {42};export const n = 2;export-env {$env.FILE_VERSION = 2}",
    );
    host.submit("overlay use saved;let actual = g;let number = $n")
        .unwrap();
    assert!(host.engine().find_decl(b"f", &[]).is_none());
    assert_eq!(
        host.stack()
            .get_env_var(host.engine(), "FILE_VERSION")
            .unwrap()
            .as_int()
            .unwrap(),
        2
    );
    host.submit("overlay hide saved;overlay use saved;g")
        .unwrap();
    host.submit("overlay use saved --reload;g").unwrap();
    host.submit("let visible_modules = scope modules | length")
        .unwrap();
    let count = StateWorkingSet::new(host.engine())
        .find_variable(b"$visible_modules")
        .unwrap();
    assert_eq!(
        host.stack()
            .get_var(count, Span::unknown())
            .unwrap()
            .as_int()
            .unwrap(),
        1
    );
    host.submit("overlay hide saved --keep-custom").unwrap();
    assert!(host.engine().find_decl(b"g", &[]).is_none());
}
#[test]
fn parser_editing_and_help_preserve_runtime_subcommands() {
    for source in [
        "overlay",
        "overlay new",
        "overlay use",
        "overlay hide --keep-env [",
        "overlay use x as",
    ] {
        let _ = analyze(source, source.len());
    }
    assert!(
        evaluate("overlay")
            .as_str()
            .unwrap()
            .contains("Commands for manipulating overlays")
    );
    assert_eq!(
        evaluate("overlay new a;overlay list | length"),
        Value::test_int(2)
    );
}

#[test]
fn completion_uses_cached_and_inline_overlays_without_activation() {
    let mut host = ReplHost::new().unwrap();
    host.submit(
        "module saved {export def available [] {};export-env {$env.OVERLAY_EDIT_RAN = true}}",
    )
    .unwrap();
    let line = "overlay use saved;avail";
    assert!(
        host.complete(line, line.len())
            .iter()
            .any(|c| c.replacement == "available")
    );
    assert!(
        host.stack()
            .get_env_var(host.engine(), "OVERLAY_EDIT_RAN")
            .is_none()
    );
    let line = "module local {export def public [] {}};overlay use local;pub";
    assert!(
        host.complete(line, line.len())
            .iter()
            .any(|c| c.replacement == "public")
    );
    host.submit("overlay new test_overlay;def overlay_command [] {}")
        .unwrap();
    host.submit("overlay hide test_overlay").unwrap();
    assert!(
        !host
            .complete("overlay_com", 11)
            .iter()
            .any(|c| c.replacement == "overlay_command")
    );
    let line = "overlay use test_overlay;overlay_com";
    assert!(
        host.complete(line, line.len())
            .iter()
            .any(|c| c.replacement == "overlay_command")
    );
    let line = "overlay use test_";
    assert!(
        host.complete(line, line.len())
            .iter()
            .any(|c| c.replacement == "test_overlay")
    );
}

#[test]
fn retained_exports_and_renamed_namespaces_do_not_share_bindings() {
    let mut host = ReplHost::new().unwrap();
    host.submit("module m {export const n = 42;export type N = int;export def f [] {42}};overlay use m as first --prefix;overlay use m as second --prefix;let result = [$first.n $second.n]").unwrap();
    host.submit(
        "overlay hide second;overlay hide first;overlay use first --prefix;let n = $first.n",
    )
    .unwrap();
    host.submit("overlay hide first --keep-custom;let hidden = which 'first f' | length")
        .unwrap();
    assert!(host.engine().find_decl(b"first f", &[]).is_none());
    let files = Files::new();
    files.write(
        "shared.nu",
        "export const n = 1;export module child {export def f [] {42}};export def old [] {1}",
    );
    let mut host = ReplHost::new().unwrap();
    host.submit(&format!(
        "overlay use '{}' as owner",
        files.path("shared.nu")
    ))
    .unwrap();
    host.submit("overlay new independent;use shared [n child]")
        .unwrap();
    files.write("shared.nu", "export def fresh [] {42}");
    host.submit("overlay use owner;let kept = $n;let from_child = child f")
        .unwrap();
    let id = StateWorkingSet::new(host.engine())
        .find_variable(b"$kept")
        .unwrap();
    assert_eq!(
        host.stack()
            .get_var(id, Span::unknown())
            .unwrap()
            .as_int()
            .unwrap(),
        1
    );
    host.submit("overlay hide independent;let private_number = $n")
        .unwrap_err();
    host.submit("overlay hide owner;child f").unwrap();
}
#[test]
fn cwd_file_context_exit_and_failed_compilation_preserve_scope_boundaries() {
    let files = Files::new();
    files.write("m.nu",&format!("export-env {{cd '{}';$env.OVERLAY_FILE_CONTEXT = $env.FILE_PWD}};export def f [] {{42}}",files.path("")));
    let mut host = ReplHost::new().unwrap();
    let initial = host.engine().cwd(Some(host.stack())).unwrap();
    host.submit(&format!("overlay use '{}'", files.path("m.nu")))
        .unwrap();
    assert_eq!(
        host.engine().cwd(Some(host.stack())).unwrap().as_path(),
        std::path::Path::new(&files.path(""))
    );
    host.submit("overlay hide m").unwrap();
    assert_eq!(
        host.engine().cwd(Some(host.stack())).unwrap().as_path(),
        std::path::Path::new(&files.path(""))
    );
    assert!(
        host.stack()
            .get_env_var(host.engine(), "FILE_PWD")
            .is_none()
    );
    let count = host.engine().num_decls();
    let overlays = host.engine().scope.overlays.len();
    assert!(
        host.submit("overlay new rejected;const value = 42;def nope [] {$missing}")
            .is_err()
    );
    assert_eq!(host.engine().num_decls(), count);
    assert_eq!(host.engine().scope.overlays.len(), overlays);
    assert!(host.engine().find_overlay(b"rejected").is_none());
    assert!(matches!(
        host.submit("module e {export-env {exit 7}};overlay use e")
            .unwrap(),
        new_nu_parser::repl::SubmissionOutcome::Exit { code: 7, .. }
    ));
    let _ = initial;
}

#[test]
fn completion_preserves_shadowing_custom_retention_and_nested_parameters() {
    let mut host = ReplHost::new().unwrap();
    host.submit("module m {export def origin_command [] {42}};overlay use m;def custom_command [] {};alias custom_alias = echo 42").unwrap();
    let line = "overlay hide m --keep-custom;custom_";
    let suggestions = host.complete(line, line.len());
    assert!(
        suggestions
            .iter()
            .any(|c| c.replacement == "custom_command")
    );
    assert!(suggestions.iter().any(|c| c.replacement == "custom_alias"));
    let line = "overlay hide m --keep-custom;origin_com";
    assert!(
        !host
            .complete(line, line.len())
            .iter()
            .any(|c| c.replacement == "origin_command")
    );
    let line = "def local [parameter: int] {overlay new inside; $para";
    assert!(
        host.complete(line, line.len())
            .iter()
            .any(|c| c.replacement == "$parameter")
    );
}

#[test]
fn persisted_environment_reactivation_does_not_rerun_export_blocks() {
    let mut host = ReplHost::new().unwrap();
    host.submit(
        "module m {export-env {$env.ONCE_COUNT = ((try {$env.ONCE_COUNT} catch {0}) + 1)}}",
    )
    .unwrap();
    host.submit("overlay use m").unwrap();
    host.submit("overlay use m").unwrap();
    host.submit("overlay hide m").unwrap();
    host.submit("overlay use m").unwrap();
    assert_eq!(
        host.stack()
            .get_env_var(host.engine(), "ONCE_COUNT")
            .unwrap()
            .as_int()
            .unwrap(),
        1
    );
    host.submit("overlay use m --reload").unwrap();
    assert_eq!(
        host.stack()
            .get_env_var(host.engine(), "ONCE_COUNT")
            .unwrap()
            .as_int()
            .unwrap(),
        2
    );
}

#[test]
fn prefixed_file_constants_are_valid_captures_in_typed_definitions() {
    let files = Files::new();
    files.write("mod.nu","export const base = 40; export type N = int; export def add [n: N] { $base + $n }; export-env {$env.FROM_LOCAL_MODULE = 42}");
    let source = format!(
        "overlay use '{}' as test_overlay --prefix;test_overlay add 2",
        files.path("mod.nu")
    );
    assert_eq!(evaluate(&source), Value::test_int(42));
    let engine = runtime::default_context();
    let compiler = compile(&source, "<prefixed-file>", &engine, &Stack::new()).unwrap();
    let resolved: std::collections::HashSet<_> =
        compiler.var_resolution.values().copied().collect();
    assert_eq!(
        resolved.len(),
        compiler.variables.len(),
        "namespace preparation must not orphan a variable slot"
    );
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_new-nu-parser"))
        .args(["-c", &source])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "42");
}
