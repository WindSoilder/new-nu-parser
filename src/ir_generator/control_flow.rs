//! Inline branches and loops share registers and runtime variable bindings.

use super::{IrGenerator, builder::LabelId, source_error};
use crate::{errors::SourceError, id::NodeId, parser::AstNode};
use nu_protocol::{
    RegId,
    ir::{Instruction, Literal},
};

#[derive(Clone, Copy)]
pub(crate) struct LoopContext {
    pub(crate) break_label: LabelId,
    pub(crate) continue_label: LabelId,
    pub(crate) handler_depth: usize,
}

impl IrGenerator<'_> {
    pub(crate) fn branch(
        &mut self,
        node: NodeId,
        instruction: Instruction,
        label: LabelId,
    ) -> Result<(), SourceError> {
        self.builder
            .branch(instruction, label, self.span(node))
            .map_err(|message| source_error(node, message))
    }

    pub(crate) fn set_label(&mut self, node: NodeId, label: LabelId) -> Result<(), SourceError> {
        self.builder
            .set_label(label)
            .map_err(|message| source_error(node, message))
    }

    /// Leave only handlers introduced inside the destination loop. Finally
    /// lowering can update `handler_depth` while compiling protected regions.
    pub(crate) fn jump_unwinding(
        &mut self,
        node: NodeId,
        label: LabelId,
        target_depth: usize,
    ) -> Result<(), SourceError> {
        let handlers = self
            .handler_depth
            .checked_sub(target_depth)
            .ok_or_else(|| source_error(node, "Invalid handler depth for loop jump"))?;
        let instruction = if handlers == 0 {
            Instruction::Jump { index: 0 }
        } else {
            Instruction::UnwindJump { index: 0, handlers }
        };
        self.branch(node, instruction, label)
    }

    pub(crate) fn lower_control_flow(
        &mut self,
        node: NodeId,
        ast: AstNode,
        input: Option<RegId>,
        output: RegId,
    ) -> Result<(), SourceError> {
        match ast {
            AstNode::If {
                condition,
                then_block,
                else_block,
            } => {
                // Keep the incoming pipeline available for the selected branch,
                // including an empty branch whose result is that pipeline.
                let condition_reg = self.next_register(condition)?;
                self.lower_node(condition, None, condition_reg)?;
                self.emit(
                    condition,
                    Instruction::Collect {
                        src_dst: condition_reg,
                    },
                )?;
                let then_label = self.builder.label();
                let end_label = self.builder.label();
                self.branch(
                    condition,
                    Instruction::BranchIf {
                        cond: condition_reg,
                        index: 0,
                    },
                    then_label,
                )?;
                if let Some(else_block) = else_block {
                    self.lower_node(else_block, input, output)?;
                } else {
                    if let Some(input) = input {
                        self.emit(node, Instruction::Drop { src: input })?;
                    }
                    self.load_literal(node, output, Literal::Empty)?;
                }
                self.branch(node, Instruction::Jump { index: 0 }, end_label)?;
                self.set_label(node, then_label)?;
                self.lower_node(then_block, input, output)?;
                self.set_label(node, end_label)
            }
            AstNode::Return(value) => {
                if let Some(value) = value {
                    self.lower_node(value, input, output)?;
                } else {
                    if let Some(input) = input {
                        self.emit(node, Instruction::Drop { src: input })?;
                    }
                    self.load_literal(node, output, Literal::Empty)?;
                }
                self.emit(node, Instruction::ReturnEarly { src: output })
            }
            AstNode::Break | AstNode::Continue => {
                let context = self
                    .loops
                    .last()
                    .copied()
                    .ok_or_else(|| source_error(node, "Loop jump used outside a loop"))?;
                let label = if ast == AstNode::Break {
                    context.break_label
                } else {
                    context.continue_label
                };
                self.jump_unwinding(node, label, context.handler_depth)
            }
            AstNode::Loop { block } | AstNode::While { block, .. } | AstNode::For { block, .. } => {
                if let Some(input) = input {
                    self.emit(node, Instruction::Drop { src: input })?;
                }
                self.load_literal(node, output, Literal::Empty)?;
                let stream = if let AstNode::For { range, .. } = ast {
                    let stream = self.next_register(range)?;
                    self.lower_node(range, None, stream)?;
                    Some(stream)
                } else {
                    None
                };
                let context = LoopContext {
                    break_label: self.builder.label(),
                    continue_label: self.builder.label(),
                    handler_depth: self.handler_depth,
                };
                self.loops.push(context);
                // Always restore the lexical loop stack, even when lowering a
                // body reports a diagnostic.
                let result = self.lower_loop_body(node, ast, block, stream, output, context);
                self.loops.pop();
                result?;
                self.set_label(node, context.break_label)?;
                if let Some(stream) = stream {
                    self.emit(node, Instruction::Drop { src: stream })?;
                }
                self.load_literal(node, output, Literal::Empty)
            }
            _ => Err(source_error(node, "Unsupported control flow")),
        }
    }

    fn lower_loop_body(
        &mut self,
        node: NodeId,
        ast: AstNode,
        block: NodeId,
        stream: Option<RegId>,
        output: RegId,
        context: LoopContext,
    ) -> Result<(), SourceError> {
        self.set_label(node, context.continue_label)?;
        if let AstNode::While { condition, .. } = ast {
            let condition_reg = self.next_register(condition)?;
            self.lower_node(condition, None, condition_reg)?;
            self.emit(
                condition,
                Instruction::Collect {
                    src_dst: condition_reg,
                },
            )?;
            let body_label = self.builder.label();
            self.branch(
                condition,
                Instruction::BranchIf {
                    cond: condition_reg,
                    index: 0,
                },
                body_label,
            )?;
            self.branch(node, Instruction::Jump { index: 0 }, context.break_label)?;
            self.set_label(node, body_label)?;
        }
        if let AstNode::For { variable, .. } = ast {
            let stream = stream.ok_or_else(|| source_error(node, "Missing for-loop stream"))?;
            self.branch(
                node,
                Instruction::Iterate {
                    dst: output,
                    stream,
                    end_index: 0,
                },
                context.break_label,
            )?;
            let var_id = self.variable_id(variable)?;
            self.emit(
                variable,
                Instruction::StoreVariable {
                    var_id,
                    src: output,
                },
            )?;
        }
        self.lower_node(block, None, output)?;
        self.emit(block, Instruction::Drain { src: output })?;
        self.branch(node, Instruction::Jump { index: 0 }, context.continue_label)
    }
}
