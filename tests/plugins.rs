#![cfg(feature = "plugin")]

use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

use new_nu_parser::{
    compiler::Compiler, lexer::lex, parser::Parser, plugins, resolver::Resolver, runtime,
    typechecker::Typechecker,
};
use nu_protocol::{
    PipelineData, PluginIdentity, PluginMetadata, PluginRegistryFile, PluginRegistryItem,
    PluginSignature, Span, Value,
    engine::{EngineState, Stack},
};

struct TempRegistry(PathBuf);

impl TempRegistry {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "new-nu-parser-plugin-registry-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).expect("temporary registry directory");
        Self(path)
    }

    fn path(&self) -> PathBuf {
        self.0.join("plugins.msgpackz")
    }

    fn write(&self, entries: Vec<PluginRegistryItem>) {
        let mut registry = PluginRegistryFile::default();
        registry.plugins = entries;
        registry
            .write_to(File::create(self.path()).unwrap(), None)
            .unwrap();
    }

    fn entry(&self, name: &str) -> PluginRegistryItem {
        let identity = PluginIdentity::new(self.0.join(format!("nu_plugin_{name}")), None).unwrap();
        PluginRegistryItem::new(
            &identity,
            PluginMetadata::new().with_version("test"),
            vec![PluginSignature::build(format!("{name} command"))],
        )
    }
}

impl Drop for TempRegistry {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn evaluate(source: &str, engine: &mut EngineState, stack: &mut Stack) -> Value {
    let mut compiler = Compiler::with_engine(engine);
    compiler.add_file("plugin-test.nu", source.as_bytes());
    let (tokens, error) = lex(source.as_bytes(), 0);
    assert!(error.is_ok(), "{error:?}");
    compiler = Parser::new(compiler, tokens).parse();
    assert!(compiler.errors.is_empty(), "{:?}", compiler.errors);
    let mut resolver = Resolver::new(&compiler);
    resolver.resolve();
    compiler.merge_name_bindings(resolver.to_name_bindings());
    assert!(compiler.errors.is_empty(), "{:?}", compiler.errors);
    let mut checker = Typechecker::new(&compiler);
    checker.typecheck();
    compiler.merge_types(checker.to_types());
    assert!(compiler.errors.is_empty(), "{:?}", compiler.errors);
    runtime::evaluate(
        &compiler,
        compiler.root.unwrap(),
        engine,
        stack,
        PipelineData::empty(),
    )
    .unwrap()
    .body
    .into_value(Span::unknown())
    .unwrap()
}

#[test]
fn context_registers_plugin_management_commands() {
    let engine = runtime::default_context();
    for name in [
        "plugin",
        "plugin add",
        "plugin list",
        "plugin rm",
        "plugin stop",
        "plugin use",
    ] {
        assert!(engine.find_decl(name.as_bytes(), &[]).is_some(), "{name}");
    }
}

#[test]
fn registry_import_exposes_cached_signatures_without_spawning_a_process() {
    let temp = TempRegistry::new();
    temp.write(vec![temp.entry("cached")]);
    let mut engine = runtime::default_context();
    let commands = plugins::load_registry(&mut engine, temp.path()).unwrap();
    assert_eq!(commands, ["cached command"]);
    let id = engine.find_decl(b"cached command", &[]).unwrap();
    assert!(engine.get_decl(id).is_plugin());
    assert_eq!(engine.plugin_path.as_deref(), Some(temp.path().as_path()));
    assert_eq!(engine.plugins().len(), 1);
    assert!(!engine.plugins()[0].is_running());
    assert_eq!(engine.plugins()[0].identity().name(), "cached");
    let compiler = Compiler::with_engine(&engine);
    let local = compiler.find_builtin(b"cached command").unwrap();
    assert_eq!(compiler.runtime_commands[&local], id);
    plugins::stop_plugins(&engine).unwrap();
}

#[test]
fn registry_failure_does_not_merge_earlier_prepared_entries() {
    let temp = TempRegistry::new();
    let mut bad = temp.entry("bad");
    bad.filename = temp.0.join("invalid-plugin-filename");
    temp.write(vec![temp.entry("good"), bad]);
    let mut engine = runtime::default_context();
    let before = engine.num_decls();
    assert!(plugins::load_registry(&mut engine, temp.path()).is_err());
    assert_eq!(engine.num_decls(), before);
    assert!(engine.find_decl(b"good command", &[]).is_none());
    assert!(engine.plugins().is_empty());
    assert!(engine.plugin_path.is_none());
}

#[test]
fn registry_reader_distinguishes_empty_missing_and_corrupt_files() {
    let temp = TempRegistry::new();
    assert!(plugins::read_registry(&temp.path(), None).is_err());
    fs::write(temp.path(), []).unwrap();
    assert!(
        plugins::read_registry(&temp.path(), None)
            .unwrap()
            .plugins
            .is_empty()
    );
    fs::write(temp.path(), b"this is not a plugin registry").unwrap();
    assert!(plugins::read_registry(&temp.path(), Some(Span::new(3, 9))).is_err());
}

#[test]
fn options_select_a_new_registry_without_creating_it() {
    let temp = TempRegistry::new();
    let mut engine = runtime::default_context();
    plugins::PluginOptions {
        registry: Some(temp.path()),
        ..Default::default()
    }
    .initialize(&mut engine, &mut Stack::new())
    .unwrap();
    assert_eq!(engine.plugin_path.as_deref(), Some(temp.path().as_path()));
    assert!(!temp.path().exists());
}

#[test]
fn nonexistent_executable_does_not_change_engine_declarations() {
    let temp = TempRegistry::new();
    let mut engine = runtime::default_context();
    let before = engine.num_decls();
    assert!(
        plugins::load_executable(
            &mut engine,
            &mut Stack::new(),
            temp.0.join("nu_plugin_missing"),
            None
        )
        .is_err()
    );
    assert_eq!(engine.num_decls(), before);
    assert!(engine.plugins().is_empty());
}

/// Build the sibling fixture with `cargo build -j 4 --package nu_plugin_inc`,
/// then set NU_PLUGIN_INC to its executable when running this ignored test.
#[test]
#[ignore = "requires an explicitly built sibling nu_plugin_inc; set NU_PLUGIN_INC"]
fn upstream_inc_executes_and_registers_through_local_ir() {
    let executable = std::env::var_os("NU_PLUGIN_INC").expect("set NU_PLUGIN_INC to nu_plugin_inc");
    let temp = TempRegistry::new();
    let mut engine = runtime::default_context();
    let mut stack = Stack::new().collect_value();
    assert_eq!(
        plugins::load_executable(&mut engine, &mut stack, Path::new(&executable), None).unwrap(),
        ["inc"]
    );
    assert_eq!(
        evaluate("41 | inc", &mut engine, &mut stack),
        Value::test_int(42)
    );
    assert_eq!(
        evaluate("'1.2.3' | inc --minor", &mut engine, &mut stack),
        Value::test_string("1.3.0")
    );

    // `plugin add` only persists a registry entry. A new host imports that entry
    // and starts its process lazily on the first actual call.
    let plugin_path = Path::new(&executable).to_string_lossy();
    let source = format!(
        "plugin add --plugin-config '{}' '{}'",
        temp.path().display(),
        plugin_path
    );
    evaluate(&source, &mut engine, &mut stack);
    plugins::stop_plugins(&engine).unwrap();
    assert!(engine.plugins().iter().all(|plugin| !plugin.is_running()));
    let mut restarted = runtime::default_context();
    plugins::load_registry(&mut restarted, temp.path()).unwrap();
    assert!(!restarted.plugins()[0].is_running());
    assert_eq!(
        evaluate("5 | inc", &mut restarted, &mut Stack::new().collect_value()),
        Value::test_int(6)
    );
    plugins::stop_plugins(&restarted).unwrap();
}
