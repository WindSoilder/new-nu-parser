//! Collection construction, cell paths and local variable storage.

use super::{IrGenerator, literal, source_error};
use crate::{errors::SourceError, id::NodeId, parser::AstNode};
use nu_protocol::{
    RegId, Spanned, VarId,
    ast::{CellPath, Math, Operator, PathMember, RangeInclusion},
    casing::Casing,
    ir::{Instruction, Literal, VarBinaryOp},
};

impl IrGenerator<'_> {
    pub(crate) fn variable_id(&mut self, node: NodeId) -> Result<VarId, SourceError> {
        match self.compiler.get_span_contents(node) {
            b"$env" => return Ok(nu_protocol::ENV_VARIABLE_ID),
            b"$nu" => return Ok(nu_protocol::NU_VARIABLE_ID),
            _ => {}
        }
        let local = self
            .compiler
            .var_resolution
            .get(&node)
            .copied()
            .ok_or_else(|| source_error(node, "Unresolved variable"))?;
        match self.bindings {
            Some(bindings) => bindings
                .variables
                .get(&local)
                .copied()
                .ok_or_else(|| source_error(node, "Variable has no runtime registration")),
            None => {
                // Local IDs are useful in stable snapshots, but finish() refuses
                // to publish this inspection-only IR as an executable block.
                self.unbound_variables = true;
                Ok(local)
            }
        }
    }

    pub(crate) fn lower_value(
        &mut self,
        node: NodeId,
        ast: AstNode,
        input: Option<RegId>,
        output: RegId,
    ) -> Result<(), SourceError> {
        match ast {
            AstNode::CellPath => {
                let path = literal::cell_path(self.compiler.node_as_str(node), self.span(node))
                    .map_err(|message| source_error(node, message))?;
                self.load_literal(node, output, Literal::CellPath(Box::new(path)))
            }
            AstNode::Variable if self.compiler.get_span_contents(node) == b"$in" => {
                if let Some(src) = self.input_value {
                    self.emit(node, Instruction::Clone { dst: output, src })
                } else {
                    self.load_literal(node, output, Literal::Nothing)
                }
            }
            AstNode::Variable => {
                let var_id = self.variable_id(node)?;
                self.emit(
                    node,
                    Instruction::LoadVariable {
                        dst: output,
                        var_id,
                        preserve_origin: false,
                    },
                )
            }
            AstNode::Let {
                variable_name,
                initializer,
                ..
            } => {
                self.lower_node(initializer, input, output)?;
                self.collect_value(initializer, output)?;
                let var_id = self.variable_id(variable_name)?;
                self.emit(
                    node,
                    Instruction::StoreVariable {
                        var_id,
                        src: output,
                    },
                )?;
                self.load_literal(node, output, Literal::Empty)
            }
            AstNode::Const { .. } => self.load_literal(node, output, Literal::Empty),
            AstNode::List(id) => {
                let items = &self.compiler.lists[id.get()].items;
                self.load_literal(
                    node,
                    output,
                    Literal::List {
                        capacity: items.len(),
                    },
                )?;
                for &item in items {
                    let (value, spread) = match self.compiler.get_node(item) {
                        AstNode::Spread(inner) => (*inner, true),
                        _ => (item, false),
                    };
                    let reg = self.next_register(value)?;
                    self.lower_node(value, None, reg)?;
                    self.emit(value, Instruction::Collect { src_dst: reg })?;
                    self.emit(
                        item,
                        if spread {
                            Instruction::ListSpread {
                                src_dst: output,
                                items: reg,
                            }
                        } else {
                            Instruction::ListPush {
                                src_dst: output,
                                item: reg,
                            }
                        },
                    )?;
                }
                Ok(())
            }
            AstNode::Record(id) => {
                let pairs = &self.compiler.records[id.get()].pairs;
                self.load_literal(
                    node,
                    output,
                    Literal::Record {
                        capacity: pairs.len(),
                    },
                )?;
                for &(key, value) in pairs {
                    self.lower_record_field(key, value, output)?;
                }
                Ok(())
            }
            AstNode::Table(id) => {
                let table = &self.compiler.tables[id.get()];
                let header = &self.compiler.get_list(table.header).items;
                let rows = table.cols.first().map_or(0, Vec::len);
                self.load_literal(node, output, Literal::List { capacity: rows })?;
                // Evaluate headers once, preserving their declaration order.
                let mut keys = Vec::with_capacity(header.len());
                for &key in header {
                    let reg = self.next_register(key)?;
                    self.lower_node(key, None, reg)?;
                    self.emit(key, Instruction::Collect { src_dst: reg })?;
                    keys.push(reg);
                }
                let mut columns: Vec<_> = table.cols.iter().map(|column| column.iter()).collect();
                for _ in 0..rows {
                    let record = self.next_register(node)?;
                    self.load_literal(
                        node,
                        record,
                        Literal::Record {
                            capacity: keys.len(),
                        },
                    )?;
                    for (col, &key) in keys.iter().enumerate() {
                        let value = *columns[col].next().ok_or_else(|| {
                            source_error(node, "Table columns have different lengths")
                        })?;
                        let copied_key = self.next_register(node)?;
                        self.emit(
                            node,
                            Instruction::Clone {
                                dst: copied_key,
                                src: key,
                            },
                        )?;
                        let val = self.next_register(value)?;
                        self.lower_node(value, None, val)?;
                        self.emit(value, Instruction::Collect { src_dst: val })?;
                        self.emit(
                            value,
                            Instruction::RecordInsert {
                                src_dst: record,
                                key: copied_key,
                                val,
                            },
                        )?;
                    }
                    self.emit(
                        node,
                        Instruction::ListPush {
                            src_dst: output,
                            item: record,
                        },
                    )?;
                }
                Ok(())
            }
            AstNode::StringInterp(id) => {
                let source = self.compiler.get_span_contents(node);
                let escapes = source.starts_with(b"$\"");
                self.load_string(node, output, "")?;
                for &part in &self.compiler.string_interps[id.get()].parts {
                    let reg = self.next_register(part)?;
                    if self.compiler.string_interps[id.get()]
                        .chunks
                        .contains(&part)
                    {
                        let source = std::str::from_utf8(self.compiler.get_span_contents(part))
                            .map_err(|_| source_error(part, "interpolation is not valid UTF-8"))?;
                        let decoded = literal::string_chunk(source, escapes)
                            .map_err(|message| source_error(part, message))?;
                        self.load_string(part, reg, decoded)?;
                    } else {
                        self.lower_node(part, None, reg)?;
                    }
                    self.emit(
                        part,
                        Instruction::StringAppend {
                            src_dst: output,
                            val: reg,
                        },
                    )?;
                }
                Ok(())
            }
            AstNode::RangeBounds {
                start,
                next,
                end,
                inclusive,
            } => {
                let mut registers = Vec::with_capacity(3);
                for bound in [start, next, end] {
                    let register = self.next_register(node)?;
                    if let Some(bound) = bound {
                        self.lower_node(bound, None, register)?;
                        self.collect_value(bound, register)?;
                    } else {
                        self.load_literal(node, register, Literal::Nothing)?;
                    }
                    registers.push(register);
                }
                self.load_literal(
                    node,
                    output,
                    Literal::Range {
                        start: registers[0],
                        step: registers[1],
                        end: registers[2],
                        inclusion: if inclusive {
                            RangeInclusion::Inclusive
                        } else {
                            RangeInclusion::RightExclusive
                        },
                    },
                )
            }
            AstNode::Range { lhs, rhs } => {
                // The parser represents a..b..c as Range(a, Range(b, c)).
                let (next, end) = match self.compiler.get_node(rhs) {
                    AstNode::Range { lhs, rhs } => (Some(*lhs), *rhs),
                    _ => (None, rhs),
                };
                let start = self.next_register(lhs)?;
                self.lower_node(lhs, None, start)?;
                let step = self.next_register(node)?;
                if let Some(next) = next {
                    self.lower_node(next, None, step)?;
                } else {
                    self.load_literal(node, step, Literal::Nothing)?;
                }
                let end_reg = self.next_register(end)?;
                self.lower_node(end, None, end_reg)?;
                self.load_literal(
                    node,
                    output,
                    Literal::Range {
                        start,
                        step,
                        end: end_reg,
                        inclusion: RangeInclusion::Inclusive,
                    },
                )
            }
            AstNode::MemberAccess { .. } => {
                let (head, members) = self.cell_path(node)?;
                self.lower_node(head, None, output)?;
                let path = self.next_register(node)?;
                self.load_literal(
                    node,
                    path,
                    Literal::CellPath(Box::new(CellPath { members })),
                )?;
                self.emit(
                    node,
                    Instruction::FollowCellPath {
                        src_dst: output,
                        path,
                    },
                )
            }
            _ => Err(source_error(node, "Unsupported value")),
        }
    }

    fn lower_record_field(
        &mut self,
        key: NodeId,
        value: NodeId,
        output: RegId,
    ) -> Result<(), SourceError> {
        let key_reg = self.next_register(key)?;
        self.lower_node(key, None, key_reg)?;
        self.emit(key, Instruction::Collect { src_dst: key_reg })?;
        let val = self.next_register(value)?;
        self.lower_node(value, None, val)?;
        self.emit(value, Instruction::Collect { src_dst: val })?;
        self.emit(
            value,
            Instruction::RecordInsert {
                src_dst: output,
                key: key_reg,
                val,
            },
        )
    }

    pub(super) fn load_string(
        &mut self,
        node: NodeId,
        output: RegId,
        value: impl AsRef<[u8]>,
    ) -> Result<(), SourceError> {
        let data = self
            .builder
            .data(value)
            .map_err(|message| source_error(node, message))?;
        self.load_literal(node, output, Literal::String(data))
    }

    pub(crate) fn cell_path(
        &self,
        mut node: NodeId,
    ) -> Result<(NodeId, Vec<PathMember>), SourceError> {
        let mut members = vec![];
        while let AstNode::MemberAccess { target, field } = self.compiler.get_node(node) {
            let optional = self.compiler.optional_fields.contains(field);
            let source = std::str::from_utf8(self.compiler.get_span_contents(*field))
                .map_err(|_| source_error(*field, "cell path is not valid UTF-8"))?;
            let member = if matches!(self.compiler.get_node(*field), AstNode::Int) {
                let val =
                    literal::integer(source).map_err(|message| source_error(*field, message))?;
                PathMember::int(
                    usize::try_from(val)
                        .map_err(|_| source_error(*field, "cell path index must be nonnegative"))?,
                    optional,
                    self.span(*field),
                )
            } else {
                let val =
                    literal::string(source).map_err(|message| source_error(*field, message))?;
                PathMember::string(val, optional, Casing::Sensitive, self.span(*field))
            };
            members.push(member);
            node = *target;
        }
        members.reverse();
        Ok((node, members))
    }

    pub(crate) fn lower_assignment(
        &mut self,
        node: NodeId,
        lhs: NodeId,
        op: NodeId,
        rhs: NodeId,
        input: Option<RegId>,
        output: RegId,
    ) -> Result<(), SourceError> {
        let (head, members) = self.cell_path(lhs)?;
        if !matches!(self.compiler.get_node(head), AstNode::Variable) {
            return Err(source_error(
                lhs,
                "Assignment target must be a variable or variable cell path",
            ));
        }
        if self.compiler.get_span_contents(head) == b"$env" {
            return self.lower_env_assignment(node, lhs, op, rhs, members, input, output);
        }
        let local = self
            .compiler
            .var_resolution
            .get(&head)
            .ok_or_else(|| source_error(head, "Unresolved assignment target"))?;
        if !self.compiler.variables[local.get()].is_mutable {
            return Err(source_error(lhs, "Cannot assign to an immutable variable"));
        }
        let var_id = self.variable_id(head)?;
        let right = self.next_register(rhs)?;
        let rhs_start = self.builder.here();
        self.lower_node(rhs, input, right)?;
        self.collect_value(rhs, right)?;
        if matches!(self.compiler.get_node(op), AstNode::Assignment) {
            if members.is_empty() {
                self.builder
                    .take_assignment_variable_since(rhs_start, var_id);
                self.emit(node, Instruction::StoreVariable { var_id, src: right })?;
            } else {
                let cell_path = self.next_register(lhs)?;
                self.load_literal(
                    lhs,
                    cell_path,
                    Literal::CellPath(Box::new(CellPath { members })),
                )?;
                self.emit(
                    node,
                    Instruction::UpdateVarCellPath {
                        var_id,
                        cell_path,
                        new_value: right,
                    },
                )?;
            }
        } else {
            let math = match self.compiler.get_node(op) {
                AstNode::AddAssignment => Math::Add,
                AstNode::SubtractAssignment => Math::Subtract,
                AstNode::MultiplyAssignment => Math::Multiply,
                AstNode::DivideAssignment => Math::Divide,
                AstNode::AppendAssignment => Math::Concatenate,
                _ => return Err(source_error(op, "Unsupported assignment operator")),
            };
            self.emit(
                node,
                Instruction::UpdateVarBinaryOp {
                    update: Box::new(VarBinaryOp {
                        var_id,
                        var_span: self.span(head),
                        path: members,
                        op: Spanned {
                            item: Operator::Math(math),
                            span: self.span(op),
                        },
                    }),
                    rhs: right,
                },
            )?;
        }
        self.load_literal(node, output, Literal::Empty)
    }
}

impl IrGenerator<'_> {
    #[allow(clippy::too_many_arguments)]
    fn lower_env_assignment(
        &mut self,
        node: NodeId,
        lhs: NodeId,
        op: NodeId,
        rhs: NodeId,
        mut members: Vec<PathMember>,
        input: Option<RegId>,
        output: RegId,
    ) -> Result<(), SourceError> {
        if members.is_empty() {
            return Err(source_error(
                lhs,
                "Assign an environment field, such as $env.NAME",
            ));
        }
        let first = members.remove(0);
        let PathMember::String { val: key, .. } = first else {
            return Err(source_error(
                lhs,
                "Environment variable names must be strings",
            ));
        };
        let key = self.builder.data(key).map_err(|e| source_error(lhs, e))?;
        let right = self.next_register(rhs)?;
        self.lower_node(rhs, input, right)?;
        self.emit(rhs, Instruction::Collect { src_dst: right })?;
        let simple = matches!(self.compiler.get_node(op), AstNode::Assignment);
        if simple && members.is_empty() {
            self.emit(node, Instruction::StoreEnv { key, src: right })?;
        } else {
            let env = self.next_register(lhs)?;
            self.emit(lhs, Instruction::LoadEnv { dst: env, key })?;
            let path = if members.is_empty() {
                None
            } else {
                let path = self.next_register(lhs)?;
                self.load_literal(lhs, path, Literal::CellPath(Box::new(CellPath { members })))?;
                Some(path)
            };
            let value = if simple {
                right
            } else {
                let value = self.next_register(lhs)?;
                if let Some(path) = path {
                    let copied = self.next_register(lhs)?;
                    self.emit(
                        lhs,
                        Instruction::Clone {
                            dst: copied,
                            src: path,
                        },
                    )?;
                    self.emit(
                        lhs,
                        Instruction::CloneCellPath {
                            dst: value,
                            src: env,
                            path: copied,
                        },
                    )?;
                } else {
                    self.emit(
                        lhs,
                        Instruction::Clone {
                            dst: value,
                            src: env,
                        },
                    )?;
                }
                let math = match self.compiler.get_node(op) {
                    AstNode::AddAssignment => Math::Add,
                    AstNode::SubtractAssignment => Math::Subtract,
                    AstNode::MultiplyAssignment => Math::Multiply,
                    AstNode::DivideAssignment => Math::Divide,
                    AstNode::AppendAssignment => Math::Concatenate,
                    _ => return Err(source_error(op, "Unsupported environment assignment")),
                };
                self.emit(
                    op,
                    Instruction::BinaryOp {
                        lhs_dst: value,
                        op: Operator::Math(math),
                        rhs: right,
                    },
                )?;
                value
            };
            if let Some(path) = path {
                self.emit(
                    node,
                    Instruction::UpsertCellPath {
                        src_dst: env,
                        path,
                        new_value: value,
                    },
                )?;
                self.emit(node, Instruction::StoreEnv { key, src: env })?;
            } else {
                self.emit(node, Instruction::StoreEnv { key, src: value })?;
            }
        }
        self.load_literal(node, output, Literal::Empty)
    }
}
