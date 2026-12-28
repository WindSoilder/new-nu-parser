use new_nu_parser::{
    compiler::Compiler,
    completions::analyze,
    lexer::lex,
    parser::Parser,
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
fn inline_modules_have_explicit_exports_and_environment_activation() {
    assert_eq!(
        evaluate(
            "module a { const hidden = 40; export const n = 2; export def f [] { $hidden + $n }; export-env { $env.LOCAL_MOD = 42 } }; use a f; [(f) $env.LOCAL_MOD]"
        ),
        Value::test_list(vec![Value::test_int(42), Value::test_int(42)])
    );
    assert_eq!(
        evaluate("module a { export const n = 42 }; use a; $a.n"),
        Value::test_int(42)
    );
    assert_eq!(
        evaluate(
            "module a { export def main [] { 42 }; export def other [] { 7 } }; use a *; [(a) (other)]"
        ),
        Value::test_list(vec![Value::test_int(42), Value::test_int(7)])
    );
}
#[test]
fn module_types_nested_imports_and_reexports() {
    assert_eq!(
        evaluate(
            "module a {export module b {export const n = 1};export module c {export const n = 2}};use a *;[$b.n $c.n]"
        ),
        Value::test_list(vec![Value::test_int(1), Value::test_int(2)])
    );
    assert_eq!(
        evaluate(
            "module a { export type N = int; export module b { export def f [] { 42 } } }; use a [N b]; let x: N = b f; $x"
        ),
        Value::test_int(42)
    );
    assert_eq!(
        evaluate("module a { export def f [] { 42 } }; module b { export use a f }; use b f; f"),
        Value::test_int(42)
    );
    assert_eq!(evaluate("export def f [] { 42 }; f"), Value::test_int(42));
}
#[test]
fn file_modules_use_local_loader() {
    let files = Files::new();
    files.write("m.nu","export const n = 40; export def f [x: int] { $n + $x }; export-env {$env.LOCAL_FILE_MOD = 1}");
    assert_eq!(
        evaluate(&format!(
            "use '{}' [f n]; [(f 2) $n $env.LOCAL_FILE_MOD]",
            files.path("m.nu")
        )),
        Value::test_list(vec![
            Value::test_int(42),
            Value::test_int(40),
            Value::test_int(1)
        ])
    );
}
#[test]
fn modules_persist_across_submissions() {
    let mut host = ReplHost::new().unwrap();
    host.submit("module a { export const n = 40; export type N = int; export def f [x: N] { $n + $x }; export-env { $env.LOCAL_MOD_PERSIST = 1 } }").unwrap();
    host.submit("use a [f n N]").unwrap();
    let output = host
        .submit("let x: N = f 2; [$x $n $env.LOCAL_MOD_PERSIST]")
        .unwrap();
    assert!(matches!(output, SubmissionOutcome::Executed { .. }));
    host.submit("hide a").unwrap();
    assert!(host.submit("let hidden_type: N = 1").is_err());
    host.submit("use a N;type N = string;hide a;let own_type: N = 'kept'")
        .unwrap();
}

#[test]
fn hide_is_lexical_and_module_handles_remain_available() {
    assert_eq!(
        evaluate(
            "module a {export module b {export def f [] {42}}};use a *;hide a;which 'b f' | length"
        ),
        Value::test_int(0)
    );
    assert_eq!(
        evaluate("def length [] { 99 }; do { hide length; [1 2] | length }; [1 2] | length"),
        Value::test_int(99)
    );
    assert_eq!(
        evaluate(
            "module a { export def f [] { 42 }; export const c = 7 }; use a f; hide a; use a f; f"
        ),
        Value::test_int(42)
    );
    assert_eq!(
        evaluate("module a { export def f [] { 42 } }; use a f; hide a f; f"),
        Value::test_int(42)
    );
    assert_eq!(
        evaluate("module a { export const c = 7 }; use a c; hide c; $c"),
        Value::test_int(7)
    );
    let engine = runtime::default_context();
    assert!(
        compile(
            "module a {export const c = 42}; hide a; $a",
            "<test>",
            &engine,
            &Stack::new()
        )
        .is_err()
    );
    assert!(
        compile(
            "module a {export type N = int}; use a N; hide a; let x: N = 1",
            "<test>",
            &engine,
            &Stack::new()
        )
        .is_err()
    );
}
#[test]
fn exported_and_committed_aliases_execute_local_prefix_ir() {
    assert_eq!(
        evaluate("module a { export alias p = echo 40 }; use a; a p 2 | math sum"),
        Value::test_int(42)
    );
    let mut host = ReplHost::new().unwrap();
    host.submit("const base = 40; alias ap = echo $base")
        .unwrap();
    host.submit("let actual = ap 2 | math sum").unwrap();
    assert_eq!(
        host.stack()
            .get_var(
                StateWorkingSet::new(host.engine())
                    .find_variable(b"$actual")
                    .unwrap(),
                Span::unknown()
            )
            .unwrap()
            .as_int()
            .unwrap(),
        42
    );
    host.submit(
        "def --env update [n: int] { $env.ALIAS_ENV = $n }; alias update_alias = update 42",
    )
    .unwrap();
    host.submit("update_alias").unwrap();
    assert_eq!(
        host.stack()
            .get_env_var(host.engine(), "ALIAS_ENV")
            .unwrap()
            .as_int()
            .unwrap(),
        42
    );
    host.submit("module m {export alias q = echo 42}").unwrap();
    host.submit("use m q").unwrap();
    host.submit("let from_module = q").unwrap();
}
#[test]
fn editing_and_cached_completion_have_no_module_side_effects() {
    for source in [
        "module m {",
        "module",
        "export",
        "export-env {",
        "use m [",
        "hide m",
        "export def",
    ] {
        let _ = analyze(source, source.len());
    }
    let mut host = ReplHost::new().unwrap();
    let line = "module local {export def public [] {};def private [] {}}; use local public; pub";
    assert!(
        host.complete(line, line.len())
            .iter()
            .any(|c| c.replacement == "public")
    );
    assert!(
        !host
            .complete(line, line.len())
            .iter()
            .any(|c| c.replacement == "private")
    );
    let line = "module local {export def public [] {};export const count = 1}; use local pu";
    assert!(
        host.complete(line, line.len())
            .iter()
            .any(|c| c.replacement == "public")
    );
    host.submit(
        "module saved {export def available [] {}; export-env {$env.EDIT_MODULE_RAN = true}}",
    )
    .unwrap();
    let gap = "use saved ";
    assert!(
        host.complete(gap, gap.len())
            .iter()
            .any(|c| c.replacement == "available")
    );
    let line = "use saved available; avail";
    assert!(
        host.complete(line, line.len())
            .iter()
            .any(|c| c.replacement == "available")
    );
    assert!(
        host.stack()
            .get_env_var(host.engine(), "EDIT_MODULE_RAN")
            .is_none()
    );
    assert!(host.engine().find_decl(b"available", &[]).is_none());
}
#[test]
fn export_environment_and_invalid_module_contexts_are_explicit() {
    assert_eq!(
        evaluate("export-env {$env.DIRECT_EXPORT = 42}; $env.DIRECT_EXPORT"),
        Value::test_int(42)
    );
    assert_eq!(
        evaluate(
            "module a {export-env {$env.EXPORT_FIRST = 40}; export-env {$env.EXPORT_SECOND = $env.EXPORT_FIRST + 2}}; use a []; $env.EXPORT_SECOND"
        ),
        Value::test_int(42)
    );
    assert_eq!(
        evaluate("module a {export def f [] {42}};use a f;hide a;which f | length"),
        Value::test_int(0)
    );
    let engine = runtime::default_context();
    for source in [
        "module a {let x = 42}",
        "module a {export alias main = echo 42}",
        "module a {export def f [] {42}};use a private",
        "use future; module future {}",
    ] {
        assert!(
            compile(source, "<invalid-module>", &engine, &Stack::new()).is_err(),
            "{source}"
        );
    }
}

#[test]
fn file_modules_preserve_context_and_private_runtime_lookup_at_later_prompts() {
    let files = Files::new();
    files.write("lib/mod.nu","def private [] { 42 }; export type N = int; export-env {$env.MODULE_DIRECTORY = $env.FILE_PWD; $env.MODULE_PRIVATE = (which private | length)}; export def f [] { private }");
    let mut host = ReplHost::new().unwrap();
    host.submit(&format!("module '{}'", files.path("lib")))
        .unwrap();
    assert!(host.engine().find_decl(b"private", &[]).is_none());
    assert!(
        host.stack()
            .get_env_var(host.engine(), "MODULE_DIRECTORY")
            .is_none()
    );
    host.submit("use lib [N f]").unwrap();
    assert_eq!(
        host.stack()
            .get_env_var(host.engine(), "MODULE_PRIVATE")
            .unwrap()
            .as_int()
            .unwrap(),
        1
    );
    assert_eq!(
        host.stack()
            .get_env_var(host.engine(), "MODULE_DIRECTORY")
            .unwrap()
            .as_str()
            .unwrap(),
        files.path("lib")
    );
    host.submit("type Text = string; let result: N = f; let word: Text = 'ok'")
        .unwrap();
    assert!(
        host.stack()
            .get_env_var(host.engine(), "FILE_PWD")
            .is_none()
    );
}
#[test]
fn failed_imports_are_transactional_and_module_cycles_use_the_bounded_loader() {
    let files = Files::new();
    files.write("a.nu", "use b.nu; export def a [] {1}");
    files.write("b.nu", "use a.nu; export def b [] {2}");
    let engine = runtime::default_context();
    assert!(
        compile(
            &format!("use '{}'", files.path("a.nu")),
            "<cycle>",
            &engine,
            &Stack::new()
        )
        .err()
        .unwrap()
        .contains("Circular")
    );
    let mut host = ReplHost::new().unwrap();
    let count = host.engine().num_modules();
    let decls = host.engine().num_decls();
    assert!(host.submit("module rejected { export const n = 42; export def f [] { $missing } }; alias rejected_alias = echo 42; use rejected *").is_err());
    assert_eq!(host.engine().num_modules(), count);
    assert_eq!(host.engine().num_decls(), decls);
    assert!(host.engine().find_module(b"rejected", &[]).is_none());
    assert!(host.engine().find_decl(b"rejected_alias", &[]).is_none());
}
#[test]
fn hidden_imports_restore_lexically_and_alias_prefixes_use_captured_values_and_input() {
    assert_eq!(
        evaluate("module a {export def f [] {42}};use a f;hide a;do {use a f;f};which f | length"),
        Value::test_int(0)
    );
    let mut host = ReplHost::new().unwrap();
    host.submit("alias input_alias = echo ($in.a + 2)").unwrap();
    host.submit("let input_result = {a:40} | input_alias")
        .unwrap();
    let variable = StateWorkingSet::new(host.engine())
        .find_variable(b"$input_result")
        .unwrap();
    assert_eq!(
        host.stack()
            .get_var(variable, Span::unknown())
            .unwrap()
            .as_int()
            .unwrap(),
        42
    );
    host.submit("alias external_alias = ^sh -c").unwrap();
    host.submit("external_alias 'exit 0'").unwrap();
    assert!(host.submit("external_alias 'exit 9'").is_err());
}
#[test]
fn module_exports_preserve_literals_flags_and_head_environment_semantics() {
    assert_eq!(
        evaluate("module r#'raw-name'# {export const $n = 42}; use r#'raw-name'#; $raw_name.n"),
        Value::test_int(42)
    );
    assert_eq!(
        evaluate("type N = int;def N [] {99};hide N;let x: N = 42;$x"),
        Value::test_int(42)
    );
    assert_eq!(evaluate("hide missing_name;42"), Value::test_int(42));
    let mut host = ReplHost::new().unwrap();
    host.submit("module a {export-env {$env.HEAD_ENV = 1};export module b {export-env {$env.CHILD_ENV = 2};export def f [] {42}}};use a b f").unwrap();
    assert_eq!(
        host.stack()
            .get_env_var(host.engine(), "HEAD_ENV")
            .unwrap()
            .as_int()
            .unwrap(),
        1
    );
    assert!(
        host.stack()
            .get_env_var(host.engine(), "CHILD_ENV")
            .is_none()
    );
    assert!(
        evaluate("export --help")
            .as_str()
            .unwrap()
            .contains("Export definitions")
    );
}
#[test]
fn file_modules_prefer_builtins_over_caller_overrides() {
    let files = Files::new();
    files.write("m.nu", "export def count [] {[1 2] | length}");
    assert_eq!(
        evaluate(&format!(
            "def length [] {{99}};use '{}' count;count",
            files.path("m.nu")
        )),
        Value::test_int(2)
    );
    let mut host = ReplHost::new().unwrap();
    host.submit("def length [] {99}").unwrap();
    host.submit(&format!(
        "use '{}' count;let from_file = count",
        files.path("m.nu")
    ))
    .unwrap();
    let variable = StateWorkingSet::new(host.engine())
        .find_variable(b"$from_file")
        .unwrap();
    assert_eq!(
        host.stack()
            .get_var(variable, Span::unknown())
            .unwrap()
            .as_int()
            .unwrap(),
        2
    );
}
