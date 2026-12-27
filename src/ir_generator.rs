//! Direct lowering from this parser's flat AST to Nushell's public IR.

mod advanced;
pub mod builder;
mod calls;
mod control_flow;
pub mod literal;
mod values;

use crate::compiler::Compiler;
use crate::errors::{Severity, SourceError};
use crate::id::NodeId;
use crate::parser::AstNode;
use crate::runtime::RuntimeBindings;
use builder::IrBlockBuilder;
use nu_protocol::ast::{Boolean, Comparison, Math, Operator, Pattern};
use nu_protocol::ir::{Instruction, IrBlock, Literal};
use nu_protocol::{RegId, Span, Value};
use std::sync::Arc;

pub const BLOCK_INPUT: RegId = RegId::new(0);

/// Generates IR directly; Nushell `Expression` objects are never constructed.
pub struct IrGenerator<'a> {
    pub(crate) compiler: &'a Compiler,
    pub(crate) bindings: Option<&'a RuntimeBindings>,
    pub(crate) errors: Vec<SourceError>,
    pub(crate) builder: IrBlockBuilder,
    root: Option<NodeId>,
    generated: bool,
    unbound_variables: bool,
    pub(crate) loops: Vec<control_flow::LoopContext>,
    pub(crate) handler_depth: usize,
    pub(crate) input_value: Option<RegId>,
    input_dependencies: Arc<[bool]>,
    pub(crate) redirect_out: nu_protocol::ir::RedirectMode,
    pub(crate) redirect_err: nu_protocol::ir::RedirectMode,
}

impl<'a> IrGenerator<'a> {
    pub fn new(compiler: &'a Compiler) -> Self {
        Self::with_input_dependencies(compiler, None, Self::input_dependencies(compiler))
    }

    pub(crate) fn input_dependencies(compiler: &Compiler) -> Arc<[bool]> {
        calls::input_dependencies(compiler).into()
    }

    /// Share immutable analysis across the root and executable bodies of one compilation.
    pub(crate) fn with_input_dependencies(
        compiler: &'a Compiler,
        bindings: Option<&'a RuntimeBindings>,
        input_dependencies: Arc<[bool]>,
    ) -> Self {
        Self {
            compiler,
            bindings,
            errors: vec![],
            builder: IrBlockBuilder::new(),
            root: None,
            generated: false,
            unbound_variables: false,
            loops: vec![],
            handler_depth: 0,
            input_value: None,
            input_dependencies,
            redirect_out: nu_protocol::ir::RedirectMode::Caller,
            redirect_err: nu_protocol::ir::RedirectMode::Caller,
        }
    }

    /// Use registered runtime IDs and engine spans when emitting executable IR.
    pub fn with_bindings(compiler: &'a Compiler, bindings: &'a RuntimeBindings) -> Self {
        Self::with_input_dependencies(compiler, Some(bindings), Self::input_dependencies(compiler))
    }

    /// Compile the root recorded by `Parser::parse`. Calling again starts a fresh block.
    pub fn generate(&mut self) {
        match self.compiler.root {
            Some(root) => self.generate_root(root),
            None => {
                self.reset(None);
                if let Err(message) = self
                    .builder
                    .push(Instruction::Return { src: BLOCK_INPUT }, Span::unknown())
                {
                    self.errors.push(source_error(NodeId::ZERO, message));
                }
            }
        }
    }

    /// Compile an explicit root. Diagnostics remain available through `errors()`.
    pub fn generate_root(&mut self, root: NodeId) {
        self.reset(Some(root));
        if let Err(error) = self.lower_node(root, Some(BLOCK_INPUT), BLOCK_INPUT) {
            self.errors.push(error);
            return;
        }
        if let Err(error) = self.emit(root, Instruction::Return { src: BLOCK_INPUT }) {
            self.errors.push(error);
        }
    }

    fn reset(&mut self, root: Option<NodeId>) {
        self.builder = IrBlockBuilder::new();
        self.errors.clear();
        self.root = root;
        self.generated = true;
        self.unbound_variables = false;
        self.loops.clear();
        self.handler_depth = 0;
        self.input_value = None;
    }

    /// Finish and validate the block. Partial or failed generation is never returned.
    pub fn finish(self) -> Result<IrBlock, Vec<SourceError>> {
        if !self.errors.is_empty() {
            return Err(self.errors);
        }
        let root = self.root.unwrap_or(NodeId::ZERO);
        if self.unbound_variables {
            return Err(vec![source_error(
                root,
                "Executable variable IR requires runtime bindings",
            )]);
        }
        if !self.generated {
            return Err(vec![source_error(root, "IR generation has not run")]);
        }
        self.builder
            .finish()
            .map_err(|message| vec![source_error(root, message)])
    }

    pub fn block(self) -> Result<IrBlock, Vec<SourceError>> {
        self.finish()
    }

    pub fn errors(&self) -> &Vec<SourceError> {
        &self.errors
    }

    pub fn print(&self) {
        print!("{}", self.display_state());
    }

    pub fn display_state(&self) -> String {
        // Display resolved branch indexes after successful generation while
        // retaining partial instructions for diagnostics on failed generation.
        let finalized = self.builder.clone().finish().ok();
        let block = finalized.as_ref().unwrap_or_else(|| self.builder.ir());
        let mut result = format!(
            "==== IR ====\nregister_count: {}\nfile_count: {}\n",
            block.register_count, block.file_count
        );
        for (index, instruction) in block.instructions.iter().enumerate() {
            result.push_str(&format!("{index}: {instruction:?}\n"));
        }
        if !self.errors.is_empty() {
            result.push_str("==== IR ERRORS ====\n");
            for error in &self.errors {
                result.push_str(&format!(
                    "{:?} (NodeId {}): {}\n",
                    error.severity,
                    error.node_id.get(),
                    error.message
                ));
            }
        }
        result
    }

    pub(crate) fn span(&self, node: NodeId) -> Span {
        let Some(span) = self.compiler.spans.get(node.get()) else {
            return Span::unknown();
        };
        self.bindings
            .map_or(Span::new(span.start, span.end), |bindings| {
                bindings.span(*span)
            })
    }

    pub(crate) fn emit(
        &mut self,
        node: NodeId,
        instruction: Instruction,
    ) -> Result<(), SourceError> {
        self.builder
            .push(instruction, self.span(node))
            .map_err(|message| source_error(node, message))
    }

    pub(crate) fn next_register(&mut self, node: NodeId) -> Result<RegId, SourceError> {
        self.builder
            .next_register()
            .map_err(|message| source_error(node, message))
    }

    pub(crate) fn drain_statement(&mut self, node: NodeId, src: RegId) -> Result<(), SourceError> {
        self.builder
            .drain_statement(src, self.span(node))
            .map_err(|message| source_error(node, message))
    }

    /// Literal and ordinary variable loads already produce values. A declared
    /// command output type is not enough to make this assumption: calls and
    /// pipelines can still produce streams and must retain their collection.
    pub(crate) fn collect_value(
        &mut self,
        node: NodeId,
        register: RegId,
    ) -> Result<(), SourceError> {
        let mut value = node;
        loop {
            match self.compiler.get_node(value) {
                AstNode::PipeElement {
                    expr,
                    redirection: None,
                } => value = *expr,
                AstNode::Int
                | AstNode::Float
                | AstNode::Duration
                | AstNode::Filesize
                | AstNode::Datetime
                | AstNode::Binary
                | AstNode::String
                | AstNode::RawString
                | AstNode::Name
                | AstNode::True
                | AstNode::False
                | AstNode::Null => return Ok(()),
                AstNode::Variable if self.compiler.get_span_contents(value) != b"$in" => {
                    return Ok(());
                }
                AstNode::BinaryOp { op, .. }
                    if !matches!(
                        self.compiler.get_node(*op),
                        AstNode::Assignment
                            | AstNode::AddAssignment
                            | AstNode::SubtractAssignment
                            | AstNode::MultiplyAssignment
                            | AstNode::DivideAssignment
                            | AstNode::AppendAssignment
                    ) =>
                {
                    return Ok(());
                }
                _ => return self.emit(node, Instruction::Collect { src_dst: register }),
            }
        }
    }

    pub(crate) fn load_literal(
        &mut self,
        node: NodeId,
        output: RegId,
        lit: Literal,
    ) -> Result<(), SourceError> {
        self.emit(node, Instruction::LoadLiteral { dst: output, lit })
    }

    pub(crate) fn lower_node(
        &mut self,
        node: NodeId,
        input: Option<RegId>,
        output: RegId,
    ) -> Result<(), SourceError> {
        let previous = self.input_value;
        if let Some(input) = input
            && self
                .input_dependencies
                .get(node.get())
                .copied()
                .unwrap_or(false)
        {
            self.emit(node, Instruction::Collect { src_dst: input })?;
            let saved = self.next_register(node)?;
            self.emit(
                node,
                Instruction::Clone {
                    dst: saved,
                    src: input,
                },
            )?;
            self.input_value = Some(saved);
        }
        let result = self.lower_node_inner(node, input, output);
        self.input_value = previous;
        result
    }

    fn lower_node_inner(
        &mut self,
        node: NodeId,
        input: Option<RegId>,
        output: RegId,
    ) -> Result<(), SourceError> {
        if self.compiler.sources.noops.contains(&node) {
            return self.load_literal(node, output, Literal::Empty);
        }
        let ast = self
            .compiler
            .ast_nodes
            .get(node.get())
            .copied()
            .ok_or_else(|| source_error(node, "Invalid AST root"))?;
        match ast {
            AstNode::Def { .. }
            | AstNode::Alias { .. }
            | AstNode::TypeAlias { .. }
            | AstNode::Module { .. }
            | AstNode::Extern { .. } => self.load_literal(node, output, Literal::Empty),
            AstNode::Use { .. } => self.lower_import(node, input, output),
            AstNode::Export { inner } => self.lower_node(inner, input, output),
            AstNode::Hide { .. } => self.load_literal(node, output, Literal::Empty),
            AstNode::Where { call } => self.lower_node(call, input, output),
            AstNode::Run { call } => self.lower_node(call, input, output),
            AstNode::Source { .. } | AstNode::SourceEnv { .. } => {
                self.lower_source(node, input, output)
            }
            AstNode::ExportEnv { block } => {
                self.lower_node(block, input, output)?;
                self.load_literal(node, output, Literal::Empty)
            }
            AstNode::OverlayNew { .. }
            | AstNode::OverlayUse { .. }
            | AstNode::OverlayHide { .. } => Err(source_error(
                node,
                "Overlay execution is not implemented by this frontend",
            )),
            AstNode::Closure { .. } => {
                let id = self
                    .bindings
                    .and_then(|bindings| bindings.blocks.get(&node))
                    .copied()
                    .ok_or_else(|| {
                        source_error(node, "Closure has no executable runtime registration")
                    })?;
                self.load_literal(node, output, Literal::Closure(id))
            }
            AstNode::Call(_) => self.lower_call(node, input, output),
            AstNode::Pipeline(id) => self.lower_pipeline(node, id, input, output),
            AstNode::PipeElement { expr, redirection } => {
                self.lower_redirect(node, expr, redirection, input, output)
            }
            AstNode::Try {
                try_block,
                catch_block,
                finally_block,
            } => self.lower_try(node, try_block, catch_block, finally_block, input, output),
            AstNode::Match(id) => self.lower_match(node, id, input, output),
            AstNode::Block(id) => {
                let scope_start = self.builder.here();
                let nodes = &self.compiler.blocks[id.get()].nodes;
                if nodes.is_empty() {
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
                }
                for (index, child) in nodes.iter().copied().enumerate() {
                    self.lower_node(child, if index == 0 { input } else { None }, output)?;
                    if index + 1 < nodes.len() {
                        self.drain_statement(child, output)?;
                    }
                }
                if self.root != Some(node)
                    && let Some(scope) = self
                        .bindings
                        .and_then(|bindings| bindings.scopes.get(&node))
                {
                    self.builder.record_scope(scope_start, scope.clone());
                }
                Ok(())
            }
            AstNode::Statement(inner) => {
                self.lower_node(inner, input, output)?;
                self.drain_statement(node, output)?;
                self.load_literal(node, output, Literal::Empty)
            }
            AstNode::If { .. }
            | AstNode::Loop { .. }
            | AstNode::While { .. }
            | AstNode::For { .. }
            | AstNode::Break
            | AstNode::Continue
            | AstNode::Return(_) => self.lower_control_flow(node, ast, input, output),
            AstNode::Not(operand) => {
                self.lower_node(operand, input, output)?;
                self.collect_value(operand, output)?;
                self.emit(node, Instruction::Not { src_dst: output })
            }
            AstNode::BinaryOp { lhs, op, rhs } => {
                self.lower_binary(node, lhs, op, rhs, input, output)
            }
            AstNode::List(_)
            | AstNode::CellPath
            | AstNode::Record(_)
            | AstNode::Table(_)
            | AstNode::StringInterp(_)
            | AstNode::Range { .. }
            | AstNode::RangeBounds { .. }
            | AstNode::MemberAccess { .. }
            | AstNode::Variable
            | AstNode::Let { .. }
            | AstNode::Const { .. } => self.lower_value(node, ast, input, output),
            AstNode::Int
            | AstNode::Float
            | AstNode::Duration
            | AstNode::Filesize
            | AstNode::Datetime
            | AstNode::Binary
            | AstNode::String
            | AstNode::RawString
            | AstNode::Name
            | AstNode::True
            | AstNode::False
            | AstNode::Null => {
                let source = std::str::from_utf8(self.compiler.get_span_contents(node))
                    .map_err(|_| source_error(node, "literal is not valid UTF-8"))?;
                let lit = match ast {
                    AstNode::Int => Literal::Int(
                        literal::integer(source).map_err(|message| source_error(node, message))?,
                    ),
                    AstNode::Float => Literal::Float(
                        literal::float(source).map_err(|message| source_error(node, message))?,
                    ),
                    AstNode::Duration | AstNode::Filesize => {
                        match literal::unit_value(source, self.span(node))
                            .map_err(|message| source_error(node, message))?
                        {
                            Value::Duration { val, .. } => Literal::Duration(val),
                            Value::Filesize { val, .. } => Literal::Filesize(val),
                            _ => unreachable!("unit literal type"),
                        }
                    }
                    AstNode::Datetime => Literal::Date(Box::new(
                        literal::datetime(source).map_err(|message| source_error(node, message))?,
                    )),
                    AstNode::Binary => {
                        let bytes = literal::binary(source)
                            .map_err(|message| source_error(node, message))?;
                        Literal::Binary(
                            self.builder
                                .data(bytes)
                                .map_err(|message| source_error(node, message))?,
                        )
                    }
                    AstNode::True => Literal::Bool(true),
                    AstNode::False => Literal::Bool(false),
                    AstNode::Null => Literal::Nothing,
                    _ => {
                        let decoded = if ast == AstNode::RawString {
                            literal::raw_string(source)
                        } else {
                            literal::string(source)
                        }
                        .map_err(|message| source_error(node, message))?;
                        let data = self
                            .builder
                            .data(decoded)
                            .map_err(|message| source_error(node, message))?;
                        if ast == AstNode::RawString {
                            Literal::RawString(data)
                        } else {
                            Literal::String(data)
                        }
                    }
                };
                self.load_literal(node, output, lit)
            }
            _ => Err(source_error(
                node,
                format!("node {ast:?} not supported yet"),
            )),
        }
    }

    fn lower_binary(
        &mut self,
        node: NodeId,
        lhs: NodeId,
        op: NodeId,
        rhs: NodeId,
        input: Option<RegId>,
        output: RegId,
    ) -> Result<(), SourceError> {
        if matches!(
            self.compiler.get_node(op),
            AstNode::Assignment
                | AstNode::AddAssignment
                | AstNode::SubtractAssignment
                | AstNode::MultiplyAssignment
                | AstNode::DivideAssignment
                | AstNode::AppendAssignment
        ) {
            return self.lower_assignment(node, lhs, op, rhs, input, output);
        }
        let operator = self.node_to_operator(op)?;
        self.lower_node(lhs, input, output)?;
        self.collect_value(lhs, output)?;
        let short_circuit = match operator {
            Operator::Boolean(Boolean::And) => Some(false),
            Operator::Boolean(Boolean::Or) => Some(true),
            _ => None,
        };
        let done = if let Some(value) = short_circuit {
            let done = self.builder.label();
            self.builder
                .branch(
                    Instruction::Match {
                        pattern: Box::new(Pattern::Value(Value::bool(value, self.span(op)))),
                        src: output,
                        index: 0,
                    },
                    done,
                    self.span(op),
                )
                .map_err(|message| source_error(op, message))?;
            Some(done)
        } else {
            None
        };
        let right = self.next_register(rhs)?;
        self.lower_node(rhs, None, right)?;
        if !self.is_materialized_rhs_call(rhs) {
            self.collect_value(rhs, right)?;
        }
        self.emit(
            op,
            Instruction::BinaryOp {
                lhs_dst: output,
                op: operator,
                rhs: right,
            },
        )?;
        if let Some(done) = done {
            self.builder
                .set_label(done)
                .map_err(|message| source_error(node, message))?;
        }
        Ok(())
    }

    /// Only this no-input, immediately consumed RHS can use the local return proof.
    /// Generic collection stays conservative: pipeline calls can inherit exit
    /// futures even when their own bodies return a materialized value.
    fn is_materialized_rhs_call(&self, mut node: NodeId) -> bool {
        let Some(bindings) = self.bindings else {
            return false;
        };
        let mut remaining = self.compiler.ast_nodes.len();
        loop {
            let Some(next) = remaining.checked_sub(1) else {
                return false;
            };
            remaining = next;
            match self.compiler.get_node(node) {
                AstNode::Block(id) => {
                    let [expression] = self.compiler.blocks[id.get()].nodes.as_slice() else {
                        return false;
                    };
                    node = *expression;
                }
                AstNode::PipeElement {
                    expr,
                    redirection: None,
                } => node = *expr,
                AstNode::Call(_) => {
                    let call = self.compiler.get_call(node);
                    if call.has_caret
                        || call.force_builtin
                        || self.compiler.prepared_plugin_imports.contains_key(&node)
                        || self.compiler.plugin_use_help.contains_key(&node)
                    {
                        return false;
                    }
                    let Some(resolution) = self.compiler.call_resolution.get(&node) else {
                        return false;
                    };
                    if resolution.external
                        || resolution
                            .expanded_parts
                            .as_ref()
                            .is_some_and(|parts| parts != &call.parts)
                    {
                        return false;
                    }
                    let crate::resolver::Decl::Custom(local) = resolution.decl_id else {
                        return false;
                    };
                    return bindings.declarations.get(&local).is_some_and(|runtime| {
                        bindings.materialized_declarations.contains(runtime)
                    });
                }
                _ => return false,
            }
        }
    }

    fn node_to_operator(&self, node: NodeId) -> Result<Operator, SourceError> {
        use AstNode::*;
        Ok(match self.compiler.get_node(node) {
            Pow => Operator::Math(Math::Pow),
            Multiply => Operator::Math(Math::Multiply),
            Divide => Operator::Math(Math::Divide),
            FloorDiv => Operator::Math(Math::FloorDivide),
            Modulo => Operator::Math(Math::Modulo),
            Plus => Operator::Math(Math::Add),
            Minus => Operator::Math(Math::Subtract),
            Append => Operator::Math(Math::Concatenate),
            Equal => Operator::Comparison(Comparison::Equal),
            NotEqual => Operator::Comparison(Comparison::NotEqual),
            LessThan => Operator::Comparison(Comparison::LessThan),
            GreaterThan => Operator::Comparison(Comparison::GreaterThan),
            LessThanOrEqual => Operator::Comparison(Comparison::LessThanOrEqual),
            GreaterThanOrEqual => Operator::Comparison(Comparison::GreaterThanOrEqual),
            RegexMatch => Operator::Comparison(Comparison::RegexMatch),
            NotRegexMatch => Operator::Comparison(Comparison::NotRegexMatch),
            In => Operator::Comparison(Comparison::In),
            NotIn => Operator::Comparison(Comparison::NotIn),
            Has => Operator::Comparison(Comparison::Has),
            NotHas => Operator::Comparison(Comparison::NotHas),
            StartsWith => Operator::Comparison(Comparison::StartsWith),
            NotStartsWith => Operator::Comparison(Comparison::NotStartsWith),
            EndsWith => Operator::Comparison(Comparison::EndsWith),
            NotEndsWith => Operator::Comparison(Comparison::NotEndsWith),
            OlderThan => Operator::Comparison(Comparison::OlderThan),
            NewerThan => Operator::Comparison(Comparison::NewerThan),

            And => Operator::Boolean(Boolean::And),
            Or => Operator::Boolean(Boolean::Or),
            Xor => Operator::Boolean(Boolean::Xor),
            other => {
                return Err(source_error(
                    node,
                    format!("unsupported operator {other:?}"),
                ));
            }
        })
    }
}

pub(crate) fn source_error(node_id: NodeId, message: impl Into<String>) -> SourceError {
    SourceError {
        message: message.into(),
        node_id,
        severity: Severity::Error,
    }
}
