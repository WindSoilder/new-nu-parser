//! Calls use registered engine declarations and an explicitly ordered argument list.
use super::{IrGenerator, source_error};
use crate::{
    errors::SourceError,
    id::{NodeId, PipelineId},
    parser::AstNode,
    resolver::{Decl, OrderedArg},
};
use nu_protocol::{
    OutDest, RegId,
    ir::{Instruction, Literal, RedirectMode},
};

impl IrGenerator<'_> {
    pub(crate) fn lower_import(
        &mut self,
        node: NodeId,
        input: Option<RegId>,
        output: RegId,
    ) -> Result<(), SourceError> {
        let import = self
            .compiler
            .imports
            .get(&node)
            .ok_or_else(|| source_error(node, "Module import has no resolved bindings"))?;
        let bindings = self
            .bindings
            .ok_or_else(|| source_error(node, "Module imports require runtime registration"))?;
        let module_id = bindings
            .modules
            .get(&import.module)
            .copied()
            .ok_or_else(|| source_error(node, "Imported module has no runtime ID"))?;
        let AstNode::Use { module, .. } = *self.compiler.get_node(node) else {
            return Err(source_error(node, "Expected an import"));
        };
        let mut pattern = nu_protocol::ast::ImportPattern::new();
        pattern.head.name = self
            .compiler
            .sources
            .paths
            .get(&node)
            .and_then(|(_, value)| value.as_str().ok())
            .map(str::as_bytes)
            .map(Vec::from)
            .unwrap_or(
                crate::modules::text(self.compiler, module)
                    .unwrap_or_default()
                    .into_bytes(),
            );
        pattern.head.id = Some(module_id);
        pattern.head.span = self.span(module);
        pattern.constants = import
            .constants
            .values()
            .filter_map(|node| {
                self.compiler
                    .var_resolution
                    .get(node)
                    .and_then(|var| bindings.variables.get(var))
                    .copied()
            })
            .collect();
        self.parser_info(
            node,
            "import_pattern",
            nu_protocol::ir::ParserInfo::ImportPattern(Box::new(pattern)),
        )?;
        self.keyword_call(node, b"use", input, output)
    }

    pub(crate) fn lower_source(
        &mut self,
        node: NodeId,
        input: Option<RegId>,
        output: RegId,
    ) -> Result<(), SourceError> {
        let root = self
            .compiler
            .sources
            .sourced
            .get(&node)
            .copied()
            .ok_or_else(|| source_error(node, "Source has no local frontend registration"))?;
        let block = self
            .bindings
            .and_then(|b| b.blocks.get(&node))
            .copied()
            .ok_or_else(|| source_error(node, "Source has no runtime block"))?;
        let span = self.compiler.get_span(root);
        let path = self
            .compiler
            .file_offsets
            .iter()
            .find(|(_, start, end)| *start <= span.start && span.end <= *end)
            .map(|(name, _, _)| name.clone())
            .ok_or_else(|| source_error(node, "Source has no filename"))?;
        let argument = self.next_register(node)?;
        self.load_string(node, argument, &path)?;
        self.emit(node, Instruction::PushPositional { src: argument })?;
        self.parser_info(
            node,
            "block_id",
            nu_protocol::ir::ParserInfo::BlockId(block),
        )?;
        self.parser_info(
            node,
            "block_id_name",
            nu_protocol::ir::ParserInfo::Path(path),
        )?;
        self.keyword_call(
            node,
            if matches!(self.compiler.get_node(node), AstNode::SourceEnv { .. }) {
                b"source-env"
            } else {
                b"source"
            },
            input,
            output,
        )
    }

    fn parser_info(
        &mut self,
        node: NodeId,
        name: &str,
        info: nu_protocol::ir::ParserInfo,
    ) -> Result<(), SourceError> {
        let name = self.builder.data(name).map_err(|e| source_error(node, e))?;
        self.emit(
            node,
            Instruction::PushParserInfo {
                name,
                info: Box::new(info),
            },
        )
    }

    fn keyword_call(
        &mut self,
        node: NodeId,
        name: &[u8],
        input: Option<RegId>,
        output: RegId,
    ) -> Result<(), SourceError> {
        let builtin = self
            .compiler
            .find_builtin(name)
            .ok_or_else(|| source_error(node, "Parser keyword is not available in the runtime"))?;
        let decl_id = self
            .bindings
            .and_then(|b| b.builtins.get(&builtin))
            .copied()
            .ok_or_else(|| source_error(node, "Parser keyword has no runtime ID"))?;
        self.emit(
            node,
            Instruction::RedirectOut {
                mode: self.redirect_out,
            },
        )?;
        self.emit(
            node,
            Instruction::RedirectErr {
                mode: self.redirect_err,
            },
        )?;
        if let Some(input) = input {
            if input != output {
                self.emit(
                    node,
                    Instruction::Move {
                        dst: output,
                        src: input,
                    },
                )?;
            }
        } else {
            self.load_literal(node, output, Literal::Empty)?;
        }
        self.emit(
            node,
            Instruction::Call {
                decl_id,
                src_dst: output,
            },
        )
    }

    pub(crate) fn lower_pipeline(
        &mut self,
        node: NodeId,
        id: PipelineId,
        input: Option<RegId>,
        output: RegId,
    ) -> Result<(), SourceError> {
        let pipeline = &self.compiler.pipelines[id.get()];
        let (old_out, old_err) = (self.redirect_out, self.redirect_err);
        for (i, &child) in pipeline.nodes.iter().enumerate() {
            if let Some(&pipe) = pipeline.nexts.get(i) {
                let connector = *self.compiler.get_node(pipe);
                if let AstNode::PipeElement {
                    redirection: Some(redirection),
                    ..
                } = self.compiler.get_node(child)
                {
                    let conflict = match self.compiler.get_node(*redirection) {
                        AstNode::OutRedirect { .. } => connector == AstNode::OutErrPipe,
                        AstNode::ErrRedirect { .. } | AstNode::OutErrRedirect { .. } => {
                            matches!(connector, AstNode::ErrPipe | AstNode::OutErrPipe)
                        }
                        _ => false,
                    };
                    if conflict {
                        return Err(source_error(
                            pipe,
                            "The same output stream cannot be redirected to both a file and a pipe",
                        ));
                    }
                }
                self.redirect_out = if connector == AstNode::ErrPipe {
                    RedirectMode::Inherit
                } else {
                    RedirectMode::Pipe
                };
                self.redirect_err = if matches!(connector, AstNode::ErrPipe | AstNode::OutErrPipe) {
                    RedirectMode::Pipe
                } else {
                    old_err
                };
                // A downstream command can explicitly require separately captured streams.
                let next = pipeline.nodes[i + 1];
                let expr = match self.compiler.get_node(next) {
                    AstNode::PipeElement { expr, .. } => *expr,
                    _ => next,
                };
                if let Some(resolution) = self.compiler.call_resolution.get(&expr)
                    && let Decl::Builtin(id) = resolution.decl_id
                    && let Some((out, err)) = self.compiler.command_redirections.get(&id)
                {
                    if connector != AstNode::OutErrPipe
                        && let Some(out) = out
                        && !(connector == AstNode::ErrPipe && matches!(out, OutDest::PipeRaw))
                    {
                        self.redirect_out = redirect_mode(out);
                    }
                    if connector == AstNode::Pipe
                        && let Some(err) = err
                    {
                        self.redirect_err = redirect_mode(err);
                    }
                }
            } else {
                self.redirect_out = old_out;
                self.redirect_err = old_err;
            }
            self.lower_node(child, if i == 0 { input } else { Some(output) }, output)?;
            if matches!(self.redirect_err, RedirectMode::Pipe) {
                self.emit(child, Instruction::CheckErrRedirected { src: output })?;
            }
        }
        self.redirect_out = old_out;
        self.redirect_err = old_err;
        let _ = node;
        Ok(())
    }

    pub(crate) fn lower_call(
        &mut self,
        node: NodeId,
        input: Option<RegId>,
        output: RegId,
    ) -> Result<(), SourceError> {
        if self.compiler.prepared_plugin_imports.contains_key(&node) {
            return self.load_literal(node, output, Literal::Nothing);
        }
        if let Some(help) = self.compiler.plugin_use_help.get(&node) {
            return self.load_string(node, output, help);
        }
        let call = self.compiler.get_call(node);
        let resolution = self.compiler.call_resolution.get(&node);
        if let Some(resolution) = resolution
            && let Decl::Builtin(id) = resolution.decl_id
            && self.compiler.runtime_keywords.contains(&id)
            && self
                .compiler
                .builtin_signatures
                .get(&id)
                .is_some_and(|s| s.name == "collect")
        {
            return self.lower_collect(node, input, output);
        }
        let external =
            call.has_caret || resolution.is_none() || resolution.is_some_and(|r| r.external);
        let parts = resolution
            .and_then(|r| r.expanded_parts.as_deref())
            .unwrap_or(&call.parts);
        let decl_id = if external {
            let id = self.compiler.find_builtin(b"run-external").ok_or_else(|| {
                source_error(
                    node,
                    "External calls require run-external in the runtime context",
                )
            })?;
            self.bindings
                .and_then(|bindings| bindings.builtins.get(&id))
                .copied()
                .or_else(|| self.compiler.runtime_commands.get(&id).copied())
        } else {
            match resolution.expect("resolved call").decl_id {
                Decl::Builtin(id) => self
                    .bindings
                    .and_then(|bindings| bindings.builtins.get(&id))
                    .copied()
                    .or_else(|| self.compiler.runtime_commands.get(&id).copied()),
                Decl::Custom(id) => self
                    .bindings
                    .and_then(|bindings| bindings.declarations.get(&id))
                    .copied(),
            }
        }
        .ok_or_else(|| source_error(node, "Command has no executable runtime registration"))?;
        let is_parser_wrapper = call.parts.first().is_some_and(|head| {
            let name = self.compiler.get_span_contents(*head);
            name == b"where" || name == b"run" || name == b"source" || name == b"source-env"
        });
        if let Some(resolution) = resolution
            && let Decl::Builtin(id) = resolution.decl_id
            && self.compiler.runtime_keywords.contains(&id)
            && !is_parser_wrapper
        {
            return Err(source_error(
                node,
                "Parser declarations require direct declaration lowering",
            ));
        }
        let args = if external {
            parts
                .iter()
                .copied()
                .map(|value| match self.compiler.get_node(value) {
                    AstNode::Spread(inner) => OrderedArg::Spread {
                        value: *inner,
                        binding: None,
                    },
                    _ => OrderedArg::Positional {
                        value,
                        binding: None,
                    },
                })
                .collect::<Vec<_>>()
        } else {
            resolution.expect("resolved call").ordered.clone()
        };
        let (out_mode, err_mode) = (self.redirect_out, self.redirect_err);
        self.redirect_out = RedirectMode::Value;
        self.redirect_err = RedirectMode::Caller;
        let mut pending = vec![];
        // No Push instruction may precede argument evaluation: nested calls share the arg stack.
        let mut skip_attached = false;
        for (index, arg) in args.iter().cloned().enumerate() {
            if skip_attached {
                skip_attached = false;
                continue;
            }
            let (source, mut value) = match &arg {
                OrderedArg::Positional { value, .. } | OrderedArg::Spread { value, .. } => {
                    (*value, Some(*value))
                }
                OrderedArg::Named { source, value, .. } => (*source, *value),
            };
            let mut attached_prefix = None;
            if external
                && let Some(flag) = value
                && matches!(
                    self.compiler.get_node(flag),
                    AstNode::FlagLong(_) | AstNode::FlagShort(_) | AstNode::FlagShortGroup(_)
                )
                && let Some(OrderedArg::Positional { value: next, .. }) = args.get(index + 1)
                && self
                    .compiler
                    .source
                    .get(self.compiler.spans[flag.get()].end..self.compiler.spans[next.get()].start)
                    .is_some_and(|gap| {
                        gap.starts_with(b"=") && (gap.len() == 1 || gap.get(1) == Some(&b'('))
                    })
            {
                attached_prefix = Some(format!("{}=", self.compiler.node_as_str(flag)));
                value = Some(*next);
                skip_attached = true;
            }
            let reg = value
                .map(|value| -> Result<RegId, SourceError> {
                    let reg = self.next_register(value)?;
                    if attached_prefix.is_some()
                        && matches!(
                            self.compiler.get_node(value),
                            AstNode::Variable | AstNode::MemberAccess { .. }
                        )
                    {
                        self.load_string(value, reg, self.compiler.get_span_contents(value))?;
                    } else if matches!(
                        self.compiler.get_node(value),
                        AstNode::FlagLong(_) | AstNode::FlagShort(_) | AstNode::FlagShortGroup(_)
                    ) {
                        let text = self.compiler.node_as_str(value).to_owned();
                        let data = self
                            .builder
                            .data(text)
                            .map_err(|e| source_error(value, e))?;
                        self.load_literal(value, reg, Literal::String(data))?;
                    } else {
                        self.lower_node(value, None, reg)?;
                    }
                    if let Some(prefix) = attached_prefix {
                        let combined = self.next_register(value)?;
                        self.load_string(value, combined, prefix)?;
                        self.emit(
                            value,
                            Instruction::StringAppend {
                                src_dst: combined,
                                val: reg,
                            },
                        )?;
                        self.emit(
                            value,
                            Instruction::Move {
                                dst: reg,
                                src: combined,
                            },
                        )?;
                    }
                    // Finish potentially lazy arguments before later effects. Scalar
                    // syntax and ordinary variables already hold collected values.
                    self.collect_value(value, reg)?;
                    if external
                        && matches!(
                            self.compiler.get_node(value),
                            AstNode::Name | AstNode::String
                        )
                    {
                        self.emit(
                            value,
                            Instruction::GlobFrom {
                                src_dst: reg,
                                no_expand: matches!(
                                    self.compiler.get_span_contents(value).first(),
                                    Some(b'\'' | b'"')
                                ),
                            },
                        )?;
                    }
                    Ok(reg)
                })
                .transpose()?;
            pending.push((source, arg, reg));
        }
        self.redirect_out = out_mode;
        self.redirect_err = err_mode;
        for (source, arg, reg) in pending {
            let instruction = match arg {
                OrderedArg::Positional { .. } => Instruction::PushPositional {
                    src: reg.expect("positional"),
                },
                OrderedArg::Spread { .. } => Instruction::AppendRest {
                    src: reg.expect("spread"),
                },
                OrderedArg::Named {
                    name,
                    short,
                    attached,
                    ..
                } => {
                    let short_only = name.is_empty();
                    let name = if short_only {
                        short.map(|c| c.to_string()).unwrap_or_default()
                    } else {
                        name
                    };
                    let name = self
                        .builder
                        .data(name)
                        .map_err(|e| source_error(source, e))?;
                    match reg {
                        Some(src) if short_only => Instruction::PushShortNamed { short: name, src },
                        None if short_only => Instruction::PushShortFlag { short: name },
                        Some(src) => Instruction::PushNamed {
                            name,
                            src,
                            attached,
                        },
                        None => Instruction::PushFlag { name },
                    }
                }
            };
            self.emit(source, instruction)?;
        }
        self.emit(node, Instruction::RedirectOut { mode: out_mode })?;
        self.emit(node, Instruction::RedirectErr { mode: err_mode })?;
        if let Some(input) = input {
            if input != output {
                self.emit(
                    node,
                    Instruction::Move {
                        dst: output,
                        src: input,
                    },
                )?;
            }
        } else {
            self.load_literal(node, output, Literal::Empty)?;
        }
        self.emit(
            node,
            Instruction::Call {
                decl_id,
                src_dst: output,
            },
        )
    }

    fn lower_collect(
        &mut self,
        node: NodeId,
        input: Option<RegId>,
        output: RegId,
    ) -> Result<(), SourceError> {
        if let Some(src) = input {
            if src != output {
                self.emit(node, Instruction::Move { dst: output, src })?;
            }
        } else {
            self.load_literal(node, output, Literal::Empty)?;
        }
        self.emit(node, Instruction::CheckedCollect { src_dst: output })?;
        let closure = self.compiler.call_resolution[&node]
            .ordered
            .iter()
            .find_map(|arg| {
                if let OrderedArg::Positional { value, .. } = arg {
                    Some(*value)
                } else {
                    None
                }
            });
        if let Some(closure) = closure {
            let closure_reg = self.next_register(closure)?;
            let modes = (self.redirect_out, self.redirect_err);
            self.redirect_out = RedirectMode::Value;
            self.redirect_err = RedirectMode::Caller;
            let result = self.lower_node(closure, None, closure_reg);
            self.redirect_out = modes.0;
            self.redirect_err = modes.1;
            result?;
            let argument = self.next_register(node)?;
            self.emit(
                node,
                Instruction::Clone {
                    dst: argument,
                    src: output,
                },
            )?;
            self.emit(node, Instruction::PushPositional { src: closure_reg })?;
            self.emit(node, Instruction::PushPositional { src: argument })?;
            self.keyword_call(node, b"do", Some(output), output)?;
        }
        Ok(())
    }
}

fn redirect_mode(dest: &OutDest) -> RedirectMode {
    match dest {
        OutDest::Pipe => RedirectMode::Pipe,
        OutDest::PipeRaw => RedirectMode::PipeRaw,
        OutDest::PipeSeparate => RedirectMode::PipeSeparate,
        OutDest::Value => RedirectMode::Value,
        OutDest::Null => RedirectMode::Null,
        OutDest::Print => RedirectMode::Print,
        _ => RedirectMode::Inherit,
    }
}

/// Whether a node reads its incoming input. Later pipeline elements have their
/// own input, and executable declaration bodies start independent input scopes.
pub(super) fn input_dependencies(compiler: &crate::compiler::Compiler) -> Vec<bool> {
    fn visit(
        compiler: &crate::compiler::Compiler,
        node: NodeId,
        cache: &mut [Option<bool>],
    ) -> bool {
        if let Some(value) = cache[node.get()] {
            return value;
        }
        let children = match compiler.get_node(node) {
            AstNode::Variable => {
                let value = compiler.get_span_contents(node) == b"$in";
                cache[node.get()] = Some(value);
                return value;
            }
            AstNode::Def { .. }
            | AstNode::TypeAlias { .. }
            | AstNode::Module { .. }
            | AstNode::Export { .. }
            | AstNode::Hide { .. }
            | AstNode::Closure { .. } => vec![],
            AstNode::Use { module, members } => {
                [Some(*module), *members].into_iter().flatten().collect()
            }
            AstNode::Where { call } => vec![*call],
            AstNode::Run { call } => vec![*call],
            AstNode::Source { call } => vec![*call],
            AstNode::SourceEnv { call } => vec![*call],
            AstNode::ExportEnv { block } => vec![*block],
            AstNode::OverlayNew { .. } => vec![],
            AstNode::OverlayUse { module, members } => {
                [Some(*module), *members].into_iter().flatten().collect()
            }
            AstNode::OverlayHide { .. } => vec![],
            AstNode::Block(id) => compiler.blocks[id.get()].nodes.clone(),
            AstNode::Pipeline(id) => compiler.pipelines[id.get()]
                .nodes
                .first()
                .copied()
                .into_iter()
                .collect(),
            AstNode::Call(id) => compiler
                .call_resolution
                .get(&node)
                .and_then(|r| r.expanded_parts.clone())
                .unwrap_or_else(|| compiler.calls[id.get()].parts.clone()),
            AstNode::List(id) => compiler.lists[id.get()].items.clone(),
            AstNode::Record(id) => compiler.records[id.get()]
                .pairs
                .iter()
                .flat_map(|(k, v)| [*k, *v])
                .collect(),
            AstNode::Table(id) => {
                let table = &compiler.tables[id.get()];
                std::iter::once(table.header)
                    .chain(table.cols.iter().flatten().copied())
                    .collect()
            }
            AstNode::StringInterp(id) => compiler.string_interps[id.get()].parts.clone(),
            AstNode::BinaryOp { lhs, rhs, .. } | AstNode::Range { lhs, rhs } => vec![*lhs, *rhs],
            AstNode::RangeBounds {
                start, next, end, ..
            } => [*start, *next, *end].into_iter().flatten().collect(),
            AstNode::RestPattern(variable) => variable.iter().copied().collect(),
            AstNode::Not(operand) => vec![*operand],
            AstNode::MemberAccess { target, .. } => vec![*target],
            AstNode::PipeElement { expr, redirection } => {
                [Some(*expr), *redirection].into_iter().flatten().collect()
            }
            AstNode::OutRedirect { target, .. }
            | AstNode::ErrRedirect { target, .. }
            | AstNode::OutErrRedirect { target, .. } => vec![*target],
            AstNode::Try { try_block, .. } => vec![*try_block],
            AstNode::Match(id) => {
                let matched = &compiler.matches[id.get()];
                std::iter::once(matched.target)
                    .chain(matched.match_arms.iter().map(|(_, body)| *body))
                    .chain(matched.guards.iter().flatten().copied())
                    .collect()
            }
            AstNode::Statement(expr) | AstNode::Spread(expr) | AstNode::Return(Some(expr)) => {
                vec![*expr]
            }
            AstNode::Let { initializer, .. } | AstNode::Const { initializer, .. } => {
                vec![*initializer]
            }
            AstNode::If {
                condition,
                then_block,
                else_block,
            } => [Some(*condition), Some(*then_block), *else_block]
                .into_iter()
                .flatten()
                .collect(),
            AstNode::While { condition, block } => vec![*condition, *block],
            AstNode::For { range, block, .. } => vec![*range, *block],
            AstNode::Loop { block } => vec![*block],
            _ => vec![],
        };
        let value = children
            .into_iter()
            .any(|child| visit(compiler, child, cache));
        cache[node.get()] = Some(value);
        value
    }
    let mut cache = vec![None; compiler.ast_nodes.len()];
    for i in 0..cache.len() {
        visit(compiler, NodeId::new(i), &mut cache);
    }
    cache
        .into_iter()
        .map(|value| value.unwrap_or(false))
        .collect()
}
