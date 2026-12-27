//! Native handlers, pure match patterns, and explicit file redirection.
use super::{IrGenerator, literal, source_error};
use crate::{
    errors::SourceError,
    id::{MatchId, NodeId},
    parser::AstNode,
};
use nu_protocol::{
    Range, RegId, Value,
    ast::{MatchPattern, Pattern, RangeInclusion},
    ir::{Instruction, Literal, RedirectMode},
};

impl IrGenerator<'_> {
    pub(crate) fn lower_try(
        &mut self,
        node: NodeId,
        body: NodeId,
        catch: Option<NodeId>,
        finally: Option<NodeId>,
        input: Option<RegId>,
        output: RegId,
    ) -> Result<(), SourceError> {
        let error = self.builder.label();
        let cleanup = self.builder.label();
        let end = self.builder.label();
        let depth = self.handler_depth;
        let catches = catch.is_some() || finally.is_none();
        if finally.is_some() {
            self.branch(
                node,
                Instruction::FinallyInto {
                    index: 0,
                    dst: output,
                },
                cleanup,
            )?;
        }
        if catches {
            let instruction = if catch.is_some() {
                Instruction::OnErrorInto {
                    index: 0,
                    dst: output,
                }
            } else {
                Instruction::OnError { index: 0 }
            };
            self.branch(node, instruction, error)?;
        }
        self.handler_depth = depth + usize::from(finally.is_some()) + usize::from(catches);
        self.lower_node(body, input, output)?;
        if finally.is_some() || catch.is_some() {
            self.emit(node, Instruction::TryCollect { src_dst: output })?;
        } else {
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
            self.emit(node, Instruction::DrainIfEnd { src: output })?;
        }
        if catches {
            self.emit(node, Instruction::PopErrorHandler)?;
        }
        self.handler_depth = depth + usize::from(finally.is_some());
        if finally.is_some() {
            self.emit(node, Instruction::BeginFinally)?;
        }
        if catches {
            self.branch(
                node,
                Instruction::Jump { index: 0 },
                if finally.is_some() { cleanup } else { end },
            )?;
            self.set_label(node, error)?;
            if let Some(catch) = catch {
                let body = if let AstNode::Closure { params, block } =
                    *self.compiler.get_node(catch)
                {
                    if let Some(params) = params {
                        let params = self.compiler.get_params(params);
                        if let Some(&parameter) = params.nodes.first()
                            && let AstNode::PosParam { name, .. } =
                                *self.compiler.get_node(parameter)
                        {
                            let value = self.next_register(catch)?;
                            self.emit(
                                catch,
                                Instruction::Clone {
                                    dst: value,
                                    src: output,
                                },
                            )?;
                            let var_id = self.variable_id(name)?;
                            self.emit(catch, Instruction::StoreVariable { var_id, src: value })?;
                        }
                    }
                    block
                } else {
                    catch
                };
                self.lower_node(body, Some(output), output)?;
            } else {
                self.load_literal(node, output, Literal::Empty)?;
            }
            if finally.is_some() {
                self.emit(node, Instruction::TryCollect { src_dst: output })?;
                self.emit(node, Instruction::BeginFinally)?;
            }
        }
        if let Some(finally) = finally {
            self.set_label(node, cleanup)?;
            let preserved = self.next_register(node)?;
            self.emit(
                node,
                Instruction::Move {
                    dst: preserved,
                    src: output,
                },
            )?;
            self.emit(
                node,
                Instruction::Clone {
                    dst: output,
                    src: preserved,
                },
            )?;
            self.lower_node(finally, Some(output), output)?;
            self.emit(
                node,
                Instruction::Move {
                    dst: output,
                    src: preserved,
                },
            )?;
            self.emit(node, Instruction::EndFinally)?;
        }
        self.handler_depth = depth;
        self.set_label(node, end)
    }

    pub(crate) fn lower_match(
        &mut self,
        node: NodeId,
        id: MatchId,
        input: Option<RegId>,
        output: RegId,
    ) -> Result<(), SourceError> {
        let matched = &self.compiler.matches[id.get()];
        let target = self.next_register(node)?;
        let modes = (self.redirect_out, self.redirect_err);
        self.redirect_out = RedirectMode::Value;
        self.redirect_err = RedirectMode::Caller;
        self.lower_node(matched.target, None, target)?;
        self.redirect_out = modes.0;
        self.redirect_err = modes.1;
        self.emit(node, Instruction::Collect { src_dst: target })?;
        let end = self.builder.label();
        for (index, &(pattern, body)) in matched.match_arms.iter().enumerate() {
            let matched_label = self.builder.label();
            let next_arm = self.builder.label();
            let pattern_value = self.pattern(pattern)?;
            self.branch(
                pattern,
                Instruction::Match {
                    pattern: Box::new(pattern_value),
                    src: target,
                    index: 0,
                },
                matched_label,
            )?;
            self.branch(node, Instruction::Jump { index: 0 }, next_arm)?;
            self.set_label(node, matched_label)?;
            let start = self.builder.here();
            if let Some(guard) = matched.guards[index] {
                let condition = self.next_register(guard)?;
                self.lower_node(guard, None, condition)?;
                self.collect_value(guard, condition)?;
                self.emit(guard, Instruction::Not { src_dst: condition })?;
                self.branch(
                    guard,
                    Instruction::BranchIf {
                        cond: condition,
                        index: 0,
                    },
                    next_arm,
                )?;
            }
            self.emit(node, Instruction::Drop { src: target })?;
            self.lower_node(body, input, output)?;
            if let Some(scope) = self.bindings.and_then(|b| b.scopes.get(&pattern)) {
                self.builder.record_scope(start, scope.clone());
            }
            self.branch(node, Instruction::Jump { index: 0 }, end)?;
            self.set_label(node, next_arm)?;
        }
        self.load_literal(node, output, Literal::Empty)?;
        self.emit(node, Instruction::Drop { src: target })?;
        self.set_label(node, end)
    }

    fn pattern(&mut self, node: NodeId) -> Result<Pattern, SourceError> {
        Ok(match self.compiler.get_node(node) {
            AstNode::Variable => Pattern::Variable(self.variable_id(node)?),
            AstNode::RestPattern(Some(variable)) => Pattern::Rest(self.variable_id(*variable)?),
            AstNode::RestPattern(None) => Pattern::IgnoreRest,
            AstNode::Name | AstNode::String if self.compiler.get_span_contents(node) == b"_" => {
                Pattern::IgnoreValue
            }
            AstNode::List(id) => Pattern::List(
                self.compiler.lists[id.get()]
                    .items
                    .iter()
                    .map(|&item| self.match_pattern(item))
                    .collect::<Result<_, _>>()?,
            ),
            AstNode::Record(id) => Pattern::Record(
                self.compiler.records[id.get()]
                    .pairs
                    .iter()
                    .map(|&(key, value)| {
                        Ok((
                            crate::runtime::field_name(self.compiler, key),
                            self.match_pattern(value)?,
                        ))
                    })
                    .collect::<Result<_, SourceError>>()?,
            ),
            AstNode::RangeBounds {
                start,
                next,
                end,
                inclusive,
            } => {
                if next.is_some() {
                    return Err(source_error(
                        node,
                        "Stepped ranges are not supported in match patterns",
                    ));
                }
                let start = start
                    .map(|bound| self.pattern_value(bound))
                    .transpose()?
                    .unwrap_or_else(|| Value::nothing(self.span(node)));
                let end = end
                    .map(|bound| self.pattern_value(bound))
                    .transpose()?
                    .unwrap_or_else(|| Value::nothing(self.span(node)));
                let range = Range::new(
                    start,
                    Value::nothing(self.span(node)),
                    end,
                    if *inclusive {
                        RangeInclusion::Inclusive
                    } else {
                        RangeInclusion::RightExclusive
                    },
                    self.span(node),
                )
                .map_err(|e| source_error(node, e.to_string()))?;
                Pattern::Range(range)
            }
            AstNode::Range { lhs, rhs } => {
                if matches!(self.compiler.get_node(*lhs), AstNode::Range { .. })
                    || matches!(self.compiler.get_node(*rhs), AstNode::Range { .. })
                {
                    return Err(source_error(
                        node,
                        "Stepped ranges are not supported in match patterns",
                    ));
                }
                let range = Range::new(
                    self.pattern_value(*lhs)?,
                    Value::nothing(self.span(node)),
                    self.pattern_value(*rhs)?,
                    RangeInclusion::Inclusive,
                    self.span(node),
                )
                .map_err(|e| source_error(node, e.to_string()))?;
                Pattern::Range(range)
            }
            _ => Pattern::Value(self.pattern_value(node)?),
        })
    }

    fn match_pattern(&mut self, node: NodeId) -> Result<MatchPattern, SourceError> {
        Ok(MatchPattern {
            pattern: self.pattern(node)?,
            span: self.span(node),
        })
    }

    fn pattern_value(&self, node: NodeId) -> Result<Value, SourceError> {
        let text = self.compiler.node_as_str(node);
        let span = self.span(node);
        Ok(match self.compiler.get_node(node) {
            AstNode::Int => Value::int(
                literal::integer(text).map_err(|e| source_error(node, e))?,
                span,
            ),
            AstNode::Float => Value::float(
                literal::float(text).map_err(|e| source_error(node, e))?,
                span,
            ),
            AstNode::True => Value::bool(true, span),
            AstNode::False => Value::bool(false, span),
            AstNode::Null => Value::nothing(span),
            AstNode::Name | AstNode::String => Value::string(
                literal::string(text).map_err(|e| source_error(node, e))?,
                span,
            ),
            AstNode::RawString => Value::string(
                literal::raw_string(text).map_err(|e| source_error(node, e))?,
                span,
            ),
            _ => {
                return Err(source_error(
                    node,
                    "Unsupported match pattern: expected a literal, list, record, range, variable or wildcard",
                ));
            }
        })
    }

    pub(crate) fn lower_redirect(
        &mut self,
        node: NodeId,
        expr: NodeId,
        redirection: Option<NodeId>,
        input: Option<RegId>,
        output: RegId,
    ) -> Result<(), SourceError> {
        let Some(redirection) = redirection else {
            return self.lower_node(expr, input, output);
        };
        let (target, append, out, err) = match self.compiler.get_node(redirection) {
            AstNode::OutRedirect { target, append } => (*target, *append, true, false),
            AstNode::ErrRedirect { target, append } => (*target, *append, false, true),
            AstNode::OutErrRedirect { target, append } => (*target, *append, true, true),
            _ => return Err(source_error(redirection, "Invalid redirection")),
        };
        let modes = (self.redirect_out, self.redirect_err);
        let path = self.next_register(target)?;
        self.redirect_out = RedirectMode::Value;
        self.redirect_err = RedirectMode::Caller;
        self.lower_node(target, None, path)?;
        self.emit(target, Instruction::Collect { src_dst: path })?;
        let file_num = self
            .builder
            .next_file()
            .map_err(|e| source_error(node, e))?;
        self.emit(
            redirection,
            Instruction::OpenFile {
                file_num,
                path,
                append,
            },
        )?;
        self.redirect_out = if out {
            RedirectMode::File { file_num }
        } else {
            modes.0
        };
        self.redirect_err = if err {
            RedirectMode::File { file_num }
        } else {
            modes.1
        };
        self.lower_node(expr, input, output)?;
        if out && !matches!(self.redirect_err, RedirectMode::Pipe) {
            self.emit(
                redirection,
                Instruction::WriteFile {
                    file_num,
                    src: output,
                },
            )?;
        }
        self.emit(redirection, Instruction::CloseFile { file_num })?;
        self.redirect_out = modes.0;
        self.redirect_err = modes.1;
        Ok(())
    }
}
