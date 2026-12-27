use new_nu_parser::{
    compiler::Compiler, lexer::lex, modules, parser::Parser, resolver::Resolver, runtime,
    typechecker::Typechecker,
};
use nu_protocol::{
    PipelineData, Span, Value,
    debugger::WithoutDebug,
    engine::{EngineState, Stack, StateWorkingSet},
};
use std::path::{Path, PathBuf};

fn frontend(source: &str, file: &Path, engine: &EngineState) -> Compiler {
    let mut c = Compiler::with_engine(engine);
    c.add_file(&file.to_string_lossy(), source.as_bytes());
    let (tokens, error) = lex(source.as_bytes(), 0);
    assert!(error.is_ok(), "{error:?}");
    c = Parser::new(c, tokens).parse();
    c = modules::prepare_with_engine(c, &[], file.parent().unwrap(), engine);
    if c.errors.is_empty() {
        let mut r = Resolver::new(&c);
        r.resolve();
        c.merge_name_bindings(r.to_name_bindings());
    }
    if c.errors.is_empty() {
        let mut t = Typechecker::new(&c);
        t.typecheck();
        c.merge_types(t.to_types());
    }
    c
}
fn execute(
    source: &str,
    file: &Path,
    upstream: bool,
    mut engine: EngineState,
) -> Result<Value, String> {
    engine.add_env_var(
        "PWD".into(),
        Value::string(file.parent().unwrap().to_string_lossy(), Span::unknown()),
    );
    let mut stack = Stack::new().collect_value();
    let data = if upstream {
        let mut ws = StateWorkingSet::new(&engine);
        ws.files = nu_protocol::engine::FileStack::with_file(file.to_path_buf());
        let block = nu_parser::parse(
            &mut ws,
            Some(&file.to_string_lossy()),
            source.as_bytes(),
            false,
        );
        if !ws.parse_errors.is_empty() {
            return Err(format!("{:?}", ws.parse_errors));
        }
        engine.merge_delta(ws.render()).unwrap();
        nu_engine::eval_block::<WithoutDebug>(&engine, &mut stack, &block, PipelineData::empty())
            .map_err(|e| e.to_string())?
    } else {
        let c = frontend(source, file, &engine);
        if !c.errors.is_empty() {
            return Err(format!("{:?}", c.errors));
        }
        runtime::evaluate(
            &c,
            c.root.unwrap(),
            &mut engine,
            &mut stack,
            PipelineData::empty(),
        )
        .map_err(|e| e.to_string())?
    };
    nu_protocol::process::check_exit_status_future(data.exit).map_err(|e| e.to_string())?;
    data.body
        .into_value(Span::unknown())
        .map_err(|e| e.to_string())
}
fn agrees(source: &str, file: &Path) {
    let engine = runtime::default_context();
    let ours =
        execute(source, file, false, engine.clone()).unwrap_or_else(|e| panic!("{source}: {e}"));
    let oracle =
        execute(source, file, true, engine).unwrap_or_else(|e| panic!("oracle {source}: {e}"));
    assert_eq!(ours, oracle, "{source}");
}
fn fixture() -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "new-nu-module-fixture-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn inline_modules_use_real_lexical_exports_and_constants() {
    let file = Path::new("/tmp/local-module-tests.nu");
    for source in [
        "module m { export def f [] { 3 } }; use m; m f",
        "module m { export def main [] { 3 } }; use m; m",
        "module m { export def main [] { 3 } }; use m *; m",
        "module m { export def main [] { 3 } }; use m main; m",
        "module m { def helper [] { 3 }; export def f [] { helper } }; use m f; f",
        "module m { export def f [] { helper }; def helper [] { 3 } }; use m f; f",
        "module m { export const x = 3; export def f [] { $x } }; use m *; [$x (f)]",
        "module m { export const x = 3 }; use m; $m.x",
        "module m { export const x = 3; export def f [y = $x] { $y } }; use m f; f",
        "module a { export def f [] { 4 } }; module b { export use a f }; use b f; f",
        "module a { export def f [] { 4 } }; module b { export use a }; use b; b a f",
        "module m { export module sub { export def f [] { 4 } } }; use m sub f; f",
        "module m { export alias hi = echo hello }; use m hi; hi world",
        "module m { export-env { $env.NEW_NU_MODULE = 4 } }; use m []; $env.NEW_NU_MODULE",
        "let outer = 4; module m { export def f [] { $outer } }; use m f; f",
        "module m { export-env { $env.NEW_NU_MODULE = 1; error make {msg: 'failed'} } }; try { use m [] }; $env.NEW_NU_MODULE?",
        "module m { export-env { $env.NEW_NU_MODULE = 1 }; export-env { $env.NEW_NU_MODULE += 2 } }; use m []; $env.NEW_NU_MODULE",
        "source null; source-env null; use null; 3",
        "module a { export const x = 3 }; module b { export use a }; use b; $b.a.x",
    ] {
        agrees(source, file);
    }
}
#[test]
fn constants_and_defaults_use_only_const_capable_native_commands() {
    let file = Path::new("/tmp/local-constant-tests.nu");
    for source in [
        "const n = 2 + 3; $n",
        "const n = ([1 2 3] | math sum); def f [x = $n] { $x }; f",
        "const os = if $nu.os-info.name == 'windows' { 'nul' } else { '/dev/null' }; $os",
        "const data = {a: [1 2]}; $data.a.1",
        "const table = [[a b]; [1 2] [3 4]]; $table",
        "const value = ('abcd' | str substring 0..1); $value",
        "const a = 3; const b = $a + 1; module m { export const c = $b * 2 }; use m c; $c",
        r#"const n = 2; const text = $"hello\n($n)\t"; $text"#,
    ] {
        agrees(source, file);
    }
    for source in [
        "const n = (random int); $n",
        "let x = 2; const n = $x; $n",
        "let x = 2; def f [y = $x] { $y }; f",
    ] {
        let engine = runtime::default_context();
        assert!(
            execute(source, file, false, engine.clone()).is_err(),
            "{source}"
        );
        assert!(
            execute(source, file, true, engine).is_err(),
            "oracle {source}"
        );
    }
}

#[test]
fn constant_paths_and_path_self_use_the_importing_file_and_final_bindings() {
    let dir = fixture();
    let file = dir.join("main.nu");
    std::fs::write(
        dir.join("dep.nu"),
        "export const x = 7; export def value [] { $x }",
    )
    .unwrap();
    std::fs::write(dir.join("env.nu"), "$env.PREPARED_PATH = $env.CURRENT_FILE").unwrap();
    for source in [
        "const p = 'dep.nu'; use $p value; value",
        "const p = 'dep.nu'; use $p value; use $p x; [$x (value)]",
        "const dir = path self .; const p = ($dir | path join 'dep.nu'); use $p value; value",
        "const p = 'env.nu'; source-env $p; $env.PREPARED_PATH",
        "const p = null; source $p; source-env $p; use $p; 3",
        "const p = 'dep.nu'; {const p = null; use $p}; use $p value; value",
        "const p = (if $nu.os-info.name == 'windows' { 'dep.nu' } else { 'dep.nu' }); use $p x; $x",
    ] {
        agrees(source, &file);
    }
    for source in [
        "let p = 'dep.nu'; use $p value",
        "const p = (random int); use $p",
        "def path [] {'dep.nu'}; const p = (path self); use $p value",
    ] {
        assert!(
            execute(source, &file, false, runtime::default_context()).is_err(),
            "{source}"
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn keyword_prefixes_remain_whole_command_words() {
    agrees(
        "def module-not-found-error [] {1}; def alias-not-found-error [] {2}; def extern-not-found-error [] {3}; def for-each [] {4}; [(module-not-found-error) (alias-not-found-error) (extern-not-found-error) (for-each)]",
        Path::new("/tmp/local-keyword-prefixes.nu"),
    );
}

#[test]
fn attached_switch_values_preserve_flags_positional_arguments_and_effects() {
    let file = Path::new("/tmp/local-attached-switches.nu");
    for source in [
        "def f [--enabled(-e) value: int] {[$enabled $value]}; f --enabled=false 3",
        "def f [--enabled(-e) value: int] {[$enabled $value]}; f --enabled=true 3",
        "let yes = true; def f [--enabled value: int] {[$enabled $value]}; f --enabled=$yes 3",
        "do --ignore-errors=false {3}",
        "do --ignore-errors=true {error make {msg: fail}}",
        "const x = ('abcd' | str substring --utf-8-bytes=true 0..1); $x",
        "mut xs = []; def f [--enabled x] {[$enabled $x]}; let result = (f --enabled=($xs = $xs ++ [1]; false) ($xs = $xs ++ [2]; 3)); [$result $xs]",
    ] {
        agrees(source, file);
    }
    for source in [
        "def f [--enabled] {$enabled}; f --enabled=3",
        "do --ignore-errors=3 {1}",
        "def f [--enabled(-e)] {$enabled}; f -e=true",
    ] {
        assert!(
            execute(source, file, false, runtime::default_context()).is_err(),
            "{source}"
        );
    }
}

#[test]
fn local_and_imported_attribute_aliases_execute_const_targets() {
    let file = Path::new("/tmp/local-attribute-aliases.nu");
    let testing = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../nushell/crates/nu-std/std/testing")
        .canonicalize()
        .unwrap();
    for source in [
        "alias 'attr mark' = echo; @mark\ndef f [] {1}; f".to_owned(),
        "const n = 4; alias 'attr mark' = echo prefix; @mark $n\ndef f [] {1}; f".to_owned(),
        format!("use '{}' *; @test\ndef f [] {{1}}; f", testing.display()),
        "alias 'attr category' = echo; @category testing\ndef f [] {1}; f".to_owned(),
        "@example 'table' {f} --result [[a b];[1 2]]\ndef f [] {[[a b];[1 2]]}; f".to_owned(),
    ] {
        agrees(&source, file);
    }
    let source = format!("use '{}' *; @test\ndef f [] {{1}}", testing.display());
    let mut engine = runtime::default_context();
    let c = frontend(&source, file, &engine);
    assert!(c.errors.is_empty(), "{:?}", c.errors);
    let mut ws = StateWorkingSet::new(&engine);
    runtime::compile(&c, c.root.unwrap(), &mut ws).unwrap();
    engine.merge_delta(ws.render()).unwrap();
    let command = engine.get_decl(engine.find_decl(b"f", &[]).unwrap());
    assert!(
        command
            .attributes()
            .iter()
            .any(|(name, value)| name == "test" && value.as_str() == Ok(""))
    );
}
#[test]
fn files_directories_sources_and_cycles_preserve_source_ownership() {
    let dir = fixture();
    std::fs::create_dir(dir.join("nested")).unwrap();
    std::fs::write(
        dir.join("nested/helper.nu"),
        "export const n = 4; export def f [] { $n }",
    )
    .unwrap();
    std::fs::write(
        dir.join("nested/mod.nu"),
        "export use helper.nu f; export def main [] { f }",
    )
    .unwrap();
    std::fs::write(
        dir.join("source.nu"),
        "const offset = 2; def sourced [x: int] { $x + $offset }; $env.NEW_NU_SOURCE = 5",
    )
    .unwrap();
    std::fs::write(dir.join("env.nu"),"def local [] { 1 }; let private = 3; $env.NEW_NU_SOURCE = $env.FILE_PWD; $env.NEW_NU_CURRENT = $env.CURRENT_FILE").unwrap();
    let file = dir.join("main.nu");
    for source in [
        "use nested; [(nested) (nested f)]",
        "use nested/mod.nu f; f",
        "use nested []; use nested f; f",
        "source source.nu; [(sourced 3) $env.NEW_NU_SOURCE]",
        "source-env env.nu; [$env.NEW_NU_SOURCE $env.NEW_NU_CURRENT $env.FILE_PWD? $env.CURRENT_FILE?]",
    ] {
        agrees(source, &file);
    }
    assert!(
        !frontend(
            "source-env env.nu; $private",
            &file,
            &runtime::default_context()
        )
        .errors
        .is_empty()
    );
    std::fs::write(dir.join("a.nu"), "use b.nu *; export def a [] { 1 }").unwrap();
    std::fs::write(dir.join("b.nu"), "use a.nu *; export def b [] { 2 }").unwrap();
    for source in ["use missing.nu", "use nested missing", "use a.nu *"] {
        let c = frontend(source, &file, &runtime::default_context());
        assert!(!c.errors.is_empty(), "{source}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}
#[test]
fn private_exports_and_invalid_modules_are_rejected() {
    for source in [
        "module m { def hidden [] { 1 } }; use m hidden",
        "module m { export const x = 2 }; use m missing",
        "module m { 3 }; use m",
    ] {
        let file = Path::new("/tmp/local-invalid-module.nu");
        let engine = runtime::default_context();
        assert!(
            execute(source, file, false, engine.clone()).is_err(),
            "{source}"
        );
        assert!(
            execute(source, file, true, engine).is_err(),
            "oracle {source}"
        );
    }
}

#[test]
fn standard_math_constants_and_real_theme_execute_through_local_imports() {
    let repository = Path::new(env!("CARGO_MANIFEST_DIR"));
    let std_math = repository
        .join("../nushell/crates/nu-std/std/math/mod.nu")
        .canonicalize()
        .unwrap();
    let file = Path::new("/tmp/local-real-module-tests.nu");
    agrees(
        &format!("use '{}'; [$mod.PI $mod.TAU]", std_math.display()),
        file,
    );
    agrees(
        &format!(
            "use '{}'; [$math.PI $math.TAU]",
            std_math.parent().unwrap().display()
        ),
        file,
    );
    agrees(
        &format!("use '{}' [PI PHI]; [$PI $PHI]", std_math.display()),
        file,
    );
    let theme = repository.join("../nu_scripts/themes/nu-themes/catppuccin-mocha.nu");
    if theme.is_file() {
        let theme = theme.canonicalize().unwrap();
        agrees(
            &format!(
                "use '{}'; let theme = catppuccin-mocha; [$theme.separator (do $theme.filesize 512b)]",
                theme.display()
            ),
            file,
        );
    }
}

#[test]
fn standard_assert_imports_and_checks_success_and_failure() {
    let module = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../nushell/crates/nu-std/std/assert")
        .canonicalize()
        .unwrap();
    let file = Path::new("/tmp/local-real-assert-tests.nu");
    for body in [
        "assert equal 1 1; 'ok'",
        "assert not equal 1 2; 'ok'",
        "assert length [1 2] 2; 'ok'",
        "assert str contains 'hello world' 'world'; 'ok'",
        "try { assert equal 1 2; false } catch { true }",
        "try { assert false 'expected failure'; false } catch { $in.msg == 'expected failure' }",
    ] {
        agrees(&format!("use '{}'; {body}", module.display()), file);
    }
}

#[test]
fn standard_util_imports_real_constants_table_examples_and_commands() {
    let module = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../nushell/crates/nu-std/std/util")
        .canonicalize()
        .unwrap();
    let file = Path::new("/tmp/local-real-util-tests.nu");
    agrees(&format!("use '{}' *; null-device", module.display()), file);
}

#[test]
fn registered_module_metadata_can_be_imported_in_a_later_submission() {
    let mut engine = runtime::default_context();
    let file = Path::new("/tmp/local-module-persistence.nu");
    let source = "module m { export const x = 3; export def f [n: int = 2] { $x + $n }; export-env { $env.NEW_NU_PERSISTED = 7 } }; module unsupported {export alias a = echo 3; export type T = int}";
    let c = frontend(source, file, &engine);
    assert!(c.errors.is_empty(), "{:?}", c.errors);
    let mut ws = StateWorkingSet::new(&engine);
    runtime::compile(&c, c.root.unwrap(), &mut ws).unwrap();
    engine.merge_delta(ws.render()).unwrap();
    assert!(engine.find_module(b"m", &[]).is_some());
    for (source, expected) in [
        ("use m f; f 4", Value::test_int(7)),
        ("use m x; $x", Value::test_int(3)),
        ("use m; $m.x", Value::test_int(3)),
        ("use m []; $env.NEW_NU_PERSISTED", Value::test_int(7)),
    ] {
        assert_eq!(
            execute(source, file, false, engine.clone())
                .unwrap_or_else(|e| panic!("{source}: {e}")),
            expected,
            "{source}"
        );
    }
    for source in ["use unsupported a", "use unsupported T"] {
        assert!(
            execute(source, file, false, engine.clone())
                .unwrap_err()
                .contains("Persisted"),
            "{source}"
        );
    }
}
