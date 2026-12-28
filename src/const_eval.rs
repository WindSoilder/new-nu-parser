//! Compile-time evaluation over local syntax and explicitly const-capable commands.

use std::collections::HashMap;

use crate::{
    compiler::Compiler,
    errors::SourceError,
    id::{NodeId, VarId},
    ir_generator::{literal, source_error},
    parser::AstNode,
    resolver::{CallResolution, Decl, OrderedArg},
};
use nu_protocol::{
    Config, IntoPipelineData, PipelineData, Span, Value,
    ast::PathMember,
    casing::Casing,
    engine::{Call, Stack, StateWorkingSet},
};

pub fn evaluate(
    compiler: &Compiler,
    node: NodeId,
    variables: &HashMap<NodeId, VarId>,
    constants: &HashMap<VarId, Value>,
    calls: &HashMap<NodeId, CallResolution>,
) -> Result<Value, SourceError> {
    Evaluator {
        compiler,
        variables,
        constants,
        calls,
    }
    .node(node, None, 0)
}

struct Evaluator<'a> {
    compiler: &'a Compiler,
    variables: &'a HashMap<NodeId, VarId>,
    constants: &'a HashMap<VarId, Value>,
    calls: &'a HashMap<NodeId, CallResolution>,
}

impl Evaluator<'_> {
    fn node(
        &self,
        node: NodeId,
        input: Option<&Value>,
        depth: usize,
    ) -> Result<Value, SourceError> {
        if depth > 128 {
            return Err(source_error(
                node,
                "Constant expression nesting limit exceeded",
            ));
        }
        let compiler = self.compiler;
        let source = compiler.node_as_str(node);
        let local = compiler.get_span(node);
        let span = Span::new(local.start, local.end);
        let fail = |error: String| source_error(node, error);
        let eval = |child| self.node(child, input, depth + 1);
        Ok(match *compiler.get_node(node) {
            AstNode::Int => Value::int(literal::integer(source).map_err(fail)?, span),
            AstNode::Float => Value::float(literal::float(source).map_err(fail)?, span),
            AstNode::True => Value::bool(true, span),
            AstNode::False => Value::bool(false, span),
            AstNode::Null => Value::nothing(span),
            AstNode::Not(value) => Value::bool(
                !eval(value)?
                    .as_bool()
                    .map_err(|error| fail(error.to_string()))?,
                span,
            ),
            AstNode::String | AstNode::Name => {
                Value::string(literal::string(source).map_err(fail)?, span)
            }
            AstNode::RawString => Value::string(literal::raw_string(source).map_err(fail)?, span),
            AstNode::Variable => {
                let mut value = if source == "$in" {
                    input.cloned().ok_or_else(|| {
                        fail("Pipeline input is unavailable in this constant expression".into())
                    })?
                } else if source == "$nu" {
                    compiler
                        .runtime_context
                        .as_ref()
                        .and_then(|engine| engine.get_constant(nu_protocol::NU_VARIABLE_ID))
                        .cloned()
                        .ok_or_else(|| fail("The $nu constant needs an engine context".into()))?
                } else {
                    self.variables
                        .get(&node)
                        .and_then(|id| self.constants.get(id))
                        .cloned()
                        .ok_or_else(|| {
                            fail(format!(
                                "Constant expression cannot depend on runtime variable `{source}`"
                            ))
                        })?
                };
                let _ = value.recurse_mut::<std::convert::Infallible>(&mut |child| {
                    child.set_span(span);
                    Ok(())
                });
                value
            }
            AstNode::List(id) => {
                let mut values = Vec::new();
                for &child in &compiler.lists[id.get()].items {
                    if let AstNode::Spread(inner) = *compiler.get_node(child) {
                        values.extend(
                            eval(inner)?
                                .into_list()
                                .map_err(|error| fail(error.to_string()))?,
                        );
                    } else {
                        values.push(eval(child)?);
                    }
                }
                Value::list(values, span)
            }
            AstNode::Record(id) => Value::record(
                compiler.records[id.get()]
                    .pairs
                    .iter()
                    .map(|&(key, value)| {
                        Ok((
                            literal::string(compiler.node_as_str(key))
                                .map_err(|error| source_error(key, error))?,
                            eval(value)?,
                        ))
                    })
                    .collect::<Result<_, SourceError>>()?,
                span,
            ),
            AstNode::Table(id) => {
                let table = &compiler.tables[id.get()];
                let header = &compiler.get_list(table.header).items;
                let rows = table.cols.first().map_or(0, Vec::len);
                let mut values = Vec::new();
                for row in 0..rows {
                    let record = header
                        .iter()
                        .enumerate()
                        .map(|(column, &key)| {
                            Ok((
                                literal::string(compiler.node_as_str(key))
                                    .map_err(|error| source_error(key, error))?,
                                eval(table.cols[column][row])?,
                            ))
                        })
                        .collect::<Result<_, SourceError>>()?;
                    values.push(Value::record(record, span));
                }
                Value::list(values, span)
            }
            AstNode::StringInterp(id) => {
                let interpolation = &compiler.string_interps[id.get()];
                let config = compiler
                    .runtime_context
                    .as_ref()
                    .map(|engine| engine.get_config().as_ref().clone())
                    .unwrap_or_else(Config::default);
                let mut text = String::new();
                for &part in &interpolation.parts {
                    if interpolation.chunks.contains(&part) {
                        text.push_str(
                            &literal::string_chunk(
                                compiler.node_as_str(part),
                                source.starts_with("$\""),
                            )
                            .map_err(|error| source_error(part, error))?,
                        );
                    } else {
                        text.push_str(&eval(part)?.to_expanded_string(", ", &config));
                    }
                }
                Value::string(text, span)
            }
            AstNode::MemberAccess { target, field } => {
                let value = eval(target)?;
                let member = if matches!(compiler.get_node(field), AstNode::Int) {
                    PathMember::int(
                        literal::integer(compiler.node_as_str(field)).map_err(fail)? as usize,
                        false,
                        span,
                    )
                } else {
                    PathMember::string(
                        literal::string(compiler.node_as_str(field)).map_err(fail)?,
                        false,
                        Casing::Sensitive,
                        span,
                    )
                };
                value
                    .follow_cell_path(&[member])
                    .map_err(|error| fail(error.to_string()))?
                    .into_owned()
            }
            AstNode::BinaryOp { lhs, op, rhs } => {
                let lhs = eval(lhs)?;
                let operator = compiler.get_node(op);
                if *operator == AstNode::And
                    && !lhs.as_bool().map_err(|error| fail(error.to_string()))?
                {
                    return Ok(Value::bool(false, span));
                }
                if *operator == AstNode::Or
                    && lhs.as_bool().map_err(|error| fail(error.to_string()))?
                {
                    return Ok(Value::bool(true, span));
                }
                let rhs = eval(rhs)?;
                match operator {
                    AstNode::Plus => lhs.add(span, &rhs, span),
                    AstNode::Append => lhs.concat(span, &rhs, span),
                    AstNode::Minus => lhs.sub(span, &rhs, span),
                    AstNode::Multiply => lhs.mul(span, &rhs, span),
                    AstNode::Divide => lhs.div(span, &rhs, span),
                    AstNode::FloorDiv => lhs.floor_div(span, &rhs, span),
                    AstNode::Modulo => lhs.modulo(span, &rhs, span),
                    AstNode::Pow => lhs.pow(span, &rhs, span),
                    AstNode::Equal => lhs.eq(span, &rhs, span),
                    AstNode::NotEqual => lhs.ne(span, &rhs, span),
                    AstNode::LessThan => lhs.lt(span, &rhs, span),
                    AstNode::LessThanOrEqual => lhs.lte(span, &rhs, span),
                    AstNode::GreaterThan => lhs.gt(span, &rhs, span),
                    AstNode::GreaterThanOrEqual => lhs.gte(span, &rhs, span),
                    AstNode::In => lhs.r#in(span, &rhs, span),
                    AstNode::And => lhs.and(span, &rhs, span),
                    AstNode::Or => lhs.or(span, &rhs, span),
                    AstNode::Xor => lhs.xor(span, &rhs, span),
                    _ => return Err(fail("Unsupported operator in constant expression".into())),
                }
                .map_err(|error| fail(error.to_string()))?
            }
            AstNode::If {
                condition,
                then_block,
                else_block,
            } => {
                if eval(condition)?
                    .as_bool()
                    .map_err(|error| fail(error.to_string()))?
                {
                    eval(then_block)?
                } else if let Some(other) = else_block {
                    eval(other)?
                } else {
                    Value::nothing(span)
                }
            }
            AstNode::Range { lhs, rhs } => {
                let (next, end) = match *compiler.get_node(rhs) {
                    AstNode::Range { lhs, rhs } => (Some(lhs), rhs),
                    _ => (None, rhs),
                };
                Value::range(
                    nu_protocol::Range::new(
                        eval(lhs)?,
                        next.map(eval)
                            .transpose()?
                            .unwrap_or_else(|| Value::nothing(span)),
                        eval(end)?,
                        nu_protocol::ast::RangeInclusion::Inclusive,
                        span,
                    )
                    .map_err(|error| fail(error.to_string()))?,
                    span,
                )
            }
            AstNode::Block(id) => {
                let nodes = &compiler.blocks[id.get()].nodes;
                if nodes.len() != 1 {
                    return Err(fail(
                        "Constant subexpressions must contain one expression".into(),
                    ));
                }
                eval(nodes[0])?
            }
            AstNode::PipeElement {
                expr,
                redirection: None,
            } => eval(expr)?,
            AstNode::Pipeline(id) => {
                let pipeline = &compiler.pipelines[id.get()];
                if pipeline
                    .nexts
                    .iter()
                    .any(|&pipe| *compiler.get_node(pipe) != AstNode::Pipe)
                {
                    return Err(fail("Constant pipelines cannot redirect streams".into()));
                }
                let mut value = input.cloned().unwrap_or_else(|| Value::nothing(span));
                for &child in &pipeline.nodes {
                    value = self.node(child, Some(&value), depth + 1)?;
                }
                value
            }
            AstNode::Call(_) => self.call(node, input, depth + 1)?,
            _ => {
                return Err(fail(
                    "Expression is not available during constant evaluation".into(),
                ));
            }
        })
    }

    fn call(
        &self,
        node: NodeId,
        input: Option<&Value>,
        depth: usize,
    ) -> Result<Value, SourceError> {
        let fail = |message| source_error(node, message);
        let resolution = self
            .calls
            .get(&node)
            .ok_or_else(|| fail("Constant command must resolve to a const-capable builtin"))?;
        let Decl::Builtin(builtin) = resolution.decl_id else {
            return Err(fail(
                "Custom commands cannot run during constant evaluation",
            ));
        };
        if resolution.external {
            return Err(fail(
                "External commands cannot run during constant evaluation",
            ));
        }
        let engine = self
            .compiler
            .runtime_context
            .as_ref()
            .ok_or_else(|| fail("Constant commands require an engine context"))?;
        let id = self
            .compiler
            .runtime_commands
            .get(&builtin)
            .copied()
            .filter(|id| id.get() < engine.num_decls())
            .ok_or_else(|| fail("Constant command is not available in this engine"))?;
        let command = engine.get_decl(id);
        if !command.is_const() || command.is_keyword() {
            return Err(fail(
                "Only const-capable builtin commands may run during constant evaluation",
            ));
        }
        let local = self.compiler.get_span(node);
        let span = Span::new(local.start, local.end);
        let mut stack = Stack::new();
        let mut call = Call::build(id, span);
        for arg in &resolution.ordered {
            match arg {
                OrderedArg::Positional { value, .. } => {
                    call.add_positional(&mut stack, span, self.node(*value, input, depth + 1)?);
                }
                OrderedArg::Named { name, value, .. } => {
                    if let Some(value) = value {
                        call.add_named(
                            &mut stack,
                            name,
                            "",
                            span,
                            self.node(*value, input, depth + 1)?,
                        );
                    } else {
                        call.add_flag(&mut stack, name, "", span);
                    }
                }
                OrderedArg::Spread { .. } => {
                    return Err(fail("Constant command list spreads are not supported yet"));
                }
            }
        }
        let working_set = StateWorkingSet::new(engine);
        let input = input
            .cloned()
            .map_or_else(PipelineData::empty, IntoPipelineData::into_pipeline_data);
        let call = call.finish();
        command
            .run_const(&working_set, &mut stack, &call, input)
            .and_then(|data| data.into_value(span))
            .map_err(|error| source_error(node, format!("Constant command failed: {error}")))
    }
}
