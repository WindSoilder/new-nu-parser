//! Strict local source preparation. Editing parsers never call this module.

use crate::{
    compiler::Compiler,
    errors::SourceError,
    id::NodeId,
    ir_generator::source_error,
    lexer::lex,
    parser::{AstNode, Parser},
    resolver::Resolver,
};
use nu_protocol::engine::{Stack, StateWorkingSet};
use std::{
    io::Read,
    path::{Path, PathBuf},
};

pub const MAX_SOURCE_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_SOURCE_DEPTH: usize = 64;

#[derive(Clone, Debug)]
pub struct LoadedSource {
    pub root: NodeId,
    pub path: Option<PathBuf>,
}

pub fn prepare(
    compiler: &mut Compiler,
    working_set: &mut StateWorkingSet<'_>,
) -> Result<(), Vec<SourceError>> {
    prepare_impl(compiler, working_set, None)
}

pub fn prepare_with_stack(
    compiler: &mut Compiler,
    working_set: &mut StateWorkingSet<'_>,
    stack: &Stack,
) -> Result<(), Vec<SourceError>> {
    prepare_impl(compiler, working_set, Some(stack))
}

fn prepare_impl(
    compiler: &mut Compiler,
    working_set: &mut StateWorkingSet<'_>,
    stack: Option<&Stack>,
) -> Result<(), Vec<SourceError>> {
    if !compiler.errors.is_empty() {
        return Err(compiler.errors.clone());
    }
    let Some(root) = compiler.root else {
        return Ok(());
    };
    let cwd = working_set
        .permanent()
        .cwd(stack)
        .map_err(|error| vec![source_error(root, error.to_string())])?
        .into_std_path_buf();
    let mut active = Vec::new();
    if let Some((name, ..)) = compiler.file_offsets.iter().find(|(_, start, end)| {
        let span = compiler.get_span(root);
        *start <= span.start && span.end <= *end
    }) && let Ok(path) = Path::new(name).canonicalize()
    {
        active.push(path);
    }
    let stack_dirs = stack
        .and_then(|stack| stack.get_env_var(working_set.permanent(), "NU_LIB_DIRS"))
        .cloned()
        .or_else(|| working_set.permanent().get_env_var("NU_LIB_DIRS").cloned());
    walk(compiler, root, &cwd, &mut active, stack_dirs.as_ref())?;
    #[cfg(feature = "plugin")]
    {
        if let Some(stack) = stack {
            crate::plugin_imports::prepare_with_stack(compiler, working_set, stack)?;
        } else {
            crate::plugin_imports::prepare(compiler, working_set)?;
        }
    }
    Ok(())
}

fn walk(
    compiler: &mut Compiler,
    node: NodeId,
    cwd: &Path,
    active: &mut Vec<PathBuf>,
    stack_dirs: Option<&nu_protocol::Value>,
) -> Result<(), Vec<SourceError>> {
    match *compiler.get_node(node) {
        AstNode::Source { path, .. }
        | AstNode::Run { path, .. }
        | AstNode::Module {
            name: path,
            block: None,
        }
        | AstNode::Use { head: path, .. }
        | AstNode::Overlay(crate::parser::OverlayAction::Use { name: path, .. }) => {
            if compiler.prepared_sources.contains_key(&node) {
                return Ok(());
            }
            let mut overlay_path = None;
            if matches!(
                compiler.get_node(node),
                AstNode::Use { .. } | AstNode::Overlay(_)
            ) {
                let mut resolver = Resolver::new(compiler);
                resolver.resolve();
                // Visibility is captured at the import site, not at the end of the unit.
                if let Some(crate::overlays::OverlayEffect::Use { module, .. }) =
                    resolver.overlay_effects.get(&node)
                {
                    if let Some(info) = resolver.modules.get(module)
                        && let Some(path) = &info.path
                    {
                        let reload = matches!(
                            compiler.get_node(node),
                            AstNode::Overlay(crate::parser::OverlayAction::Use {
                                reload: true,
                                ..
                            })
                        );
                        let contents = match read_source(path) {
                            Ok(contents) => Some(contents),
                            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                            Err(error) => return Err(vec![source_error(node, error.to_string())]),
                        };
                        let previous = info
                            .runtime_id
                            .and_then(|id| {
                                compiler.runtime_context.as_ref().and_then(|engine| {
                                    engine.get_module(id).file.as_ref().map(|(_, file)| {
                                        engine.get_file_contents()[file.get()]
                                            .content
                                            .as_ref()
                                            .to_vec()
                                    })
                                })
                            })
                            .or_else(|| {
                                info.body.map(|body| {
                                    let span = compiler.get_span(body);
                                    compiler
                                        .file_offsets
                                        .iter()
                                        .find(|(_, start, end)| {
                                            *start <= span.start && span.end <= *end
                                        })
                                        .map(|(_, start, end)| {
                                            compiler.source[*start..*end].to_vec()
                                        })
                                        .unwrap_or_default()
                                })
                            });
                        if reload
                            || contents
                                .as_ref()
                                .zip(previous.as_ref())
                                .is_some_and(|(new, old)| new != old)
                        {
                            overlay_path = Some(path.clone());
                        }
                    }
                    if overlay_path.is_none() {
                        return Ok(());
                    }
                } else if resolver.import_effects.contains_key(&node)
                    || resolver.overlay_effects.contains_key(&node)
                {
                    return Ok(());
                }
            }
            if active.len() >= MAX_SOURCE_DEPTH {
                return Err(vec![source_error(node, "Source nesting limit exceeded")]);
            }
            // Resolve the current primary root before each load. Earlier sourced
            // declarations are now attached, so constant names obey lexical order.
            let mut resolver = Resolver::new(compiler);
            resolver.resolve();
            let local_dirs = resolver.source_directories.get(&node).cloned();
            let bindings = resolver.to_name_bindings();
            let value = crate::const_eval::evaluate(
                compiler,
                path,
                &bindings.var_resolution,
                &bindings.constants,
                &bindings.call_resolution,
            )
            .map_err(|error| vec![error])?;
            if value.is_nothing() {
                let root = append_file(compiler, "<null-source>", b"")?;
                compiler
                    .prepared_sources
                    .insert(node, LoadedSource { root, path: None });
                return Ok(());
            }
            let name = value
                .as_str()
                .map_err(|error| vec![source_error(path, error.to_string())])?;
            let override_name = overlay_path.as_ref().map(|p| p.to_string_lossy());
            let name = override_name.as_deref().unwrap_or(name);
            let resolved = resolve_path_with_dirs(
                compiler,
                node,
                name,
                cwd,
                local_dirs.as_ref().or(stack_dirs),
            )
            .map_err(|message| vec![source_error(path, message)])?;
            if active.contains(&resolved) {
                return Err(vec![source_error(
                    path,
                    format!("Circular source import: {}", resolved.display()),
                )]);
            }
            let contents = read_source(&resolved)
                .map_err(|error| vec![source_error(path, error.to_string())])?;
            let body = append_file(compiler, &resolved.to_string_lossy(), &contents)?;
            compiler.prepared_sources.insert(
                node,
                LoadedSource {
                    root: body,
                    path: Some(resolved.clone()),
                },
            );
            active.push(resolved);
            let result = walk(compiler, body, cwd, active, stack_dirs);
            active.pop();
            result
        }
        _ => {
            let children = crate::completions::ast_children(compiler, node);
            for child in children {
                walk(compiler, child, cwd, active, stack_dirs)?;
            }
            Ok(())
        }
    }
}

pub(crate) fn read_source(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut contents = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_SOURCE_BYTES + 1)
        .read_to_end(&mut contents)?;
    if contents.len() as u64 > MAX_SOURCE_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Source file exceeds the size limit",
        ));
    }
    std::str::from_utf8(&contents)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    Ok(contents)
}

pub fn append_file(
    compiler: &mut Compiler,
    name: &str,
    contents: &[u8],
) -> Result<NodeId, Vec<SourceError>> {
    let primary = compiler.root;
    let offset = compiler.span_offset();
    compiler.add_file(name, contents);
    let (tokens, lexical) = lex(contents, offset);
    if let Err(error) = lexical {
        let node = compiler.push_node(AstNode::Garbage);
        compiler.spans.push(crate::compiler::Span {
            start: offset,
            end: offset + contents.len(),
        });
        return Err(vec![source_error(
            node,
            format!("Lexing source {name}: {error:?}"),
        )]);
    }
    let owned = std::mem::take(compiler);
    *compiler = Parser::new(owned, tokens).parse();
    let parsed = compiler.root.expect("parser records root");
    compiler.root = primary;
    if !compiler.errors.is_empty() {
        return Err(compiler.errors.clone());
    }
    Ok(parsed)
}

pub fn resolve_path(
    compiler: &Compiler,
    node: NodeId,
    name: &str,
    cwd: &Path,
) -> Result<PathBuf, String> {
    resolve_path_with_dirs(compiler, node, name, cwd, None)
}

fn resolve_path_with_dirs(
    compiler: &Compiler,
    node: NodeId,
    name: &str,
    cwd: &Path,
    directories: Option<&nu_protocol::Value>,
) -> Result<PathBuf, String> {
    let path = PathBuf::from(name);
    let span = compiler.get_span(node);
    let source_dir = compiler
        .file_offsets
        .iter()
        .find(|(_, start, end)| *start <= span.start && span.end <= *end)
        .and_then(|(name, ..)| {
            let file = Path::new(name);
            (file.is_absolute() || file.exists())
                .then(|| file.parent().unwrap_or(cwd).to_path_buf())
        });
    let mut candidates = Vec::new();
    if path.is_absolute() {
        candidates.push(path.clone());
    } else {
        if let Some(directory) = source_dir {
            candidates.push(directory.join(&path));
        }
        candidates.push(cwd.join(&path));
        if let Some(values) = directories.and_then(|value| value.as_list().ok()) {
            for directory in values {
                if let Ok(directory) = directory.as_str() {
                    candidates.push(cwd.join(directory).join(&path));
                }
            }
        }
        if let Some(engine) = &compiler.runtime_context {
            for variable in ["NU_LIB_DIRS"] {
                let working_set = StateWorkingSet::new(engine);
                let value = working_set
                    .find_variable(format!("${variable}").as_bytes())
                    .and_then(|id| engine.get_constant(id))
                    .or_else(|| engine.get_env_var(variable));
                if let Some(value) = value.and_then(|value| value.as_list().ok()) {
                    for directory in value {
                        if let Ok(directory) = directory.as_str() {
                            candidates.push(cwd.join(directory).join(&path));
                        }
                    }
                }
            }
        }
    }
    for candidate in candidates {
        let candidate = if candidate.is_dir() {
            candidate.join("mod.nu")
        } else {
            candidate
        };
        if candidate.is_file() {
            return candidate.canonicalize().map_err(|error| error.to_string());
        }
    }
    Err(format!("Source file not found: {name}"))
}

/// Directly sourced declarations belong to their caller's lexical scope.
pub(crate) fn statements(compiler: &Compiler, root: NodeId) -> Vec<NodeId> {
    let mut result = Vec::new();
    for &node in &compiler.get_block(root).nodes {
        let mut expression = node;
        loop {
            match compiler.get_node(expression) {
                AstNode::Statement(inner) | AstNode::PipeElement { expr: inner, .. } => {
                    expression = *inner
                }
                _ => break,
            }
        }
        if matches!(
            compiler.get_node(expression),
            AstNode::Source { env: false, .. }
        ) && let Some(source) = compiler.prepared_sources.get(&expression)
        {
            result.extend(statements(compiler, source.root));
        } else {
            result.push(crate::modules::declaration(compiler, node));
        }
    }
    result
}
