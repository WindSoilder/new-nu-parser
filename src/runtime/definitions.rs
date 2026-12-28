//! Runtime signatures and executable block envelopes, built solely from local AST nodes.
use super::{RuntimeBindings, field_name, runtime_type};
use crate::{
    compiler::Compiler,
    errors::SourceError,
    id::NodeId,
    ir_generator::{IrGenerator, source_error},
    parser::AstNode,
    resolver::Decl,
};
use nu_protocol::{
    BlockId, DeclId, Flag, PositionalArg, Signature, SyntaxShape, Value, VarId,
    ast::Block,
    engine::{ScopeBindings, StateWorkingSet},
};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

pub(super) fn register(
    compiler: &Compiler,
    bindings: &mut RuntimeBindings,
    working_set: &mut StateWorkingSet<'_>,
) -> Result<(), Vec<SourceError>> {
    // Allocate every executable block before compiling any body, so recursion and
    // mutually recursive commands use stable engine IDs.
    let snippets = super::attributes::example_snippets(compiler);
    let mut bodies = vec![];
    for (index, ast) in compiler.ast_nodes.iter().enumerate() {
        let node = NodeId::new(index);
        if snippets.contains(&node) {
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
            AstNode::RowCondition { block, .. } => (None, *block, false, "row condition".into()),
            _ => continue,
        };
        let mut signature = signature(compiler, bindings, params, name).map_err(|e| vec![e])?;
        if let AstNode::RowCondition { row, .. } = ast {
            let mut parameter = PositionalArg::new("it", SyntaxShape::Any);
            parameter.var_id = Some(bindings.variables[&compiler.var_resolution[row]]);
            signature.required_positional.push(parameter);
        }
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
                    compiler,
                    working_set,
                    node,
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
                    compiler,
                    working_set,
                    node,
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
    for frame in &compiler.scope {
        if let Some(scope) = scope_bindings(compiler, bindings, frame.node_id) {
            bindings.scopes.insert(frame.node_id, scope);
        }
    }
    let captures = captures(compiler, bindings, &bodies).map_err(|e| vec![e])?;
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
        block.scope_bindings = scope_bindings(compiler, bindings, body);
        let mut generator = IrGenerator::with_bindings(compiler, bindings);
        generator.generate_root(body);
        working_set.get_block_mut(id).ir_block = Some(generator.finish()?);
    }
    Ok(())
}

fn add_declaration(
    _compiler: &Compiler,
    working_set: &mut StateWorkingSet<'_>,
    _node: NodeId,
    command: Box<dyn nu_protocol::engine::Command>,
) -> DeclId {
    working_set.enter_scope();
    let id = working_set.add_decl(command);
    working_set.exit_scope();
    id
}

pub(super) fn scope_bindings(
    compiler: &Compiler,
    bindings: &RuntimeBindings,
    body: NodeId,
) -> Option<Arc<ScopeBindings>> {
    let mut result = ScopeBindings {
        span: Some(bindings.span(compiler.get_span(body))),
        ..Default::default()
    };
    let mut frames = vec![];
    if let Some((index, _)) = compiler
        .scope
        .iter()
        .enumerate()
        .find(|(_, frame)| frame.node_id == body)
    {
        let mut current = Some(crate::id::ScopeId::new(index));
        while let Some(id) = current {
            frames.push(&compiler.scope[id.get()]);
            current = compiler.scope[id.get()].parent;
        }
    }
    for frame in frames.into_iter().rev() {
        for (name, builtin) in &frame.runtime_commands {
            if let Some(id) = bindings.builtins.get(builtin) {
                if !frame.hidden.runtime_commands.contains(id) {
                    result.decls.insert(name.clone(), *id);
                }
            }
        }
        for (name, node) in &frame.decls {
            if frame.runtime_commands.contains_key(name)
                || compiler
                    .decl_resolution
                    .get(node)
                    .is_some_and(|id| frame.hidden.local_commands.contains(id))
            {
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
        for (name, node) in &frame.modules {
            if let Some(id) = bindings.modules.get(node) {
                result.modules.insert(name.clone(), *id);
            }
        }
        for id in &frame.hidden.used_runtime_commands {
            result.visibility.use_decl_id(id);
        }
        for id in &frame.hidden.used_local_commands {
            if let Some(id) = bindings.declarations.get(id) {
                result.visibility.use_decl_id(id);
            }
        }
        for id in &frame.hidden.runtime_commands {
            result.visibility.hide_decl_id(id);
        }
        for id in &frame.hidden.local_commands {
            if let Some(id) = bindings.declarations.get(id) {
                result.visibility.hide_decl_id(id);
            }
        }
    }
    (!result.is_empty()).then(|| Arc::new(result))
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
        let shape = compiler
            .type_info
            .as_ref()
            .map_or(SyntaxShape::Any, |types| {
                runtime_type(compiler, types, compiler.node_types[node.get()]).to_shape()
            });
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
                let mut positional =
                    PositionalArg::new(compiler.node_as_str(name).trim_start_matches('$'), shape);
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
    let mut value = crate::const_eval::evaluate(
        compiler,
        node,
        &compiler.var_resolution,
        &compiler.constants,
        &compiler.call_resolution,
    )?;
    let _ = value.recurse_mut::<std::convert::Infallible>(&mut |child| {
        let span = child.span();
        child.set_span(bindings.span(crate::compiler::Span::new(span.start, span.end)));
        Ok(())
    });
    Ok(value)
}

fn captures(
    compiler: &Compiler,
    bindings: &RuntimeBindings,
    bodies: &[(NodeId, NodeId, BlockId)],
) -> Result<HashMap<NodeId, Vec<VarId>>, SourceError> {
    // Only named/resolved variables can participate in captures. An arena may
    // retain unused slots after preparation rewrites a synthetic binding.
    let definitions: HashMap<_, _> = bindings
        .variable_definitions
        .iter()
        .map(|(var, node)| (*var, compiler.get_span(*node)))
        .collect();
    let owned = |node: NodeId, body: NodeId, var: VarId| {
        let a = compiler.get_span(body);
        let d = definitions[&var];
        (a.start <= d.start && d.end <= a.end)
            || match compiler.get_node(node) {
                AstNode::Def { params, .. }
                | AstNode::Closure {
                    params: Some(params),
                    ..
                } => {
                    let p = compiler.get_span(*params);
                    p.start <= d.start && d.end <= p.end
                }
                AstNode::RowCondition { row, .. } => compiler.var_resolution.get(row) == Some(&var),
                _ => false,
            }
    };
    // Alias argument expressions retain their definition-site spans. Include
    // those virtual children when finding free variables and called commands.
    let mut effective = HashMap::new();
    for (node, body, _) in bodies {
        let mut spans = vec![compiler.get_span(*body)];
        loop {
            let before = spans.len();
            for (call, resolution) in &compiler.call_resolution {
                let call_span = compiler.get_span(*call);
                if spans
                    .iter()
                    .any(|span| span.start <= call_span.start && call_span.end <= span.end)
                    && let Some(parts) = &resolution.expanded_parts
                {
                    for &part in parts {
                        let span = compiler.get_span(part);
                        if !spans.contains(&span) {
                            spans.push(span);
                        }
                    }
                }
            }
            if spans.len() == before {
                break;
            }
        }
        effective.insert(*node, spans);
    }
    let effective_contains = |node: NodeId, usage: NodeId| {
        let usage = compiler.get_span(usage);
        effective[&node]
            .iter()
            .any(|span| span.start <= usage.start && usage.end <= span.end)
    };
    let effective_owned = |node: NodeId, body: NodeId, var: VarId| {
        owned(node, body, var)
            || effective[&node].iter().skip(1).any(|span| {
                let definition = definitions[&var];
                span.start <= definition.start && definition.end <= span.end
            })
    };
    let mut result: HashMap<NodeId, HashSet<VarId>> = bodies
        .iter()
        .map(|(node, body, _)| {
            let free = compiler
                .var_resolution
                .iter()
                .filter_map(|(usage, var)| {
                    (effective_contains(*node, *usage) && !effective_owned(*node, *body, *var))
                        .then_some(*var)
                })
                .collect();
            (*node, free)
        })
        .collect();
    loop {
        let previous = result.clone();
        for (node, body, _) in bodies {
            for (call, resolution) in &compiler.call_resolution {
                if effective_contains(*node, *call)
                    && let Decl::Custom(decl) = resolution.decl_id
                    && let Some(captures) = previous.get(&compiler.decl_nodes[decl.get()])
                {
                    result
                        .get_mut(node)
                        .expect("registered executable body")
                        .extend(
                            captures
                                .iter()
                                .filter(|var| !effective_owned(*node, *body, **var))
                                .copied(),
                        );
                }
            }
        }
        if previous == result {
            break;
        }
    }
    result
        .into_iter()
        .map(|(node, vars)| {
            let mut vars: Vec<_> = vars.into_iter().collect();
            vars.sort();
            if vars
                .iter()
                .any(|var| compiler.variables[var.get()].is_mutable)
            {
                return Err(source_error(
                    node,
                    "Capturing a mutable variable in a command or closure is not allowed",
                ));
            }
            Ok((node, vars))
        })
        .collect()
}
