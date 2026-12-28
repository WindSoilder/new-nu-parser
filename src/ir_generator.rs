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
    input_dependencies: Vec<bool>,
    pub(crate) redirect_out: nu_protocol::ir::RedirectMode,
    pub(crate) redirect_err: nu_protocol::ir::RedirectMode,
}

impl<'a> IrGenerator<'a> {
    pub fn new(compiler: &'a Compiler) -> Self {
        Self {
            compiler,
            bindings: None,
            errors: vec![],
            builder: IrBlockBuilder::new(),
            root: None,
            generated: false,
            unbound_variables: false,
            loops: vec![],
            handler_depth: 0,
            input_value: None,
            input_dependencies: calls::input_dependencies(compiler),
            redirect_out: nu_protocol::ir::RedirectMode::Caller,
            redirect_err: nu_protocol::ir::RedirectMode::Caller,
        }
    }

    /// Use registered runtime IDs and engine spans when emitting executable IR.
    pub fn with_bindings(compiler: &'a Compiler, bindings: &'a RuntimeBindings) -> Self {
        Self {
            bindings: Some(bindings),
            ..Self::new(compiler)
        }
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

    pub(crate) fn reads_input(compiler: &Compiler, node: NodeId) -> bool {
        calls::input_dependencies(compiler)[node.get()]
    }
    pub(crate) fn generate_argument_values(
        &mut self,
        node: NodeId,
        values: &[NodeId],
        external: bool,
        needs_input: bool,
    ) {
        self.reset(Some(node));
        let result = (|| {
            if needs_input {
                self.emit(
                    node,
                    Instruction::Collect {
                        src_dst: BLOCK_INPUT,
                    },
                )?;
                let saved = self.next_register(node)?;
                self.emit(
                    node,
                    Instruction::Clone {
                        dst: saved,
                        src: BLOCK_INPUT,
                    },
                )?;
                self.input_value = Some(saved);
            }
            self.load_literal(
                node,
                BLOCK_INPUT,
                Literal::List {
                    capacity: values.len(),
                },
            )?;
            for &value in values {
                let register = self.next_register(value)?;
                if external
                    && matches!(
                        self.compiler.get_node(value),
                        AstNode::FlagLong(_) | AstNode::FlagShort(_) | AstNode::FlagShortGroup(_)
                    )
                {
                    let data = self
                        .builder
                        .data(self.compiler.get_span_contents(value))
                        .map_err(|e| source_error(value, e))?;
                    self.load_literal(value, register, Literal::String(data))?;
                } else {
                    self.lower_node(value, None, register)?;
                    self.emit(value, Instruction::Collect { src_dst: register })?;
                }
                self.emit(
                    value,
                    Instruction::ListPush {
                        src_dst: BLOCK_INPUT,
                        item: register,
                    },
                )?;
            }
            self.emit(node, Instruction::Return { src: BLOCK_INPUT })
        })();
        if let Err(error) = result {
            self.errors.push(error);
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
        let ast = self
            .compiler
            .ast_nodes
            .get(node.get())
            .copied()
            .ok_or_else(|| source_error(node, "Invalid AST root"))?;
        match ast {
            AstNode::Overlay(crate::parser::OverlayAction::Group) => {
                self.lower_keyword_group(node, b"overlay", output)
            }
            AstNode::Overlay(_) => self.lower_overlay(node, input, output),
            AstNode::Use { .. } | AstNode::ExportEnv { .. } => {
                self.lower_import(node, input, output)
            }
            AstNode::Export(None) => self.lower_keyword_group(node, b"export", output),
            AstNode::Export(Some(inner)) => self.lower_node(inner, input, output),
            AstNode::Module { .. }
            | AstNode::Hide { .. }
            | AstNode::Def { .. }
            | AstNode::Alias { .. }
            | AstNode::Extern { .. }
            | AstNode::Const { .. }
            | AstNode::TypeAlias { .. } => self.load_literal(node, output, Literal::Empty),
            AstNode::Closure { .. } | AstNode::RowCondition { .. } => {
                let id = self
                    .bindings
                    .and_then(|bindings| bindings.blocks.get(&node))
                    .copied()
                    .ok_or_else(|| {
                        source_error(node, "Closure has no executable runtime registration")
                    })?;
                self.load_literal(node, output, Literal::Closure(id))
            }
            AstNode::Call(_) | AstNode::PluginUse(_) => self.lower_call(node, input, output),
            AstNode::Source { .. } | AstNode::Run { .. } => self.lower_source(node, input, output),
            AstNode::Exit { code, abort } => self.lower_exit(node, code, abort, input, output),
            AstNode::Collect { closure, keep_env } => {
                self.lower_collect(node, closure, keep_env, input, output)
            }
            AstNode::Where { predicate } => self.lower_where(node, predicate, input, output),
            AstNode::Not(value) => {
                self.lower_node(value, input, output)?;
                self.emit(node, Instruction::Collect { src_dst: output })?;
                self.emit(node, Instruction::Not { src_dst: output })
            }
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
                        self.emit(child, Instruction::Drain { src: output })?;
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
                self.emit(node, Instruction::Drain { src: output })?;
                self.load_literal(node, output, Literal::Empty)
            }
            AstNode::If { .. }
            | AstNode::Loop { .. }
            | AstNode::While { .. }
            | AstNode::For { .. }
            | AstNode::Break
            | AstNode::Continue
            | AstNode::Return(_) => self.lower_control_flow(node, ast, input, output),
            AstNode::BinaryOp { lhs, op, rhs } => {
                self.lower_binary(node, lhs, op, rhs, input, output)
            }
            AstNode::List(_)
            | AstNode::Record(_)
            | AstNode::Table(_)
            | AstNode::StringInterp(_)
            | AstNode::Range { .. }
            | AstNode::MemberAccess { .. }
            | AstNode::Variable
            | AstNode::RowReference
            | AstNode::Let { .. } => self.lower_value(node, ast, input, output),
            AstNode::Int
            | AstNode::Float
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
        self.emit(lhs, Instruction::Collect { src_dst: output })?;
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
        self.emit(rhs, Instruction::Collect { src_dst: right })?;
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
