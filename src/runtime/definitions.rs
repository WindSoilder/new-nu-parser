//! Runtime signatures and executable block envelopes, built solely from local AST nodes.
use super::{RuntimeBindings, field_name, runtime_type};
use crate::{
    compiler::{Compiler, Span},
    errors::SourceError,
    id::NodeId,
    ir_generator::{IrGenerator, literal, source_error},
    parser::AstNode,
    resolver::Decl,
};
use nu_protocol::{
    BlockId, DeclId, Flag, PositionalArg, Signature, SyntaxShape, Value, VarId,
    ast::Block,
    engine::{ScopeBindings, StateWorkingSet},
    ir::{Instruction, IrBlock},
};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::Arc,
};

pub(super) fn register(
    compiler: &Compiler,
    bindings: &mut RuntimeBindings,
    working_set: &mut StateWorkingSet<'_>,
    input_dependencies: &Arc<[bool]>,
) -> Result<(), Vec<SourceError>> {
    // Allocate every executable block before compiling any body, so recursion and
    // mutually recursive commands use stable engine IDs.
    let snippets = super::attributes::example_snippets(compiler);
    let top_level: HashSet<_> = compiler
        .root
        .into_iter()
        .flat_map(|root| compiler.get_block(root).nodes.iter().copied())
        .map(|node| crate::modules::unwrap_export(compiler, node))
        .collect();
    let mut bodies = vec![];
    for (index, ast) in compiler.ast_nodes.iter().enumerate() {
        let node = NodeId::new(index);
        if snippets.contains(&node) || compiler.discarded_nodes.contains(&node) {
            continue;
        }
        let (params, body, env, name) = match ast {
            AstNode::Def {
                params,
                block,
                env,
                name,
                ..
            } => (Some(*params), *block, *env, field_name(compiler, *name)),
            AstNode::Closure { params, block } => (*params, *block, false, "closure".into()),
            AstNode::ExportEnv { block } => (None, *block, true, "export-env".into()),
            AstNode::Source { .. } | AstNode::SourceEnv { .. } => {
                let Some(&block) = compiler.sources.sourced.get(&node) else {
                    continue;
                };
                (None, block, true, "source".into())
            }
            _ => continue,
        };
        let signature = signature(compiler, bindings, params, name).map_err(|e| vec![e])?;
        let mut block = Block::new();
        block.signature = Box::new(signature);
        block.redirect_env = env;
        block.span = Some(bindings.span(compiler.get_span(body)));
        let id = working_set.add_block(Arc::new(block));
        bindings.blocks.insert(node, id);
        bindings.blocks.insert(body, id);
        bodies.push((node, body, id));
    }
    for (index, &node) in compiler.decl_nodes.iter().enumerate() {
        let local = DeclId::new(index);
        match compiler.get_node(node) {
            AstNode::Def { wrapped, .. } => {
                let block_id = bindings.blocks[&node];
                let mut signature = (*working_set.get_block(block_id).signature).clone();
                signature.allows_unknown_args = *wrapped;
                if let Some(types) = &compiler.type_info {
                    signature.input_output_types = types.decl_types[index]
                        .iter()
                        .map(|io| {
                            (
                                runtime_type(compiler, types, io.in_type),
                                runtime_type(compiler, types, io.out_type),
                            )
                        })
                        .collect();
                }
                *working_set.get_block_mut(block_id).signature = signature.clone();
                let real = add_declaration(
                    working_set,
                    node,
                    &top_level,
                    signature.into_block_command(block_id, vec![], vec![]),
                );
                bindings.declarations.insert(local, real);
            }
            AstNode::Extern { name, params } => {
                let signature = signature(
                    compiler,
                    bindings,
                    Some(*params),
                    field_name(compiler, *name),
                )
                .map_err(|e| vec![e])?;
                let real = add_declaration(
                    working_set,
                    node,
                    &top_level,
                    Box::new(super::external::KnownExternal {
                        signature,
                        span: bindings.span(compiler.get_span(node)),
                    }),
                );
                bindings.declarations.insert(local, real);
            }
            _ => (),
        }
    }
    for (index, &node) in compiler.decl_nodes.iter().enumerate() {
        if let AstNode::Def {
            params, attributes, ..
        } = compiler.get_node(node)
        {
            let block_id = bindings.blocks[&node];
            let mut signature = (*working_set.get_block(block_id).signature).clone();
            complete_signature(compiler, bindings, *params, &mut signature).map_err(|e| vec![e])?;
            let (values, examples) = if let Some(attributes) = attributes {
                super::attributes::evaluate(
                    compiler,
                    bindings,
                    working_set,
                    *attributes,
                    &mut signature,
                )
                .map_err(|e| vec![e])?
            } else {
                (vec![], vec![])
            };
            *working_set.get_block_mut(block_id).signature = signature.clone();
            *working_set.get_decl_mut(bindings.declarations[&DeclId::new(index)]) =
                signature.into_block_command(block_id, values, examples);
        } else if let AstNode::Extern { params, .. } = compiler.get_node(node) {
            let real = bindings.declarations[&DeclId::new(index)];
            let mut signature = working_set.get_decl(real).signature();
            complete_signature(compiler, bindings, *params, &mut signature).map_err(|e| vec![e])?;
            *working_set.get_decl_mut(real) = Box::new(super::external::KnownExternal {
                signature,
                span: bindings.span(compiler.get_span(node)),
            });
        }
    }
    for (node, _, id) in &bodies {
        if let AstNode::Closure {
            params: Some(params),
            ..
        } = compiler.get_node(*node)
        {
            let mut signature = (*working_set.get_block(*id).signature).clone();
            complete_signature(compiler, bindings, *params, &mut signature).map_err(|e| vec![e])?;
            *working_set.get_block_mut(*id).signature = signature;
        }
    }
    super::modules::register(compiler, bindings, working_set)?;
    register_scopes(compiler, bindings);
    super::materialized_results::register(compiler, bindings, working_set);
    let captures = captures(compiler, bindings, &bodies).map_err(|e| vec![e])?;
    // A nested command may read a parameter through a transitive callee or an
    // expanded alias. The existing capture analysis already accounts for both.
    let captured_variables: HashSet<_> = captures
        .values()
        .flatten()
        .filter_map(|local| bindings.variables.get(local).copied())
        .collect();
    for (node, body, id) in bodies {
        let block = working_set.get_block_mut(id);
        block.captures = captures[&node]
            .iter()
            .map(|var| {
                let definition = bindings.variable_definitions[var];
                (
                    bindings.variables[var],
                    bindings.span(compiler.get_span(definition)),
                )
            })
            .collect();
        block.scope_bindings = bindings.scopes.get(&body).cloned();
        let mut generator = IrGenerator::with_input_dependencies(
            compiler,
            Some(bindings),
            Arc::clone(input_dependencies),
        );
        generator.generate_root(body);
        let mut ir = generator.finish()?;
        move_single_use_parameters(
            compiler,
            bindings,
            body,
            &working_set.get_block(id).signature,
            &captured_variables,
            working_set,
            &mut ir,
        );
        super::registers::compact(&mut ir).map_err(|message| vec![source_error(body, message)])?;
        working_set.get_block_mut(id).ir_block = Some(ir);
    }
    // Local declarations are allocated after plugin preparation. Restore the
    // resolver's final root imports so registration order does not change what
    // the next REPL submission sees when an import shadows a local definition.
    if let Some(root) = compiler.root {
        let mut imports: Vec<_> = compiler
            .scope
            .iter()
            .filter(|frame| frame.node_id == root)
            .flat_map(|frame| &frame.runtime_commands)
            .filter_map(|(name, builtin)| {
                bindings.builtins.get(builtin).map(|id| (name.clone(), *id))
            })
            .collect();
        for frame in compiler.scope.iter().filter(|frame| frame.node_id == root) {
            imports.extend(frame.decls.iter().filter_map(|(name, node)| {
                compiler
                    .decl_resolution
                    .get(node)
                    .and_then(|id| bindings.declarations.get(id))
                    .map(|id| (name.clone(), *id))
            }));
            working_set.use_modules(
                frame
                    .modules
                    .iter()
                    .filter_map(|(name, node)| {
                        bindings.modules.get(node).map(|id| (name.clone(), *id))
                    })
                    .collect(),
            );
            working_set.use_variables(
                frame
                    .variables
                    .iter()
                    .filter_map(|(name, node)| {
                        compiler
                            .var_resolution
                            .get(node)
                            .and_then(|id| bindings.variables.get(id))
                            .map(|id| (name.clone(), *id))
                    })
                    .collect(),
            );
        }
        working_set.use_decls(imports);
    }
    Ok(())
}

/// Move a parameter only when one direct read consumes its last possible use.
/// This deliberately excludes deferred/opaque readers rather than trying to
/// infer ownership from an expression's output type or its source spelling.
fn move_single_use_parameters(
    compiler: &Compiler,
    bindings: &RuntimeBindings,
    body: NodeId,
    signature: &Signature,
    captured_variables: &HashSet<VarId>,
    working_set: &StateWorkingSet<'_>,
    ir: &mut IrBlock,
) {
    let parameters: HashSet<_> = signature
        .required_positional
        .iter()
        .chain(&signature.optional_positional)
        .chain(&signature.rest_positional)
        .filter_map(|arg| arg.var_id)
        .chain(signature.named.iter().filter_map(|flag| flag.var_id))
        .filter(|id| !captured_variables.contains(id))
        .collect();
    if parameters.is_empty()
        || ir
            .instructions
            .iter()
            .enumerate()
            .any(|(index, instruction)| {
                instruction
                    .branch_target()
                    .is_some_and(|target| target <= index)
                    || matches!(instruction, Instruction::Call { decl_id, .. }
                    if matches!(working_set.get_decl(*decl_id).name(),
                        "source" | "source-env" | "run" | "run-internal" | "eval"
                        | "metadata" | "scope variables"))
            })
    {
        return;
    }

    // A single traversal for all parameters, stopping at nested callables. Their
    // bodies are analyzed separately; no whole-AST scan per declaration/parameter.
    let mut syntax_reads = HashMap::<VarId, usize>::new();
    let mut pending = vec![body];
    while let Some(node) = pending.pop() {
        match compiler.get_node(node) {
            AstNode::Def { .. }
            | AstNode::Closure { .. }
            | AstNode::Alias { .. }
            | AstNode::Module { .. }
            | AstNode::ExportEnv { .. }
            | AstNode::Source { .. }
            | AstNode::SourceEnv { .. }
            | AstNode::Run { .. } => return,
            AstNode::Call(_) => {
                if compiler
                    .call_resolution
                    .get(&node)
                    .and_then(|call| call.expanded_parts.as_ref())
                    .is_some_and(|parts| parts != &compiler.get_call(node).parts)
                {
                    return;
                }
            }
            AstNode::Variable => {
                if let Some(id) = compiler
                    .var_resolution
                    .get(&node)
                    .and_then(|local| bindings.variables.get(local))
                    .filter(|id| parameters.contains(id))
                {
                    *syntax_reads.entry(*id).or_default() += 1;
                }
            }
            _ => {}
        }
        pending.extend(crate::modules::children(compiler, node));
    }

    let mut loads = HashMap::<VarId, usize>::new();
    for instruction in &ir.instructions {
        if let Instruction::LoadVariable { var_id, .. } = instruction
            && parameters.contains(var_id)
        {
            *loads.entry(*var_id).or_default() += 1;
        }
    }
    for instruction in &mut ir.instructions {
        if let Instruction::LoadVariable {
            dst,
            var_id,
            preserve_origin: false,
        } = *instruction
            && syntax_reads.get(&var_id) == Some(&1)
            && loads.get(&var_id) == Some(&1)
        {
            // The evaluator keeps its own error-handler/debugging move guards.
            *instruction = Instruction::TakeVariable { dst, var_id };
        }
    }
}

fn add_declaration(
    working_set: &mut StateWorkingSet<'_>,
    node: NodeId,
    top_level: &HashSet<NodeId>,
    command: Box<dyn nu_protocol::engine::Command>,
) -> DeclId {
    let top_level = top_level.contains(&node);
    if !top_level {
        working_set.enter_scope();
    }
    let id = working_set.add_decl(command);
    if !top_level {
        working_set.exit_scope();
    }
    id
}

fn register_scopes(compiler: &Compiler, bindings: &mut RuntimeBindings) {
    let mut scopes: HashMap<NodeId, ScopeBindings> = HashMap::new();
    // Multiple frames can belong to the same node. Merge them in resolver order,
    // exactly as the former per-node scan did, including command shadowing.
    for frame in &compiler.scope {
        let result = scopes
            .entry(frame.node_id)
            .or_insert_with(|| ScopeBindings {
                span: Some(bindings.span(compiler.get_span(frame.node_id))),
                ..Default::default()
            });
        for (name, builtin) in &frame.runtime_commands {
            if let Some(id) = bindings.builtins.get(builtin) {
                result.decls.insert(name.clone(), *id);
            }
        }
        for (name, module) in &frame.modules {
            if let Some(&id) = bindings.modules.get(module) {
                result.modules.insert(name.clone(), id);
            }
        }
        for (name, node) in &frame.decls {
            if frame.runtime_commands.contains_key(name) {
                continue;
            }
            if let Some(id) = compiler
                .decl_resolution
                .get(node)
                .and_then(|id| bindings.declarations.get(id))
            {
                result.decls.insert(name.clone(), *id);
            }
        }
    }
    bindings.scopes = scopes
        .into_iter()
        .filter(|(_, scope)| !scope.is_empty())
        .map(|(node, scope)| (node, Arc::new(scope)))
        .collect();
}

fn signature(
    compiler: &Compiler,
    bindings: &RuntimeBindings,
    params: Option<NodeId>,
    name: String,
) -> Result<Signature, SourceError> {
    let mut signature = Signature::build(name);
    let Some(params) = params else {
        return Ok(signature);
    };
    for &node in &compiler.get_params(params).nodes {
        let inferred_shape = compiler
            .type_info
            .as_ref()
            .map_or(SyntaxShape::Any, |types| {
                runtime_type(compiler, types, compiler.node_types[node.get()]).to_shape()
            });
        // File paths and directories are runtime strings, but their parser and
        // completion shapes must retain the original annotation.
        let annotation = match *compiler.get_node(node) {
            AstNode::PosParam { ty, .. }
            | AstNode::RestParam { ty, .. }
            | AstNode::FlagParam { ty, .. } => ty,
            _ => None,
        };
        let shape = annotation
            .and_then(|ty| annotation_shape(compiler, ty, &mut HashSet::new()))
            .unwrap_or(inferred_shape);
        match *compiler.get_node(node) {
            AstNode::PosParam { name, .. } | AstNode::RestParam { name, .. } => {
                let rest = matches!(compiler.get_node(node), AstNode::RestParam { .. });
                let (default, optional) = match *compiler.get_node(node) {
                    AstNode::PosParam {
                        default,
                        is_optional,
                        ..
                    } => (default, is_optional),
                    _ => (None, false),
                };
                let parameter_name = compiler
                    .synthetic_variable_names
                    .get(&name)
                    .map(|name| String::from_utf8_lossy(name).into_owned())
                    .unwrap_or_else(|| {
                        compiler
                            .node_as_str(name)
                            .trim_start_matches('$')
                            .to_owned()
                    });
                let mut positional = PositionalArg::new(parameter_name, shape);
                positional.var_id = Some(bindings.variables[&compiler.var_resolution[&name]]);
                positional.default_value = default
                    .map(|node| constant(compiler, bindings, node))
                    .transpose()?;
                if rest {
                    signature.rest_positional = Some(positional);
                } else if optional || default.is_some() {
                    signature.optional_positional.push(positional);
                } else {
                    signature.required_positional.push(positional);
                }
            }
            AstNode::FlagParam { long, short, .. } | AstNode::SwitchFlagParam { long, short } => {
                let (default, takes_value) = match *compiler.get_node(node) {
                    AstNode::FlagParam { default, .. } => (default, true),
                    _ => (None, false),
                };
                let AstNode::FlagLong(name) = *compiler.get_node(long) else {
                    unreachable!()
                };
                let mut flag = Flag::new(compiler.node_as_str(name));
                flag.short = short.map(|node| {
                    let AstNode::FlagShort(name) = *compiler.get_node(node) else {
                        unreachable!()
                    };
                    compiler
                        .node_as_str(name)
                        .chars()
                        .next()
                        .expect("resolved short flag")
                });
                flag.arg = takes_value.then_some(shape);
                flag.var_id = Some(bindings.variables[&compiler.var_resolution[&name]]);
                flag.default_value = default
                    .map(|node| constant(compiler, bindings, node))
                    .transpose()?;
                signature.named.push(flag);
            }
            _ => {
                return Err(source_error(
                    node,
                    "Unsupported runtime signature parameter",
                ));
            }
        }
    }
    Ok(signature)
}

pub(super) fn annotation_shape(
    compiler: &Compiler,
    ty: NodeId,
    seen: &mut HashSet<NodeId>,
) -> Option<SyntaxShape> {
    if !seen.insert(ty) {
        return None;
    }
    let AstNode::Type { name, args, .. } = *compiler.get_node(ty) else {
        return None;
    };
    match compiler.get_span_contents(name) {
        b"path" => Some(SyntaxShape::Filepath),
        b"directory" => Some(SyntaxShape::Directory),
        b"glob" => Some(SyntaxShape::GlobPattern),
        b"cell-path" => Some(SyntaxShape::CellPath),
        b"list" => {
            let args = compiler.get_type_args(args?).args.as_slice();
            let [element] = args else {
                return None;
            };
            annotation_shape(compiler, *element, seen)
                .map(|shape| SyntaxShape::List(Box::new(shape)))
        }
        _ => {
            let id = compiler.type_resolution.get(&name)?;
            match compiler.type_decls[id.get()] {
                crate::resolver::TypeDecl::Alias(ty) => annotation_shape(compiler, ty, seen),
                _ => None,
            }
        }
    }
}

fn complete_signature(
    compiler: &Compiler,
    bindings: &RuntimeBindings,
    params: NodeId,
    signature: &mut Signature,
) -> Result<(), SourceError> {
    for &node in &compiler.get_params(params).nodes {
        let (name, completion) = match *compiler.get_node(node) {
            AstNode::PosParam {
                name,
                custom_completion: Some(completion),
                ..
            }
            | AstNode::RestParam {
                name,
                custom_completion: Some(completion),
                ..
            } => (name, completion),
            AstNode::FlagParam {
                long,
                custom_completion: Some(completion),
                ..
            } => {
                let AstNode::FlagLong(name) = *compiler.get_node(long) else {
                    unreachable!()
                };
                (name, completion)
            }
            _ => continue,
        };
        let id = compiler
            .call_resolution
            .get(&completion)
            .and_then(|resolution| match resolution.decl_id {
                Decl::Builtin(id) => bindings.builtins.get(&id),
                Decl::Custom(id) => bindings.declarations.get(&id),
            })
            .or_else(|| {
                compiler
                    .decl_resolution
                    .get(&completion)
                    .and_then(|id| bindings.declarations.get(id))
            })
            .copied()
            .or_else(|| {
                compiler
                    .find_builtin(field_name(compiler, completion).as_bytes())
                    .and_then(|id| bindings.builtins.get(&id).copied())
            })
            .ok_or_else(|| {
                source_error(completion, "Completion command has no runtime registration")
            })?;
        let var = bindings.variables[&compiler.var_resolution[&name]];
        let completion = Some(nu_protocol::Completion::Command(id));
        if let Some(flag) = signature
            .named
            .iter_mut()
            .find(|flag| flag.var_id == Some(var))
        {
            flag.completion = completion;
        } else if let Some(param) = signature
            .required_positional
            .iter_mut()
            .chain(&mut signature.optional_positional)
            .chain(signature.rest_positional.iter_mut())
            .find(|param| param.var_id == Some(var))
        {
            param.completion = completion;
        }
    }
    Ok(())
}

pub(super) fn command_named(
    compiler: &Compiler,
    bindings: &RuntimeBindings,
    name: &str,
    at: NodeId,
) -> Option<DeclId> {
    let span = compiler.get_span(at);
    let mut frames: Vec<_> = compiler
        .scope
        .iter()
        .filter(|frame| {
            let frame = compiler.get_span(frame.node_id);
            frame.start <= span.start && span.end <= frame.end
        })
        .collect();
    frames.sort_by_key(|frame| {
        let span = compiler.get_span(frame.node_id);
        span.end - span.start
    });
    frames
        .iter()
        .find_map(|frame| {
            frame
                .runtime_commands
                .get(name.as_bytes())
                .and_then(|id| bindings.builtins.get(id))
                .copied()
                .or_else(|| {
                    frame
                        .decls
                        .get(name.as_bytes())
                        .and_then(|node| compiler.decl_resolution.get(node))
                        .and_then(|id| bindings.declarations.get(id))
                        .copied()
                })
        })
        .or_else(|| {
            compiler
                .find_builtin(name.as_bytes())
                .and_then(|id| bindings.builtins.get(&id).copied())
        })
}

// Constant defaults never invoke parser keywords, an upstream AST evaluator, or a
// runtime command. The whitelist recursively constructs native values.
pub(super) fn constant(
    compiler: &Compiler,
    bindings: &RuntimeBindings,
    node: NodeId,
) -> Result<Value, SourceError> {
    if let Some(value) = bindings.constant_expressions.get(&node) {
        return Ok(value.clone());
    }
    if let Some(value) = compiler
        .var_resolution
        .get(&node)
        .and_then(|var| bindings.constants.get(var))
    {
        return Ok(value.clone());
    }
    let span = bindings.span(compiler.get_span(node));
    let text = compiler.node_as_str(node);
    let fail = |message| source_error(node, message);
    Ok(match *compiler.get_node(node) {
        AstNode::Int => Value::int(literal::integer(text).map_err(fail)?, span),
        AstNode::Float => Value::float(literal::float(text).map_err(fail)?, span),
        AstNode::Duration | AstNode::Filesize => literal::unit_value(text, span).map_err(fail)?,
        AstNode::Datetime => Value::date(literal::datetime(text).map_err(fail)?, span),
        AstNode::Binary => Value::binary(literal::binary(text).map_err(fail)?, span),
        AstNode::CellPath => Value::cell_path(literal::cell_path(text, span).map_err(fail)?, span),
        AstNode::True => Value::bool(true, span),
        AstNode::False => Value::bool(false, span),
        AstNode::Null => Value::nothing(span),
        AstNode::String | AstNode::Name => {
            Value::string(literal::string(text).map_err(fail)?, span)
        }
        AstNode::RawString => Value::string(literal::raw_string(text).map_err(fail)?, span),
        AstNode::List(id) => Value::list(
            compiler.lists[id.get()]
                .items
                .iter()
                .map(|node| constant(compiler, bindings, *node))
                .collect::<Result<_, _>>()?,
            span,
        ),
        AstNode::Record(id) => Value::record(
            compiler.records[id.get()]
                .pairs
                .iter()
                .map(|(key, value)| {
                    Ok((
                        field_name(compiler, *key),
                        constant(compiler, bindings, *value)?,
                    ))
                })
                .collect::<Result<_, SourceError>>()?,
            span,
        ),
        AstNode::Block(id) if compiler.blocks[id.get()].nodes.len() == 1 => {
            constant(compiler, bindings, compiler.blocks[id.get()].nodes[0])?
        }
        AstNode::BinaryOp { lhs, op, rhs } => {
            let lhs = constant(compiler, bindings, lhs)?;
            let rhs = constant(compiler, bindings, rhs)?;
            match compiler.get_node(op) {
                AstNode::Plus => lhs.add(span, &rhs, span),
                AstNode::Minus => lhs.sub(span, &rhs, span),
                AstNode::Multiply => lhs.mul(span, &rhs, span),
                AstNode::Divide => lhs.div(span, &rhs, span),
                _ => {
                    return Err(fail(
                        "Unsupported operator in constant parameter default".into(),
                    ));
                }
            }
            .map_err(|error| fail(error.to_string()))?
        }
        _ => return Err(fail("Parameter defaults must be constant values".into())),
    })
}

/// Source-order indexes retain the capture analysis's lexical-span semantics,
/// including virtual children introduced by alias expansion, without scanning
/// every reference in the compilation for each executable body.
struct SpanIndex<T> {
    entries: Vec<(Span, T)>,
}

impl<T> SpanIndex<T> {
    fn new(entries: impl Iterator<Item = (Span, T)>) -> Self {
        let mut entries: Vec<_> = entries.collect();
        entries.sort_unstable_by_key(|(span, _)| span.start);
        Self { entries }
    }

    fn contained(&self, span: Span) -> impl Iterator<Item = &T> {
        let start = self
            .entries
            .partition_point(|(entry, _)| entry.start < span.start);
        let end = self
            .entries
            .partition_point(|(entry, _)| entry.start <= span.end);
        self.entries[start..end]
            .iter()
            .filter(move |(entry, _)| entry.end <= span.end)
            .map(|(_, value)| value)
    }
}

// For each starting position, retain the furthest end seen so far. This answers
// whether any original range contains a definition using one binary search;
// unlike merging adjacent ranges, it does not invent new ownership spans.
fn index_ownership(spans: &mut [Span]) {
    spans.sort_unstable_by_key(|span| span.start);
    let mut end = 0;
    for span in spans {
        end = end.max(span.end);
        span.end = end;
    }
}

fn owns(spans: &[Span], definition: Span) -> bool {
    let end = spans.partition_point(|span| span.start <= definition.start);
    end > 0 && definition.end <= spans[end - 1].end
}

fn captures(
    compiler: &Compiler,
    bindings: &RuntimeBindings,
    bodies: &[(NodeId, NodeId, BlockId)],
) -> Result<HashMap<NodeId, Vec<VarId>>, SourceError> {
    if bodies.is_empty() {
        return Ok(HashMap::new());
    }
    let definitions: Vec<_> = (0..compiler.variables.len())
        .map(|i| compiler.get_span(bindings.variable_definitions[&VarId::new(i)]))
        .collect();
    let references = SpanIndex::new(
        compiler
            .var_resolution
            .iter()
            .map(|(node, var)| (compiler.get_span(*node), *var)),
    );
    let calls = SpanIndex::new(
        compiler
            .call_resolution
            .keys()
            .map(|node| (compiler.get_span(*node), *node)),
    );
    let body_ids: HashMap<_, _> = bodies
        .iter()
        .enumerate()
        .map(|(index, (node, _, _))| (*node, index))
        .collect();
    let mut ownership = Vec::with_capacity(bodies.len());
    let mut result: Vec<HashSet<VarId>> = Vec::with_capacity(bodies.len());
    let mut dependents = vec![vec![]; bodies.len()];
    for (index, (node, body, _)) in bodies.iter().enumerate() {
        let initial = compiler.get_span(*body);
        let mut spans = vec![initial];
        let mut seen = HashSet::from([(initial.start, initial.end)]);
        let mut used = HashSet::new();
        let mut seen_calls = HashSet::new();
        let mut callees = HashSet::new();
        let mut next = 0;
        // Alias arguments keep their definition-site spans. Visit each newly
        // reached span once, including recursively expanded argument calls.
        while next < spans.len() {
            let span = spans[next];
            next += 1;
            used.extend(references.contained(span).copied());
            for call in calls.contained(span) {
                if !seen_calls.insert(*call) {
                    continue;
                }
                let resolution = &compiler.call_resolution[call];
                if let Decl::Custom(decl) = resolution.decl_id
                    && let Some(callee) = body_ids.get(&compiler.decl_nodes[decl.get()])
                {
                    callees.insert(*callee);
                }
                if let Some(parts) = &resolution.expanded_parts {
                    for part in parts {
                        let span = compiler.get_span(*part);
                        if seen.insert((span.start, span.end)) {
                            spans.push(span);
                        }
                    }
                }
            }
        }
        if let AstNode::Def { params, .. }
        | AstNode::Closure {
            params: Some(params),
            ..
        } = compiler.get_node(*node)
        {
            spans.push(compiler.get_span(*params));
        }
        index_ownership(&mut spans);
        used.retain(|var| {
            !bindings.constants.contains_key(var) && !owns(&spans, definitions[var.get()])
        });
        ownership.push(spans);
        result.push(used);
        for callee in callees {
            dependents[callee].push(index);
        }
    }
    // Propagate only newly discovered (body, variable) pairs. Recursive command
    // groups reach the same fixed point without cloning every capture set or
    // rescanning unrelated calls on each iteration.
    let mut pending: VecDeque<_> = result
        .iter()
        .enumerate()
        .flat_map(|(body, vars)| vars.iter().map(move |var| (body, *var)))
        .collect();
    while let Some((callee, var)) = pending.pop_front() {
        for &caller in &dependents[callee] {
            if !owns(&ownership[caller], definitions[var.get()]) && result[caller].insert(var) {
                pending.push_back((caller, var));
            }
        }
    }
    bodies
        .iter()
        .zip(result)
        .map(|((node, _, _), vars)| {
            let mut vars: Vec<_> = vars.into_iter().collect();
            vars.sort();
            if vars
                .iter()
                .any(|var| compiler.variables[var.get()].is_mutable)
            {
                return Err(source_error(
                    *node,
                    "Capturing a mutable variable in a command or closure is not allowed",
                ));
            }
            Ok((*node, vars))
        })
        .collect()
}
