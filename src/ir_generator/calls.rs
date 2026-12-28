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
    pub(crate) fn lower_keyword_group(
        &mut self,
        node: NodeId,
        name: &[u8],
        output: RegId,
    ) -> Result<(), SourceError> {
        let decl_id = self.native_declaration(node, name)?;
        self.load_literal(node, output, Literal::Empty)?;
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
        self.emit(
            node,
            Instruction::Call {
                decl_id,
                src_dst: output,
            },
        )
    }
    pub(crate) fn lower_import(
        &mut self,
        node: NodeId,
        _input: Option<RegId>,
        output: RegId,
    ) -> Result<(), SourceError> {
        let Some(decl_id) = self
            .bindings
            .and_then(|bindings| bindings.import_commands.get(&node))
            .copied()
        else {
            return self.load_literal(node, output, Literal::Empty);
        };
        self.load_literal(node, output, Literal::Empty)?;
        self.emit(
            node,
            Instruction::RedirectOut {
                mode: RedirectMode::Caller,
            },
        )?;
        self.emit(
            node,
            Instruction::RedirectErr {
                mode: RedirectMode::Caller,
            },
        )?;
        self.emit(
            node,
            Instruction::Call {
                decl_id,
                src_dst: output,
            },
        )
    }
    pub(crate) fn lower_overlay(
        &mut self,
        node: NodeId,
        input: Option<RegId>,
        output: RegId,
    ) -> Result<(), SourceError> {
        if let AstNode::Overlay(crate::parser::OverlayAction::Hide {
            keep_env: Some(value),
            ..
        }) = *self.compiler.get_node(node)
        {
            let reg = self.next_register(value)?;
            self.lower_node(value, input, reg)?;
            self.emit(value, Instruction::Collect { src_dst: reg })?;
            self.emit(value, Instruction::PushPositional { src: reg })?;
        }
        self.lower_import(node, None, output)
    }
    pub(crate) fn lower_source(
        &mut self,
        node: NodeId,
        input: Option<RegId>,
        output: RegId,
    ) -> Result<(), SourceError> {
        let decl_id = self
            .bindings
            .and_then(|bindings| bindings.source_commands.get(&node))
            .copied()
            .ok_or_else(|| source_error(node, "source/run requires strict source preparation"))?;
        let modes = (self.redirect_out, self.redirect_err);
        self.redirect_out = RedirectMode::Value;
        self.redirect_err = RedirectMode::Caller;
        let mut pending = Vec::new();
        if let AstNode::Run { arguments, .. } = *self.compiler.get_node(node) {
            if let Some(resolution) = self.compiler.call_resolution.get(&node) {
                for argument in &resolution.ordered {
                    let value = match argument {
                        OrderedArg::Positional { value, .. } | OrderedArg::Spread { value, .. } => {
                            Some(*value)
                        }
                        OrderedArg::Named { value, .. } => *value,
                    };
                    let register = if let Some(value) = value {
                        let register = self.next_register(value)?;
                        self.lower_node(value, None, register)?;
                        self.emit(value, Instruction::Collect { src_dst: register })?;
                        Some(register)
                    } else {
                        None
                    };
                    pending.push((argument.clone(), register));
                }
            } else if self.compiler.calls[arguments.get()].parts.len() > 1 {
                return Err(source_error(
                    node,
                    "Script arguments require a resolved main entry point",
                ));
            }
        }
        self.redirect_out = modes.0;
        self.redirect_err = modes.1;
        for (argument, register) in pending {
            let instruction = match argument {
                OrderedArg::Positional { .. } => Instruction::PushPositional {
                    src: register.expect("positional"),
                },
                OrderedArg::Spread { .. } => Instruction::AppendRest {
                    src: register.expect("spread"),
                },
                OrderedArg::Named { name, .. } => {
                    let name = self
                        .builder
                        .data(name)
                        .map_err(|error| source_error(node, error))?;
                    match register {
                        Some(src) => Instruction::PushNamed {
                            name,
                            src,
                            attached: false,
                        },
                        None => Instruction::PushFlag { name },
                    }
                }
            };
            self.emit(node, instruction)?;
        }
        self.emit(node, Instruction::RedirectOut { mode: modes.0 })?;
        self.emit(node, Instruction::RedirectErr { mode: modes.1 })?;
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

    fn native_declaration(
        &self,
        node: NodeId,
        name: &[u8],
    ) -> Result<nu_protocol::DeclId, SourceError> {
        self.compiler
            .find_builtin(name)
            .and_then(|builtin| {
                self.bindings
                    .and_then(|bindings| bindings.builtins.get(&builtin))
                    .copied()
                    .or_else(|| self.compiler.runtime_commands.get(&builtin).copied())
            })
            .ok_or_else(|| {
                source_error(
                    node,
                    format!(
                        "{} requires its runtime builtin",
                        String::from_utf8_lossy(name)
                    ),
                )
            })
    }

    pub(crate) fn lower_collect(
        &mut self,
        node: NodeId,
        closure: Option<NodeId>,
        keep_env: bool,
        input: Option<RegId>,
        output: RegId,
    ) -> Result<(), SourceError> {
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
        self.emit(node, Instruction::CheckedCollect { src_dst: output })?;
        let Some(closure) = closure else {
            return Ok(());
        };
        let declaration = self.native_declaration(node, b"do")?;
        let modes = (self.redirect_out, self.redirect_err);
        self.redirect_out = RedirectMode::Value;
        self.redirect_err = RedirectMode::Caller;
        let function = self.next_register(closure)?;
        // The checked materialized value is the argument expression's `$in`.
        // Do not let generic input-dependency lowering collect it unchecked
        // before CheckedCollect has observed pending process failures.
        let previous_input = self.input_value.replace(output);
        let closure_result = self.lower_node(closure, None, function);
        self.input_value = previous_input;
        closure_result?;
        self.emit(closure, Instruction::Collect { src_dst: function })?;
        self.redirect_out = modes.0;
        self.redirect_err = modes.1;
        let argument = self.next_register(node)?;
        self.emit(
            node,
            Instruction::Clone {
                dst: argument,
                src: output,
            },
        )?;
        self.emit(closure, Instruction::PushPositional { src: function })?;
        self.emit(node, Instruction::PushPositional { src: argument })?;
        if keep_env {
            let name = self
                .builder
                .data("env")
                .map_err(|error| source_error(node, error))?;
            self.emit(node, Instruction::PushFlag { name })?;
        }
        self.emit(node, Instruction::RedirectOut { mode: modes.0 })?;
        self.emit(node, Instruction::RedirectErr { mode: modes.1 })?;
        self.emit(
            node,
            Instruction::Call {
                decl_id: declaration,
                src_dst: output,
            },
        )
    }

    pub(crate) fn lower_where(
        &mut self,
        node: NodeId,
        predicate: NodeId,
        input: Option<RegId>,
        output: RegId,
    ) -> Result<(), SourceError> {
        let declaration = self.native_declaration(node, b"where")?;
        let modes = (self.redirect_out, self.redirect_err);
        self.redirect_out = RedirectMode::Value;
        self.redirect_err = RedirectMode::Caller;
        let function = self.next_register(predicate)?;
        self.lower_node(predicate, None, function)?;
        self.emit(predicate, Instruction::Collect { src_dst: function })?;
        self.redirect_out = modes.0;
        self.redirect_err = modes.1;
        self.emit(predicate, Instruction::PushPositional { src: function })?;
        self.emit(node, Instruction::RedirectOut { mode: modes.0 })?;
        self.emit(node, Instruction::RedirectErr { mode: modes.1 })?;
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
                decl_id: declaration,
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

    pub(crate) fn lower_exit(
        &mut self,
        node: NodeId,
        code: Option<NodeId>,
        abort: bool,
        input: Option<RegId>,
        output: RegId,
    ) -> Result<(), SourceError> {
        let decl_id = self
            .compiler
            .find_builtin(b"exit")
            .and_then(|id| {
                self.bindings
                    .and_then(|bindings| bindings.builtins.get(&id))
                    .copied()
                    .or_else(|| self.compiler.runtime_commands.get(&id).copied())
            })
            .ok_or_else(|| source_error(node, "exit requires the runtime Exit builtin"))?;
        let modes = (self.redirect_out, self.redirect_err);
        self.redirect_out = RedirectMode::Value;
        self.redirect_err = RedirectMode::Caller;
        let argument = if let Some(code) = code {
            let register = self.next_register(code)?;
            self.lower_node(code, None, register)?;
            self.emit(code, Instruction::Collect { src_dst: register })?;
            Some(register)
        } else {
            None
        };
        self.redirect_out = modes.0;
        self.redirect_err = modes.1;
        // Nested argument evaluation must finish before touching the shared arg stack.
        if let Some(register) = argument {
            self.emit(
                code.expect("exit code"),
                Instruction::PushPositional { src: register },
            )?;
        }
        if abort {
            let name = self
                .builder
                .data("abort")
                .map_err(|error| source_error(node, error))?;
            self.emit(node, Instruction::PushFlag { name })?;
        }
        self.emit(node, Instruction::RedirectOut { mode: modes.0 })?;
        self.emit(node, Instruction::RedirectErr { mode: modes.1 })?;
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
        if matches!(self.compiler.get_node(node), AstNode::PluginUse(_))
            && !self.compiler.call_resolution.contains_key(&node)
        {
            return Err(source_error(
                node,
                "plugin use requires the plugin feature and import preparation",
            ));
        }
        let call = self.compiler.get_call(node);
        let resolution = self.compiler.call_resolution.get(&node);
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
        if let Some(resolution) = resolution
            && let Decl::Builtin(id) = resolution.decl_id
            && self.compiler.runtime_keywords.contains(&id)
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
                    // Materialize each argument before the next expression can produce side effects.
                    self.emit(value, Instruction::Collect { src_dst: reg })?;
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
            AstNode::Def { .. } | AstNode::Closure { .. } | AstNode::RowCondition { .. } => vec![],
            AstNode::Collect { .. } => vec![],
            AstNode::Source { .. } => vec![],
            AstNode::Run { arguments, .. } => compiler.calls[arguments.get()]
                .parts
                .iter()
                .skip(1)
                .copied()
                .collect(),
            AstNode::Where { predicate } | AstNode::Not(predicate) => vec![*predicate],
            AstNode::Block(id) => compiler.blocks[id.get()].nodes.clone(),
            AstNode::Pipeline(id) => compiler.pipelines[id.get()]
                .nodes
                .first()
                .copied()
                .into_iter()
                .collect(),
            AstNode::Call(id) | AstNode::PluginUse(id) => compiler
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
                    .collect()
            }
            AstNode::Statement(expr)
            | AstNode::Spread(expr)
            | AstNode::Return(Some(expr))
            | AstNode::Exit {
                code: Some(expr), ..
            } => {
                vec![*expr]
            }
            AstNode::Let { initializer, .. } => vec![*initializer],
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
