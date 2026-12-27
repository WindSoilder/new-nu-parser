//! Compile-time evaluation of local nodes through native const-capable calls.
//! No upstream expressions or runtime command execution enter this evaluator.
use super::RuntimeBindings;
use crate::{
    compiler::Compiler,
    errors::SourceError,
    id::{NodeId, VarId},
    ir_generator::{literal, source_error},
    parser::AstNode,
    resolver::{CallResolution, Decl, NameBindings, OrderedArg},
};
use nu_protocol::{
    IntoPipelineData, PipelineData, Value,
    ast::{PathMember, RangeInclusion},
    engine::{
        Argument, Call, FileStack, Stack, StateWorkingSet,
        named_flags::{data_from_name_and_short, normalize_engine_arguments},
    },
};
use std::collections::{HashMap, HashSet};

pub(super) fn register(
    c: &Compiler,
    b: &mut RuntimeBindings,
    ws: &mut StateWorkingSet<'_>,
) -> Result<(), Vec<SourceError>> {
    let native_values = c
        .sources
        .native_constants
        .iter()
        .filter_map(|(node, value)| c.var_resolution.get(node).map(|var| (*var, value.clone())))
        .collect();
    let mut evaluator = Evaluator {
        c,
        b,
        ws,
        resolved: Resolved::compiler(c),
        values: native_values,
        active: HashSet::new(),
    };
    let mut vars: Vec<_> = c
        .constant_initializers
        .keys()
        .chain(c.namespace_constants.keys())
        .copied()
        .chain(
            c.sources
                .native_constants
                .keys()
                .filter_map(|node| c.var_resolution.get(node).copied()),
        )
        .collect();
    vars.sort();
    for var in vars {
        evaluator
            .variable(var, c.root.unwrap_or(NodeId::ZERO))
            .map_err(|e| vec![e])?;
    }
    let mut expressions = HashMap::new();
    for &(node, ref expected) in c.sources.paths.values() {
        let actual = evaluator.value(node).map_err(|e| vec![e])?;
        if actual != *expected {
            return Err(vec![source_error(
                node,
                "Import path changed after lexical name resolution",
            )]);
        }
    }
    for (index, node) in c.ast_nodes.iter().enumerate() {
        if c.discarded_nodes.contains(&NodeId::new(index)) {
            continue;
        }
        let default = match *node {
            AstNode::PosParam { default, .. } | AstNode::FlagParam { default, .. } => default,
            _ => None,
        };
        if let Some(default) = default {
            expressions.insert(default, evaluator.value(default).map_err(|e| vec![e])?);
        }
    }
    let values = evaluator.values;
    for (&local, value) in &values {
        if let Some(&runtime) = b.variables.get(&local) {
            ws.set_variable_const_val(runtime, value.clone());
        }
    }
    b.constants = values;
    b.constant_expressions = expressions;
    Ok(())
}

pub(super) fn evaluate(
    c: &Compiler,
    b: &RuntimeBindings,
    ws: &mut StateWorkingSet<'_>,
    node: NodeId,
) -> Result<Value, SourceError> {
    Evaluator {
        c,
        b,
        ws,
        resolved: Resolved::compiler(c),
        values: HashMap::new(),
        active: HashSet::new(),
    }
    .value(node)
}

/// The loader evaluates paths with its incremental lexical bindings. These
/// temporary IDs never enter the compiler's final name-binding arenas.
pub(crate) fn evaluate_prepared(
    c: &Compiler,
    b: &RuntimeBindings,
    ws: &mut StateWorkingSet<'_>,
    bindings: &NameBindings,
    node: NodeId,
    cache: &mut HashMap<VarId, Value>,
) -> Result<Value, SourceError> {
    let values: HashMap<VarId, Value> = c
        .sources
        .native_constants
        .iter()
        .filter_map(|(node, value)| {
            bindings
                .var_resolution
                .get(node)
                .map(|var| (*var, value.clone()))
        })
        .collect();
    let mut values = values;
    values.extend(std::mem::take(cache));
    let mut evaluator = Evaluator {
        c,
        b,
        ws,
        resolved: Resolved {
            variables: &bindings.var_resolution,
            calls: &bindings.call_resolution,
            constants: &bindings.constant_initializers,
            namespaces: &bindings.namespace_constants,
        },
        values,
        active: HashSet::new(),
    };
    let result = evaluator.value(node);
    *cache = evaluator.values;
    result
}

struct Resolved<'a> {
    variables: &'a HashMap<NodeId, VarId>,
    calls: &'a HashMap<NodeId, CallResolution>,
    constants: &'a HashMap<VarId, NodeId>,
    namespaces: &'a crate::modules::NamespaceConstants,
}
impl<'a> Resolved<'a> {
    fn compiler(c: &'a Compiler) -> Self {
        Self {
            variables: &c.var_resolution,
            calls: &c.call_resolution,
            constants: &c.constant_initializers,
            namespaces: &c.namespace_constants,
        }
    }
}

struct Evaluator<'a, 'b, 'w> {
    c: &'a Compiler,
    b: &'a RuntimeBindings,
    ws: &'w mut StateWorkingSet<'b>,
    resolved: Resolved<'a>,
    values: HashMap<VarId, Value>,
    active: HashSet<VarId>,
}
impl Evaluator<'_, '_, '_> {
    fn span(&self, node: NodeId) -> nu_protocol::Span {
        self.b.span(self.c.get_span(node))
    }
    fn variable(&mut self, var: VarId, node: NodeId) -> Result<Value, SourceError> {
        if let Some(value) = self.b.constants.get(&var) {
            return Ok(value.clone());
        }
        if let Some(value) = self.values.get(&var) {
            return Ok(value.clone());
        }
        if !self.active.insert(var) {
            return Err(source_error(node, "Cyclic constant initializer"));
        }
        let value = if let Some(&initializer) = self.resolved.constants.get(&var) {
            self.value(initializer)?
        } else if let Some(fields) = self.resolved.namespaces.get(&var) {
            let mut record = nu_protocol::Record::new();
            for (name, var) in fields {
                record.push(name.clone(), self.variable(*var, node)?);
            }
            Value::record(record, self.span(node))
        } else if let Some(value) = self
            .b
            .variable_definitions
            .get(&var)
            .and_then(|node| self.c.sources.native_constants.get(node))
        {
            value.clone()
        } else if let Some(&runtime) = self.c.prebound_variables.get(&var) {
            self.ws
                .get_variable(runtime)
                .const_val
                .clone()
                .ok_or_else(|| source_error(node, "Variable is not a compile-time constant"))?
        } else {
            return Err(source_error(
                node,
                "Variable is not a compile-time constant",
            ));
        };
        self.active.remove(&var);
        self.values.insert(var, value.clone());
        Ok(value)
    }
    fn value(&mut self, node: NodeId) -> Result<Value, SourceError> {
        let data = self.pipeline(node, PipelineData::empty())?;
        data.into_value(self.span(node))
            .map_err(|e| source_error(node, e.to_string()))
    }
    fn pipeline(&mut self, node: NodeId, input: PipelineData) -> Result<PipelineData, SourceError> {
        let span = self.span(node);
        let text = self.c.node_as_str(node);
        let error = |e: String| source_error(node, e);
        let value = match *self.c.get_node(node) {
            AstNode::Int => Value::int(literal::integer(text).map_err(error)?, span),
            AstNode::Float => Value::float(literal::float(text).map_err(error)?, span),
            AstNode::Duration | AstNode::Filesize => {
                literal::unit_value(text, span).map_err(error)?
            }
            AstNode::Datetime => Value::date(literal::datetime(text).map_err(error)?, span),
            AstNode::Binary => Value::binary(literal::binary(text).map_err(error)?, span),
            AstNode::CellPath => {
                Value::cell_path(literal::cell_path(text, span).map_err(error)?, span)
            }
            AstNode::True => Value::bool(true, span),
            AstNode::False => Value::bool(false, span),
            AstNode::Null => Value::nothing(span),
            AstNode::Name | AstNode::String => {
                Value::string(literal::string(text).map_err(error)?, span)
            }
            AstNode::RawString => Value::string(literal::raw_string(text).map_err(error)?, span),
            AstNode::Variable if text == "$nu" => self
                .ws
                .get_variable(nu_protocol::NU_VARIABLE_ID)
                .const_val
                .clone()
                .ok_or_else(|| source_error(node, "Missing $nu constant"))?,
            AstNode::Variable => {
                let var =
                    self.resolved.variables.get(&node).copied().ok_or_else(|| {
                        source_error(node, "Variable is not a compile-time constant")
                    })?;
                self.variable(var, node)?
            }
            AstNode::Statement(inner) => return self.pipeline(inner, input),
            AstNode::PipeElement {
                expr,
                redirection: None,
            } => return self.pipeline(expr, input),
            AstNode::Block(id) => {
                let mut output = PipelineData::empty();
                let mut input = Some(input);
                for &child in &self.c.blocks[id.get()].nodes {
                    if matches!(self.c.get_node(child), AstNode::Comment) {
                        continue;
                    }
                    output =
                        self.pipeline(child, input.take().unwrap_or_else(PipelineData::empty))?;
                }
                return Ok(output);
            }
            AstNode::Pipeline(id) => {
                let mut input = input;
                for &child in &self.c.pipelines[id.get()].nodes {
                    input = self.pipeline(child, input)?;
                }
                return Ok(input);
            }
            AstNode::Call(_) => return self.call(node, input),
            AstNode::If {
                condition,
                then_block,
                else_block,
            } => {
                let condition = self
                    .value(condition)?
                    .as_bool()
                    .map_err(|e| source_error(node, e.to_string()))?;
                return if condition {
                    self.pipeline(then_block, input)
                } else if let Some(block) = else_block {
                    self.pipeline(block, input)
                } else {
                    Ok(PipelineData::empty())
                };
            }
            AstNode::Not(operand) => Value::bool(
                !self
                    .value(operand)?
                    .as_bool()
                    .map_err(|e| source_error(node, e.to_string()))?,
                span,
            ),
            AstNode::BinaryOp { lhs, op, rhs } => {
                let lhs = self.value(lhs)?;
                let operator = *self.c.get_node(op);
                if operator == AstNode::And && lhs.is_false() {
                    Value::bool(false, span)
                } else if operator == AstNode::Or && lhs.is_true() {
                    Value::bool(true, span)
                } else {
                    let rhs = self.value(rhs)?;
                    self.binary(lhs, op, rhs, node)?
                }
            }
            AstNode::List(id) => {
                let mut values = Vec::new();
                for &item in &self.c.lists[id.get()].items {
                    if let AstNode::Spread(inner) = *self.c.get_node(item) {
                        match self
                            .value(inner)?
                            .expand_bounded_range(span)
                            .map_err(|e| source_error(item, e.to_string()))?
                        {
                            Value::List { vals, .. } => values.extend(vals),
                            Value::Nothing { .. } => {}
                            _ => {
                                return Err(source_error(
                                    item,
                                    "Cannot spread this constant as a list",
                                ));
                            }
                        }
                    } else {
                        values.push(self.value(item)?);
                    }
                }
                Value::list(values, span)
            }
            AstNode::Record(id) => {
                let mut record = nu_protocol::Record::new();
                for &(key, value) in &self.c.records[id.get()].pairs {
                    record.push(
                        self.value(key)?
                            .coerce_into_string()
                            .map_err(|e| source_error(key, e.to_string()))?,
                        self.value(value)?,
                    );
                }
                Value::record(record, span)
            }
            AstNode::Table(id) => {
                let table = &self.c.tables[id.get()];
                let AstNode::List(header) = *self.c.get_node(table.header) else {
                    return Err(source_error(node, "Constant table has no header"));
                };
                let headers = self.c.lists[header.get()]
                    .items
                    .iter()
                    .map(|&node| {
                        self.value(node)?
                            .coerce_into_string()
                            .map_err(|e| source_error(node, e.to_string()))
                    })
                    .collect::<Result<Vec<_>, SourceError>>()?;
                let rows = table.cols.first().map_or(0, Vec::len);
                if table.cols.len() != headers.len()
                    || table.cols.iter().any(|column| column.len() != rows)
                {
                    return Err(source_error(
                        node,
                        "Constant table row has the wrong number of cells",
                    ));
                }
                let mut values = Vec::with_capacity(rows);
                for row in 0..rows {
                    let mut record = nu_protocol::Record::new();
                    for (header, column) in headers.iter().zip(&table.cols) {
                        record.push(header.clone(), self.value(column[row])?);
                    }
                    values.push(Value::record(record, span));
                }
                Value::list(values, span)
            }
            AstNode::MemberAccess { .. } => {
                let (head, members) = self.path(node)?;
                self.value(head)?
                    .follow_cell_path(&members)
                    .map_err(|e| source_error(node, e.to_string()))?
                    .into_owned()
            }
            AstNode::Range { lhs, rhs } => Value::range(
                nu_protocol::Range::new(
                    self.value(lhs)?,
                    Value::nothing(span),
                    self.value(rhs)?,
                    RangeInclusion::Inclusive,
                    span,
                )
                .map_err(|e| source_error(node, e.to_string()))?,
                span,
            ),
            AstNode::RangeBounds {
                start,
                next,
                end,
                inclusive,
            } => {
                let start = start
                    .map(|n| self.value(n))
                    .transpose()?
                    .unwrap_or_else(|| Value::nothing(span));
                let next = next
                    .map(|n| self.value(n))
                    .transpose()?
                    .unwrap_or_else(|| Value::nothing(span));
                let end = end
                    .map(|n| self.value(n))
                    .transpose()?
                    .unwrap_or_else(|| Value::nothing(span));
                Value::range(
                    nu_protocol::Range::new(
                        start,
                        next,
                        end,
                        if inclusive {
                            RangeInclusion::Inclusive
                        } else {
                            RangeInclusion::RightExclusive
                        },
                        span,
                    )
                    .map_err(|e| source_error(node, e.to_string()))?,
                    span,
                )
            }
            AstNode::StringInterp(id) => {
                let mut output = String::new();
                let interpolation = &self.c.string_interps[id.get()];
                for &part in &interpolation.parts {
                    if interpolation.chunks.contains(&part) {
                        output.push_str(
                            &literal::string_chunk(
                                self.c.node_as_str(part),
                                text.starts_with("$\""),
                            )
                            .map_err(|e| source_error(part, e))?,
                        );
                    } else {
                        output.push_str(
                            &self
                                .value(part)?
                                .to_expanded_string(", ", self.ws.permanent().get_config()),
                        );
                    }
                }
                Value::string(output, span)
            }
            _ => {
                return Err(source_error(
                    node,
                    "Expression is not supported in a compile-time constant",
                ));
            }
        };
        Ok(value.into_pipeline_data())
    }
    fn call(&mut self, node: NodeId, input: PipelineData) -> Result<PipelineData, SourceError> {
        let resolution = self
            .resolved
            .calls
            .get(&node)
            .ok_or_else(|| source_error(node, "External commands cannot run in a constant"))?;
        let Decl::Builtin(builtin) = resolution.decl_id else {
            return Err(source_error(
                node,
                "Custom commands cannot run in a constant",
            ));
        };
        let id = self
            .b
            .builtins
            .get(&builtin)
            .or_else(|| self.c.runtime_commands.get(&builtin))
            .copied()
            .ok_or_else(|| source_error(node, "Constant command has no runtime declaration"))?;
        if !self.ws.get_decl(id).is_const() || self.ws.get_decl(id).is_keyword() {
            return Err(source_error(
                node,
                format!(
                    "Command `{}` is not const-capable",
                    self.ws.get_decl(id).name()
                ),
            ));
        }
        let mut arguments = Vec::new();
        for arg in &resolution.ordered {
            match arg {
                OrderedArg::Positional { value, .. } => {
                    arguments.push(Argument::Positional {
                        span: self.span(*value),
                        val: self.value(*value)?,
                    });
                }
                OrderedArg::Spread { value, .. } => {
                    let value = self
                        .value(*value)?
                        .expand_bounded_range(self.span(*value))
                        .map_err(|e| source_error(node, e.to_string()))?;
                    arguments.push(Argument::Spread {
                        span: value.span(),
                        vals: value,
                    });
                }
                OrderedArg::Named {
                    source,
                    name,
                    short,
                    value,
                    attached,
                    ..
                } => {
                    let short = short.map(|c| c.to_string()).unwrap_or_default();
                    let (data, name, short) = data_from_name_and_short(name, &short);
                    arguments.push(if let Some(value) = value {
                        Argument::Named {
                            data,
                            name,
                            short,
                            span: self.span(*source),
                            val: self.value(*value)?,
                            attached: *attached,
                        }
                    } else {
                        Argument::Flag {
                            data,
                            name,
                            short,
                            span: self.span(*source),
                        }
                    });
                }
            }
        }
        let arguments = normalize_engine_arguments(&self.ws.get_decl(id).signature(), arguments)
            .map_err(|e| source_error(node, e.to_string()))?;
        let mut stack = Stack::new();
        let mut call = Call::build(id, self.span(node));
        for argument in arguments {
            call.add_argument(&mut stack, argument);
        }
        let call = call.finish();
        let previous = std::mem::take(&mut self.ws.files);
        let local = self.c.get_span(node);
        if let Some((name, _, _)) = self
            .c
            .file_offsets
            .iter()
            .find(|(_, start, end)| *start <= local.start && local.end <= *end)
            && !name.starts_with('<')
            && !name.starts_with("repl_entry ")
        {
            self.ws.files = FileStack::with_file(std::path::PathBuf::from(name));
        }
        let result = self
            .ws
            .get_decl(id)
            .run_const(self.ws, &mut stack, &call, input)
            .map_err(|e| source_error(node, e.to_string()));
        self.ws.files = previous;
        result
    }
    fn path(&mut self, node: NodeId) -> Result<(NodeId, Vec<PathMember>), SourceError> {
        let mut head = node;
        let mut fields = Vec::new();
        while let AstNode::MemberAccess { target, field } = *self.c.get_node(head) {
            fields.push(field);
            head = target;
        }
        fields.reverse();
        let members = fields
            .into_iter()
            .map(|field| {
                let span = self.span(field);
                let optional = self.c.optional_fields.contains(&field);
                if matches!(self.c.get_node(field), AstNode::Int) {
                    Ok(PathMember::Int {
                        val: literal::integer(self.c.node_as_str(field))
                            .map_err(|e| source_error(field, e))?
                            .try_into()
                            .map_err(|_| source_error(field, "Negative cell-path index"))?,
                        span,
                        optional,
                    })
                } else {
                    Ok(PathMember::String {
                        val: literal::string(self.c.node_as_str(field))
                            .map_err(|e| source_error(field, e))?,
                        span,
                        optional,
                        casing: nu_protocol::casing::Casing::Sensitive,
                    })
                }
            })
            .collect::<Result<_, SourceError>>()?;
        Ok((head, members))
    }
    fn binary(
        &self,
        lhs: Value,
        op: NodeId,
        rhs: Value,
        node: NodeId,
    ) -> Result<Value, SourceError> {
        let span = self.span(node);
        let o = self.span(op);
        let result = match self.c.get_node(op) {
            AstNode::Plus => lhs.add(o, &rhs, span),
            AstNode::Minus => lhs.sub(o, &rhs, span),
            AstNode::Multiply => lhs.mul(o, &rhs, span),
            AstNode::Divide => lhs.div(o, &rhs, span),
            AstNode::FloorDiv => lhs.floor_div(o, &rhs, span),
            AstNode::Modulo => lhs.modulo(o, &rhs, span),
            AstNode::Pow => lhs.pow(o, &rhs, span),
            AstNode::Append => lhs.concat(o, &rhs, span),
            AstNode::Equal => lhs.eq(o, &rhs, span),
            AstNode::NotEqual => lhs.ne(o, &rhs, span),
            AstNode::LessThan => lhs.lt(o, &rhs, span),
            AstNode::LessThanOrEqual => lhs.lte(o, &rhs, span),
            AstNode::GreaterThan => lhs.gt(o, &rhs, span),
            AstNode::GreaterThanOrEqual => lhs.gte(o, &rhs, span),
            AstNode::And => lhs.and(o, &rhs, span),
            AstNode::Or => lhs.or(o, &rhs, span),
            AstNode::Xor => lhs.xor(o, &rhs, span),
            AstNode::In => lhs.r#in(o, &rhs, span),
            AstNode::NotIn => lhs.not_in(o, &rhs, span),
            AstNode::Has => lhs.has(o, &rhs, span),
            AstNode::NotHas => lhs.not_has(o, &rhs, span),
            AstNode::StartsWith => lhs.starts_with(o, &rhs, span),
            AstNode::NotStartsWith => lhs.not_starts_with(o, &rhs, span),
            AstNode::EndsWith => lhs.ends_with(o, &rhs, span),
            AstNode::NotEndsWith => lhs.not_ends_with(o, &rhs, span),
            AstNode::OlderThan => lhs.older_than(o, &rhs, span),
            AstNode::NewerThan => lhs.newer_than(o, &rhs, span),
            AstNode::RegexMatch => lhs.regex_match(self.ws.permanent(), o, &rhs, false, span),
            AstNode::NotRegexMatch => lhs.regex_match(self.ws.permanent(), o, &rhs, true, span),
            _ => return Err(source_error(op, "Operator is not supported in constants")),
        };
        result.map_err(|e| source_error(op, e.to_string()))
    }
}
