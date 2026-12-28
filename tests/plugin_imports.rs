#![cfg(feature = "plugin")]

use new_nu_parser::{
    compiler::Compiler,
    lexer::lex,
    parser::Parser,
    plugin_imports,
    resolver::{Decl, Resolver},
    runtime,
    typechecker::Typechecker,
};
use nu_protocol::{
    PipelineData, PluginIdentity, PluginMetadata, PluginRegistryFile, PluginRegistryItem,
    PluginSignature, Signature, Span, SyntaxShape, Type, Value,
    engine::{EngineState, Stack, StateWorkingSet},
};
use std::{
    fs::{self, File},
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Registry {
    directory: PathBuf,
    path: PathBuf,
    executable: PathBuf,
}

impl Registry {
    fn new(shape: SyntaxShape) -> Self {
        let directory = std::env::temp_dir().join(format!(
            "new-nu-plugin-imports-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&directory).unwrap();
        let executable = directory.join("nu_plugin_fixture");
        let identity = PluginIdentity::new(&executable, None).unwrap();
        let mut file = PluginRegistryFile::new();
        file.plugins.push(PluginRegistryItem::new(
            &identity,
            PluginMetadata::default(),
            vec![PluginSignature::new(
                Signature::build("fixture")
                    .required("value", shape, "value")
                    .input_output_types(vec![(Type::Nothing, Type::Any)]),
                vec![],
            )],
        ));
        let path = directory.join("plugins.msgpackz");
        file.write_to(File::create(&path).unwrap(), None).unwrap();
        Self {
            directory,
            path,
            executable,
        }
    }

    fn import(&self) -> String {
        format!(
            "plugin use fixture --plugin-config '{}'",
            self.path.display()
        )
    }
}

impl Drop for Registry {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}

fn parse(source: &str, engine: &EngineState) -> Compiler {
    parse_named(source, "imports.nu", engine)
}

fn parse_named(source: &str, name: &str, engine: &EngineState) -> Compiler {
    let mut compiler = Compiler::with_engine(engine);
    compiler.add_file(name, source.as_bytes());
    let (tokens, error) = lex(source.as_bytes(), 0);
    assert!(error.is_ok(), "{error:?}");
    let compiler = Parser::new(compiler, tokens).parse();
    assert!(
        compiler.errors.is_empty(),
        "{source}: {:?}",
        compiler.errors
    );
    compiler
}

fn resolve(compiler: &mut Compiler) {
    let mut resolver = Resolver::new(compiler);
    resolver.resolve();
    compiler.merge_name_bindings(resolver.to_name_bindings());
    assert!(compiler.errors.is_empty(), "{:?}", compiler.errors);
}

fn check(compiler: &mut Compiler) {
    let mut checker = Typechecker::new(compiler);
    checker.typecheck();
    compiler.merge_types(checker.to_types());
}

fn fixture_calls(compiler: &Compiler) -> Vec<Option<Decl>> {
    compiler
        .ast_nodes
        .iter()
        .enumerate()
        .filter_map(|(index, node)| {
            let new_nu_parser::parser::AstNode::Call(id) = node else {
                return None;
            };
            let call = &compiler.calls[id.get()];
            if compiler.node_as_str(call.parts[0]) != "fixture" {
                return None;
            }
            Some(
                compiler
                    .call_resolution
                    .get(&new_nu_parser::id::NodeId::new(index))
                    .map(|r| r.decl_id),
            )
        })
        .collect()
}

#[test]
fn root_import_supplies_runtime_ids_before_resolution_and_merge() {
    let registry = Registry::new(SyntaxShape::Int);
    let mut engine = runtime::default_context();
    let mut compiler = parse(&format!("{}; fixture 3", registry.import()), &engine);
    let mut working_set = StateWorkingSet::new(&engine);
    plugin_imports::prepare(&mut compiler, &mut working_set).unwrap();
    let imported = working_set.find_decl(b"fixture").unwrap();
    assert!(engine.find_decl(b"fixture", &[]).is_none());
    resolve(&mut compiler);
    check(&mut compiler);
    assert!(compiler.errors.is_empty(), "{:?}", compiler.errors);
    let Some(Decl::Builtin(builtin)) = fixture_calls(&compiler)[0] else {
        panic!("not imported");
    };
    assert_eq!(compiler.runtime_commands[&builtin], imported);
    let (_, bindings) =
        runtime::compile_with_bindings(&compiler, compiler.root.unwrap(), &mut working_set)
            .unwrap();
    assert_eq!(bindings.builtins[&builtin], imported);
    engine.merge_delta(working_set.render()).unwrap();
    assert_eq!(engine.find_decl(b"fixture", &[]), Some(imported));
}

#[test]
fn nested_imports_do_not_escape_their_scope() {
    let registry = Registry::new(SyntaxShape::Int);
    let mut engine = runtime::default_context();
    let source = format!("({}; fixture 3); fixture 4", registry.import());
    let mut compiler = parse(&source, &engine);
    let mut working_set = StateWorkingSet::new(&engine);
    plugin_imports::prepare(&mut compiler, &mut working_set).unwrap();
    assert!(working_set.find_decl(b"fixture").is_none());
    resolve(&mut compiler);
    let calls = fixture_calls(&compiler);
    assert!(matches!(calls[0], Some(Decl::Builtin(_))));
    assert!(calls[1].is_none(), "outer command should remain external");
    check(&mut compiler);
    assert!(compiler.errors.is_empty(), "{:?}", compiler.errors);
    runtime::compile(&compiler, compiler.root.unwrap(), &mut working_set).unwrap();
    engine.merge_delta(working_set.render()).unwrap();
    assert!(engine.find_decl(b"fixture", &[]).is_none());
}

#[test]
fn imports_activate_in_source_order_and_shadow_outer_declarations() {
    let registry = Registry::new(SyntaxShape::Int);
    let engine = runtime::default_context();
    let mut compiler = parse(
        &format!("fixture 1; {}; fixture 2", registry.import()),
        &engine,
    );
    let mut working_set = StateWorkingSet::new(&engine);
    plugin_imports::prepare(&mut compiler, &mut working_set).unwrap();
    resolve(&mut compiler);
    let calls = fixture_calls(&compiler);
    assert!(calls[0].is_none());
    assert!(matches!(calls[1], Some(Decl::Builtin(_))));

    let mut compiler = parse(
        &format!(
            "def fixture [] {{ 42 }}; ({}; fixture 2); fixture",
            registry.import()
        ),
        &engine,
    );
    let mut working_set = StateWorkingSet::new(&engine);
    plugin_imports::prepare(&mut compiler, &mut working_set).unwrap();
    resolve(&mut compiler);
    let calls = fixture_calls(&compiler);
    assert!(matches!(calls[0], Some(Decl::Builtin(_))));
    assert!(matches!(calls[1], Some(Decl::Custom(_))));
}

#[test]
fn a_later_local_definition_shadows_an_import_in_the_same_scope() {
    let registry = Registry::new(SyntaxShape::Int);
    let engine = runtime::default_context();
    let mut compiler = parse(
        &format!(
            "{}; fixture 2; def fixture [] {{ 42 }}; fixture",
            registry.import()
        ),
        &engine,
    );
    let mut working_set = StateWorkingSet::new(&engine);
    plugin_imports::prepare(&mut compiler, &mut working_set).unwrap();
    resolve(&mut compiler);
    let calls = fixture_calls(&compiler);
    assert!(matches!(calls[0], Some(Decl::Builtin(_))));
    assert!(matches!(calls[1], Some(Decl::Custom(_))));
    check(&mut compiler);
    assert!(compiler.errors.is_empty(), "{:?}", compiler.errors);
}

#[test]
fn a_later_import_remains_visible_after_local_declarations_are_registered() {
    let registry = Registry::new(SyntaxShape::Int);
    let mut engine = runtime::default_context();
    let mut compiler = parse(
        &format!("def fixture [] {{ 42 }}; {}; fixture 2", registry.import()),
        &engine,
    );
    let mut working_set = StateWorkingSet::new(&engine);
    plugin_imports::prepare(&mut compiler, &mut working_set).unwrap();
    let imported = working_set.find_decl(b"fixture").unwrap();
    resolve(&mut compiler);
    check(&mut compiler);
    assert!(compiler.errors.is_empty(), "{:?}", compiler.errors);
    runtime::compile(&compiler, compiler.root.unwrap(), &mut working_set).unwrap();
    engine.merge_delta(working_set.render()).unwrap();
    assert_eq!(engine.find_decl(b"fixture", &[]), Some(imported));
}

#[test]
fn failed_typecheck_publishes_no_plugin_declarations() {
    let registry = Registry::new(SyntaxShape::Int);
    let engine = runtime::default_context();
    let before = engine.num_decls();
    let mut compiler = parse(&format!("{}; fixture 'wrong'", registry.import()), &engine);
    let mut working_set = StateWorkingSet::new(&engine);
    plugin_imports::prepare(&mut compiler, &mut working_set).unwrap();
    resolve(&mut compiler);
    check(&mut compiler);
    assert!(!compiler.errors.is_empty());
    assert!(runtime::compile(&compiler, compiler.root.unwrap(), &mut working_set).is_err());
    drop(working_set);
    assert_eq!(engine.num_decls(), before);
    assert!(engine.find_decl(b"fixture", &[]).is_none());
}

#[test]
fn reloading_a_plugin_uses_the_signature_visible_at_each_call() {
    let first = Registry::new(SyntaxShape::Int);
    let second = Registry::new(SyntaxShape::String);
    let mut updated = new_nu_parser::plugins::read_registry(&second.path, None).unwrap();
    updated.plugins[0].filename = first.executable.clone();
    updated
        .write_to(File::create(&second.path).unwrap(), None)
        .unwrap();
    let mut engine = runtime::default_context();
    let source = format!(
        "{}; fixture 3; {}; fixture 'updated'",
        first.import(),
        second.import()
    );
    let mut compiler = parse(&source, &engine);
    let mut working_set = StateWorkingSet::new(&engine);
    plugin_imports::prepare(&mut compiler, &mut working_set).unwrap();
    resolve(&mut compiler);
    check(&mut compiler);
    assert!(compiler.errors.is_empty(), "{:?}", compiler.errors);
    let calls = fixture_calls(&compiler);
    let (Some(Decl::Builtin(first)), Some(Decl::Builtin(second))) = (calls[0], calls[1]) else {
        panic!("expected imported calls");
    };
    assert_ne!(
        compiler.runtime_commands[&first],
        compiler.runtime_commands[&second]
    );
    runtime::compile(&compiler, compiler.root.unwrap(), &mut working_set).unwrap();
    engine.merge_delta(working_set.render()).unwrap();
    assert_eq!(engine.plugins().len(), 1);
    assert_eq!(
        engine.find_decl(b"fixture", &[]),
        Some(compiler.runtime_commands[&second])
    );
}

#[test]
fn a_local_command_named_plugin_use_is_not_treated_as_an_import() {
    let engine = runtime::default_context();
    let mut compiler = parse("def 'plugin use' [] { 42 }; plugin use", &engine);
    let mut working_set = StateWorkingSet::new(&engine);
    plugin_imports::prepare(&mut compiler, &mut working_set).unwrap();
    assert!(compiler.prepared_plugin_imports.is_empty());
    resolve(&mut compiler);
    check(&mut compiler);
    assert!(compiler.errors.is_empty(), "{:?}", compiler.errors);
}

#[test]
fn literal_filename_and_attached_registry_flag_are_supported() {
    let registry = Registry::new(SyntaxShape::Int);
    let engine = runtime::default_context();
    let source = format!(
        "plugin use '{}' --plugin-config='{}'; fixture 3",
        registry.executable.display(),
        registry.path.display()
    );
    let mut compiler = parse(&source, &engine);
    let mut working_set = StateWorkingSet::new(&engine);
    plugin_imports::prepare(&mut compiler, &mut working_set).unwrap();
    resolve(&mut compiler);
    assert!(matches!(
        fixture_calls(&compiler)[0],
        Some(Decl::Builtin(_))
    ));
}

#[test]
fn stack_working_directory_and_plugin_directories_are_used() {
    let registry = Registry::new(SyntaxShape::Int);
    let engine = runtime::default_context();
    let mut stack = Stack::new();
    stack.add_env_var(
        "PWD".into(),
        Value::test_string(registry.directory.to_string_lossy()),
    );
    let mut compiler = parse(
        "plugin use fixture --plugin-config plugins.msgpackz; fixture 3",
        &engine,
    );
    let mut working_set = StateWorkingSet::new(&engine);
    plugin_imports::prepare_with_stack(&mut compiler, &mut working_set, &stack).unwrap();
    resolve(&mut compiler);
    assert!(matches!(
        fixture_calls(&compiler)[0],
        Some(Decl::Builtin(_))
    ));

    File::create(&registry.executable).unwrap();
    stack.add_env_var(
        "NU_PLUGIN_DIRS".into(),
        Value::test_list(vec![Value::test_string(
            registry.directory.to_string_lossy(),
        )]),
    );
    let mut compiler = parse(
        &format!(
            "plugin use nu_plugin_fixture --plugin-config '{}'; fixture 3",
            registry.path.display()
        ),
        &engine,
    );
    let mut working_set = StateWorkingSet::new(&engine);
    plugin_imports::prepare_with_stack(&mut compiler, &mut working_set, &stack).unwrap();
    resolve(&mut compiler);
    assert!(matches!(
        fixture_calls(&compiler)[0],
        Some(Decl::Builtin(_))
    ));
}

#[test]
fn explicit_registry_paths_are_relative_to_the_source_file_directory() {
    let registry = Registry::new(SyntaxShape::Int);
    let engine = runtime::default_context();
    let source = "plugin use fixture --plugin-config plugins.msgpackz; fixture 3";
    let filename = registry.directory.join("script.nu");
    let mut compiler = parse_named(source, filename.to_str().unwrap(), &engine);
    let mut working_set = StateWorkingSet::new(&engine);
    plugin_imports::prepare(&mut compiler, &mut working_set).unwrap();
    resolve(&mut compiler);
    assert!(matches!(
        fixture_calls(&compiler)[0],
        Some(Decl::Builtin(_))
    ));
}

#[test]
fn import_statement_itself_executes_without_starting_the_cached_executable() {
    let registry = Registry::new(SyntaxShape::Int);
    let mut engine = runtime::default_context();
    let mut compiler = parse(&registry.import(), &engine);
    let mut working_set = StateWorkingSet::new(&engine);
    plugin_imports::prepare(&mut compiler, &mut working_set).unwrap();
    resolve(&mut compiler);
    check(&mut compiler);
    let block = runtime::compile(&compiler, compiler.root.unwrap(), &mut working_set).unwrap();
    engine.merge_delta(working_set.render()).unwrap();
    let result =
        runtime::evaluate_block(&engine, &mut Stack::new(), block, PipelineData::empty()).unwrap();
    assert!(matches!(
        result.body.into_value(Span::unknown()).unwrap(),
        Value::Nothing { .. }
    ));
    assert!(!registry.executable.exists());
}

#[test]
fn help_does_not_require_a_registry() {
    let mut engine = runtime::default_context();
    let mut compiler = parse("plugin use --help", &engine);
    let mut working_set = StateWorkingSet::new(&engine);
    plugin_imports::prepare(&mut compiler, &mut working_set).unwrap();
    resolve(&mut compiler);
    check(&mut compiler);
    let block = runtime::compile(&compiler, compiler.root.unwrap(), &mut working_set).unwrap();
    engine.merge_delta(working_set.render()).unwrap();
    let result =
        runtime::evaluate_block(&engine, &mut Stack::new(), block, PipelineData::empty()).unwrap();
    let help = result.body.into_value(Span::unknown()).unwrap();
    assert!(help.as_str().unwrap().contains("plugin use"));
}

#[test]
fn import_operands_use_lexically_visible_constants() {
    let registry = Registry::new(SyntaxShape::Int);
    let engine = runtime::default_context();
    let source = format!(
        "const name = 'fix' + 'ture'; const registry = '{}'; plugin use $name --plugin-config $registry; fixture 3",
        registry.path.display()
    );
    let mut compiler = parse(&source, &engine);
    assert!(
        compiler
            .ast_nodes
            .iter()
            .any(|node| matches!(node, new_nu_parser::parser::AstNode::PluginUse(_)))
    );
    let mut working_set = StateWorkingSet::new(&engine);
    plugin_imports::prepare(&mut compiler, &mut working_set).unwrap();
    resolve(&mut compiler);
    check(&mut compiler);
    assert!(compiler.errors.is_empty(), "{:?}", compiler.errors);
    assert!(matches!(
        fixture_calls(&compiler)[0],
        Some(Decl::Builtin(_))
    ));
    runtime::compile(&compiler, compiler.root.unwrap(), &mut working_set).unwrap();

    for source in [
        format!(
            "let name = 'fixture'; plugin use $name --plugin-config '{}'",
            registry.path.display()
        ),
        format!(
            "plugin use $name --plugin-config '{}'; const name = 'fixture'",
            registry.path.display()
        ),
        format!(
            "const name = 'fixture'; (let name = 'other'; plugin use $name --plugin-config '{}')",
            registry.path.display()
        ),
    ] {
        let mut compiler = parse(&source, &engine);
        let mut working_set = StateWorkingSet::new(&engine);
        let errors = plugin_imports::prepare(&mut compiler, &mut working_set).unwrap_err();
        assert!(
            errors
                .iter()
                .any(|error| error.message.contains("constant or literal")),
            "{source}: {errors:?}"
        );
        assert!(engine.find_decl(b"fixture", &[]).is_none());
    }
}

#[test]
fn invalid_imports_report_local_diagnostics_without_evaluation() {
    let engine = runtime::default_context();
    for (source, expected) in [
        ("plugin use", "requires a plugin name"),
        ("plugin use $env.UNKNOWN", "literal name/path"),
        (
            "plugin use (error make {msg: 'must not run'})",
            "literal name/path",
        ),
        (
            "plugin use fixture --plugin-config",
            "requires a registry path",
        ),
        ("plugin use fixture --unknown", "Unknown plugin use flag"),
        ("plugin use fixture | length", "standalone statement"),
        (
            "plugin use fixture o> '/tmp/unwritten-plugin-import-output'",
            "standalone statement",
        ),
    ] {
        let mut compiler = parse(source, &engine);
        let mut working_set = StateWorkingSet::new(&engine);
        let errors = plugin_imports::prepare(&mut compiler, &mut working_set).unwrap_err();
        assert!(
            errors.iter().any(|error| error.message.contains(expected)),
            "{source}: {errors:?}"
        );
    }
}

#[test]
fn source_preparation_includes_plugin_imports_at_the_source_site() {
    let registry = Registry::new(SyntaxShape::Int);
    let path = registry.directory.join("imports.nu");
    fs::write(&path, registry.import()).unwrap();
    let engine = runtime::default_context();
    let mut compiler = parse(
        &format!("fixture 1; source '{}'; fixture 2", path.display()),
        &engine,
    );
    let mut working_set = StateWorkingSet::new(&engine);
    new_nu_parser::source_loading::prepare(&mut compiler, &mut working_set).unwrap();
    resolve(&mut compiler);
    let calls = fixture_calls(&compiler);
    assert!(calls[0].is_none());
    assert!(matches!(calls[1], Some(Decl::Builtin(_))));
    check(&mut compiler);
    assert!(compiler.errors.is_empty(), "{:?}", compiler.errors);
    runtime::compile(&compiler, compiler.root.unwrap(), &mut working_set).unwrap();
    let delta = working_set.render();
    let mut engine = engine;
    engine.merge_delta(delta).unwrap();
    assert!(engine.find_decl(b"fixture", &[]).is_some());

    let engine = runtime::default_context();
    let mut compiler = parse(
        &format!("source-env '{}'; fixture 2", path.display()),
        &engine,
    );
    let mut working_set = StateWorkingSet::new(&engine);
    new_nu_parser::source_loading::prepare(&mut compiler, &mut working_set).unwrap();
    resolve(&mut compiler);
    assert!(fixture_calls(&compiler)[0].is_none());
}

#[test]
fn exported_commands_named_plugin_use_keep_local_command_semantics() {
    let mut engine = runtime::default_context();
    let mut compiler = parse(
        "module m { export def 'plugin use' [n: int] { $n }; export def call-it [] { plugin use 42 } }; use m call-it; call-it",
        &engine,
    );
    let mut working_set = StateWorkingSet::new(&engine);
    plugin_imports::prepare(&mut compiler, &mut working_set).unwrap();
    assert!(compiler.prepared_plugin_imports.is_empty());
    resolve(&mut compiler);
    check(&mut compiler);
    let root = compiler.root.unwrap();
    let id = runtime::compile(&compiler, root, &mut working_set).unwrap();
    engine.merge_delta(working_set.render()).unwrap();
    let result =
        runtime::evaluate_block(&engine, &mut Stack::new(), id, PipelineData::empty()).unwrap();
    assert_eq!(
        result.body.into_value(Span::unknown()).unwrap(),
        Value::test_int(42)
    );
}
