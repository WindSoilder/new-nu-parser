use crate::compiler::{Compiler, RollbackPoint, Span};
use crate::errors::{InputCompleteness, Severity, SourceError};
use crate::id::{
    AttributeId, BlockId, CallId, InOutTypesId, ListId, MatchId, NodeId, ParamsId, PipelineId,
    RecordId, StringInterpId, TableId, TypeArgsId,
};
use crate::lexer::{Token, Tokens};

use tracy_client::span;

pub struct Parser {
    pub compiler: Compiler,
    tokens: Tokens,
    editing: bool,
    completeness: InputCompleteness,
    /// Parenthesized pipelines treat newline/comment trivia as whitespace.
    /// Nested executable blocks restore statement-oriented newline handling.
    soft_newlines: bool,
    row_mode: bool,
}

#[derive(Debug, Clone)]
pub struct Block {
    pub nodes: Vec<NodeId>,
}

impl Block {
    pub fn new(nodes: Vec<NodeId>) -> Block {
        Block { nodes }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Params {
    pub nodes: Vec<NodeId>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StringInterp {
    pub parts: Vec<NodeId>,
    /// Parts originating from literal lexer chunks, rather than expressions.
    pub chunks: Vec<NodeId>,
}

impl StringInterp {
    pub fn new(parts: Vec<NodeId>, chunks: Vec<NodeId>) -> Self {
        Self { parts, chunks }
    }
}

impl Params {
    pub fn new(nodes: Vec<NodeId>) -> Self {
        Self { nodes }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct InOutTypes {
    pub nodes: Vec<NodeId>,
}

impl InOutTypes {
    pub fn new(nodes: Vec<NodeId>) -> Self {
        Self { nodes }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub parts: Vec<NodeId>,
    pub has_caret: bool,
    pub as_alias: bool,
    pub force_builtin: bool,
}

impl Call {
    pub fn new(parts: Vec<NodeId>, has_caret: bool, as_alias: bool) -> Self {
        Self {
            parts,
            has_caret,
            as_alias,
            force_builtin: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Attributes {
    pub nodes: Vec<NodeId>,
}

impl Attributes {
    pub fn new(nodes: Vec<NodeId>) -> Self {
        Self { nodes }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct List {
    pub items: Vec<NodeId>,
}

impl List {
    pub fn new(items: Vec<NodeId>) -> Self {
        Self { items }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Table {
    pub header: NodeId,
    pub cols: Vec<Vec<NodeId>>,
}

impl Table {
    pub fn new(header: NodeId, cols: Vec<Vec<NodeId>>) -> Self {
        Self { header, cols }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    pub pairs: Vec<(NodeId, NodeId)>,
}

impl Record {
    pub fn new(pairs: Vec<(NodeId, NodeId)>) -> Self {
        Self { pairs }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Match {
    pub target: NodeId,
    pub match_arms: Vec<(NodeId, NodeId)>,
    pub guards: Vec<Option<NodeId>>,
}

impl Match {
    pub fn new(target: NodeId, match_arms: Vec<(NodeId, NodeId)>) -> Self {
        Self {
            target,
            guards: vec![None; match_arms.len()],
            match_arms,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TypeArgs {
    pub args: Vec<NodeId>,
}

impl TypeArgs {
    pub fn new(args: Vec<NodeId>) -> Self {
        Self { args }
    }
}

// Pipeline just contains a list of expressions
//
// It's not allowed if there is only one element in pipeline, in that
// case, it's just an expression.
//
// Making such restriction can reduce indirect access on expression, which
// can improve performance in parse time.
#[derive(Debug, Clone, PartialEq)]
pub struct Pipeline {
    pub nodes: Vec<NodeId>,
    pub nexts: Vec<NodeId>,
}

impl Pipeline {
    pub fn new(nodes: Vec<NodeId>, nexts: Vec<NodeId>) -> Self {
        debug_assert!(
            nodes.len() > 1,
            "a pipeline must contain at least 2 nodes, or else it's actually an expression"
        );
        debug_assert!(
            nodes.len() == nexts.len() + 1,
            "the number of nexts must be one less than the number of nodes"
        );
        Self { nodes, nexts }
    }

    pub fn get_expressions(&self) -> &Vec<NodeId> {
        &self.nodes
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum BlockContext {
    Parentheses,
    /// Subexpressions inside a string interpolation.
    Interpolation,
    /// This block is a whole block of code not wrapped in curlies (e.g., a file)
    Bare,
    /// This block is wrapped in curlies
    Curlies,
    /// This block should be parsed as part of a closure starting after closure params
    Closure,
}

#[derive(Debug)]
pub enum ParamsContext {
    /// Params for a command signature
    Squares,
    /// Params for a closure
    Pipes,
    /// Fields for a record
    Angles,
}

#[derive(Debug)]
pub enum BarewordContext {
    /// Bareword is a string (e.g., in a list)
    String,
    /// Bareword is a name (e.g., in a call position)
    Call,
}

enum AssignmentOrExpression {
    Assignment(NodeId),
    Expression(NodeId),
}

impl AssignmentOrExpression {
    fn get_node_id(&self) -> NodeId {
        match self {
            AssignmentOrExpression::Assignment(i) | AssignmentOrExpression::Expression(i) => *i,
        }
    }
}

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum AstNode {
    Int,
    Float,
    Duration,
    Filesize,
    Datetime,
    Binary,
    /// A standalone cell-path value, or an argument shaped by its signature.
    CellPath,
    String,
    RawString,
    StringInterp(StringInterpId),
    Name,
    Type {
        name: NodeId,
        args: Option<NodeId>,
        optional: bool,
    },
    TypeArgs(TypeArgsId),
    RecordType {
        /// Contains [AstNode::Params]
        fields: NodeId,
        optional: bool,
    },
    TableType {
        /// Contains [AstNode::Params]
        fields: NodeId,
        optional: bool,
    },
    Variable,
    /// Non-code input retained by editing analysis; never produced by strict parsing.
    Comment,

    // Booleans
    True,
    False,

    // Empty values
    Null,

    // Operators
    Pow,
    Multiply,
    Divide,
    FloorDiv,
    Modulo,
    Plus,
    Minus,
    Equal,
    NotEqual,
    LessThan,
    GreaterThan,
    LessThanOrEqual,
    GreaterThanOrEqual,
    RegexMatch,
    NotRegexMatch,
    In,
    NotIn,
    Has,
    NotHas,
    StartsWith,
    NotStartsWith,
    EndsWith,
    NotEndsWith,
    OlderThan,
    NewerThan,
    Append,
    And,
    Xor,
    Or,

    // Pipe
    Pipe,
    OutErrPipe,
    ErrPipe,

    // Assignments
    Assignment,
    AddAssignment,
    SubtractAssignment,
    MultiplyAssignment,
    DivideAssignment,
    AppendAssignment,

    // Statements
    Let {
        variable_name: NodeId,
        ty: Option<NodeId>,
        initializer: NodeId,
        is_mutable: bool,
    },
    Const {
        variable_name: NodeId,
        ty: Option<NodeId>,
        initializer: NodeId,
    },
    While {
        condition: NodeId,
        block: NodeId,
    },
    For {
        variable: NodeId,
        range: NodeId,
        block: NodeId,
    },
    Loop {
        block: NodeId,
    },
    Return(Option<NodeId>),
    Break,
    Continue,

    // Definitions
    Def {
        attributes: Option<AttributeId>,
        name: NodeId,
        type_params: Option<NodeId>,
        params: NodeId,
        in_out_types: Option<NodeId>,
        block: NodeId,
        env: bool,
        wrapped: bool,
    },
    Extern {
        name: NodeId,
        params: NodeId,
    },
    Params(ParamsId),
    /// For a flag: ty and default should at least one of them exists
    /// Or else it should be defined as SwitchFlagParam
    FlagParam {
        long: NodeId,
        short: Option<NodeId>,
        ty: Option<NodeId>,
        // it can only exists if `ty` is not None
        custom_completion: Option<NodeId>,
        default: Option<NodeId>,
    },
    /// A switch is a special type flag which should not take a value, e.g: `--x`
    SwitchFlagParam {
        long: NodeId,
        short: Option<NodeId>,
    },
    PosParam {
        name: NodeId,
        ty: Option<NodeId>,
        // it can only exists if `ty` is not None
        custom_completion: Option<NodeId>,
        default: Option<NodeId>,
        is_optional: bool,
    },
    RestParam {
        name: NodeId,
        ty: Option<NodeId>,
        // it can only exists if `ty` is not None
        custom_completion: Option<NodeId>,
    },
    InOutTypes(InOutTypesId),
    /// Input/output type pair for a command
    InOutType(NodeId, NodeId),
    Closure {
        params: Option<NodeId>,
        block: NodeId,
    },
    Alias {
        new_name: NodeId,
        old_name: NodeId,
    },
    TypeAlias {
        name: NodeId,
        ty: NodeId,
    },
    Module {
        name: NodeId,
        block: NodeId,
    },
    /// Import declarations from a module. Import resolution is performed by a
    /// later module/export pass; this node preserves the parser-native syntax.
    Use {
        module: NodeId,
        members: Option<NodeId>,
    },
    /// Export a parser declaration from the containing module. The module
    /// registry/export binding pass consumes this boundary later.
    Export {
        inner: NodeId,
    },
    /// Hide declarations or builtins from the current lexical scope.
    Hide {
        names: NodeId,
    },
    /// Parser-native `where` wrapper. The inner call is kept so the runtime
    /// command can receive an explicit closure predicate. Bare row-condition
    /// shorthand still requires a later row-condition lowering pass.
    Where {
        call: NodeId,
    },
    /// Parser-native `run` wrapper. Dynamic script loading metadata is not
    /// available to this frontend yet, so the inner runtime call is preserved.
    Run {
        call: NodeId,
    },
    /// Parser-native `source` wrapper. File loading and parse-time scope
    /// effects require a later source/module pass; the call is preserved here.
    Source {
        call: NodeId,
    },
    /// Parser-native `source-env` wrapper. File loading and parse-time scope
    /// effects require a later source/module pass; the call is preserved here.
    SourceEnv {
        call: NodeId,
    },
    /// Parser-native `export-env` block. Environment publication across
    /// module/import boundaries requires a later module scope pass.
    ExportEnv {
        block: NodeId,
    },
    /// Parser-native `overlay new` declaration. Activation and import/hide
    /// semantics are handled by a later overlay scope pass.
    OverlayNew {
        name: NodeId,
    },
    /// Parser-native `overlay use` declaration. Activation and imported
    /// command binding require a later overlay/module scope pass.
    OverlayUse {
        module: NodeId,
        members: Option<NodeId>,
    },
    /// Parser-native `overlay hide` declaration.
    OverlayHide {
        name: NodeId,
    },
    /// Long flag ('--' + one or more letters)
    FlagLong(NodeId),
    /// Short flag ('-' + single letter)
    FlagShort(NodeId),
    /// Group of short flags ('-' + more than 1 letters)
    FlagShortGroup(NodeId),
    /// Spread
    Spread(NodeId),

    // Expressions
    Call(CallId),
    NamedValue {
        name: NodeId,
        value: NodeId,
    },
    RestPattern(Option<NodeId>),
    Not(NodeId),
    BinaryOp {
        lhs: NodeId,
        op: NodeId,
        rhs: NodeId,
    },
    Range {
        lhs: NodeId,
        rhs: NodeId,
    },
    RangeBounds {
        start: Option<NodeId>,
        next: Option<NodeId>,
        end: Option<NodeId>,
        inclusive: bool,
    },
    List(ListId),
    Table(TableId),
    Record(RecordId),
    MemberAccess {
        target: NodeId,
        field: NodeId,
    },
    Block(BlockId),
    Pipeline(PipelineId),
    If {
        condition: NodeId,
        then_block: NodeId,
        else_block: Option<NodeId>,
    },
    Try {
        try_block: NodeId,
        catch_block: Option<NodeId>,
        finally_block: Option<NodeId>,
    },
    Match(MatchId),
    Statement(NodeId),
    // Just an expression with redirection.
    PipeElement {
        expr: NodeId,
        redirection: Option<NodeId>,
    },
    // Redirections
    OutRedirect {
        target: NodeId,
        append: bool,
    },
    ErrRedirect {
        target: NodeId,
        append: bool,
    },
    OutErrRedirect {
        target: NodeId,
        append: bool,
    },
    Garbage,
}

pub const ASSIGNMENT_PRECEDENCE: usize = 10;

impl AstNode {
    pub fn precedence(&self) -> usize {
        match self {
            AstNode::Pow => 100,
            AstNode::Multiply | AstNode::Divide | AstNode::FloorDiv | AstNode::Modulo => 95,
            AstNode::Plus | AstNode::Minus => 90,
            AstNode::LessThan
            | AstNode::LessThanOrEqual
            | AstNode::GreaterThan
            | AstNode::GreaterThanOrEqual
            | AstNode::Equal
            | AstNode::NotEqual
            | AstNode::RegexMatch
            | AstNode::NotRegexMatch
            | AstNode::In
            | AstNode::NotIn
            | AstNode::Has
            | AstNode::NotHas
            | AstNode::StartsWith
            | AstNode::NotStartsWith
            | AstNode::EndsWith
            | AstNode::NotEndsWith
            | AstNode::OlderThan
            | AstNode::NewerThan
            | AstNode::Append => 80,
            AstNode::And => 50,
            AstNode::Xor => 45,
            AstNode::Or => 40,
            AstNode::Assignment
            | AstNode::AddAssignment
            | AstNode::SubtractAssignment
            | AstNode::MultiplyAssignment
            | AstNode::DivideAssignment
            | AstNode::AppendAssignment => ASSIGNMENT_PRECEDENCE,
            _ => 0,
        }
    }
}

impl Parser {
    pub fn new(compiler: Compiler, tokens: Tokens) -> Self {
        Self {
            compiler,
            tokens,
            editing: false,
            completeness: InputCompleteness::Complete,
            soft_newlines: false,
            row_mode: false,
        }
    }

    fn position(&mut self) -> usize {
        self.tokens.peek_span().start
    }

    fn get_span_end(&self, node_id: NodeId) -> usize {
        self.compiler.spans[node_id.get()].end
    }

    pub fn parse(mut self) -> Compiler {
        let _span = span!();
        self.compiler.root = Some(self.block(BlockContext::Bare));

        self.compiler
    }

    pub(crate) fn parse_row_condition(mut self, span: Span) -> (Compiler, NodeId) {
        let parameter = self.create_node(AstNode::Variable, span.start, span.start);
        self.compiler
            .synthetic_variable_names
            .insert(parameter, b"it".to_vec());
        self.row_mode = true;
        let expression = self.expression();
        if self.has_tokens() {
            self.error("Unexpected token in row predicate");
        }
        self.row_fields(expression, parameter, true);
        self.compiler.params.push(Params::new(vec![]));
        let pos = self.create_node(
            AstNode::PosParam {
                name: parameter,
                ty: None,
                custom_completion: None,
                default: None,
                is_optional: false,
            },
            span.start,
            span.start,
        );
        self.compiler
            .params
            .last_mut()
            .expect("new row params")
            .nodes
            .push(pos);
        let params = self.create_node(
            AstNode::Params(ParamsId::new(self.compiler.params.len() - 1)),
            span.start,
            span.start,
        );
        self.compiler.blocks.push(Block::new(vec![expression]));
        let block = self.create_node(
            AstNode::Block(BlockId::new(self.compiler.blocks.len() - 1)),
            span.start,
            span.end,
        );
        let closure = self.create_node(
            AstNode::Closure {
                params: Some(params),
                block,
            },
            span.start,
            span.end,
        );
        (self.compiler, closure)
    }

    fn row_fields(&mut self, node: NodeId, parameter: NodeId, field: bool) {
        if self.compiler.row_subexpressions.contains(&node) {
            return;
        }
        match *self.compiler.get_node(node) {
            AstNode::BinaryOp { lhs, op, rhs } => {
                self.row_fields(lhs, parameter, true);
                self.row_fields(
                    rhs,
                    parameter,
                    matches!(
                        self.compiler.get_node(op),
                        AstNode::And | AstNode::Or | AstNode::Xor
                    ),
                );
            }
            AstNode::Not(operand) => self.row_fields(operand, parameter, field),
            AstNode::MemberAccess { target, .. } => self.row_fields(target, parameter, field),
            AstNode::String | AstNode::Name
                if field
                    && !matches!(
                        self.compiler.get_span_contents(node).first(),
                        Some(b'\'' | b'"' | b'`')
                    ) =>
            {
                let span = self.compiler.get_span(node);
                let key = self.create_node(AstNode::String, span.start, span.end);
                self.compiler.ast_nodes[node.get()] = AstNode::MemberAccess {
                    target: parameter,
                    field: key,
                };
            }
            _ => {}
        }
    }

    /// Parse editing input, retaining recoverable structure and comment regions.
    /// The resulting AST is for analysis; submitted code must be parsed strictly.
    pub fn parse_for_editing(mut self) -> (Compiler, InputCompleteness) {
        self.editing = true;
        let comments: Vec<_> = self
            .tokens
            .comment_spans()
            .into_iter()
            .map(|span| self.create_node(AstNode::Comment, span.start, span.end))
            .collect();
        let root = self.block(BlockContext::Bare);
        if let AstNode::Block(block) = self.compiler.ast_nodes[root.get()] {
            self.compiler.blocks[block.get()].nodes.extend(comments);
        }
        self.compiler.root = Some(root);
        (self.compiler, self.completeness)
    }

    // difference between expression and simple_expression:
    //
    // expression can be a math expression, while simple_expression is just a single value.
    pub fn expression(&mut self) -> NodeId {
        let _span = span!();
        self.math_expression(false).get_node_id()
    }

    fn is_redirection(&self) -> bool {
        matches!(
            self.tokens.peek_token(),
            Token::OutGreaterThan
                | Token::OutErrGreaterThan
                | Token::ErrGreaterThan
                | Token::ErrGreaterGreaterThan
                | Token::OutGreaterGreaterThan
                | Token::OutErrGreaterGreaterThan
        )
    }

    fn redirection(&mut self) -> NodeId {
        if self.is_redirection() {
            let span_start = self.position();
            let redirection = self.tokens.peek_token();
            self.tokens.advance();
            // Redirection targets are filenames, so bare paths (including dots,
            // slashes and numeric names) must not become calls or cell paths.
            let expression = match self.tokens.peek_token() {
                Token::Dollar
                | Token::LParen
                | Token::DoubleQuotedString
                | Token::SingleQuotedString
                | Token::RawString
                | Token::DqStringInterpStart
                | Token::SqStringInterpStart => self.simple_expression(BarewordContext::String),
                _ => {
                    let start = self.tokens.peek_span().start;
                    let mut end = start;
                    while self.has_tokens()
                        && !self.is_newline()
                        && !self.is_semicolon()
                        && !self.is_rparen()
                        && !self.is_rcurly()
                        && !self.is_rsquare()
                        && !self.is_pipelike()
                        && !self.is_redirection()
                    {
                        let span = self.tokens.peek_span();
                        if end > start && span.start > end {
                            break;
                        }
                        end = span.end;
                        self.tokens.advance();
                    }
                    if end == start {
                        self.error("expected redirection filename")
                    } else {
                        self.create_node(AstNode::String, start, end)
                    }
                }
            };
            let span_end = self.position();
            let node = match redirection {
                Token::OutGreaterThan => AstNode::OutRedirect {
                    target: expression,
                    append: false,
                },
                Token::OutGreaterGreaterThan => AstNode::OutRedirect {
                    target: expression,
                    append: true,
                },
                Token::ErrGreaterThan => AstNode::ErrRedirect {
                    target: expression,
                    append: false,
                },
                Token::ErrGreaterGreaterThan => AstNode::ErrRedirect {
                    target: expression,
                    append: true,
                },
                Token::OutErrGreaterThan => AstNode::OutErrRedirect {
                    target: expression,
                    append: false,
                },
                Token::OutErrGreaterGreaterThan => AstNode::OutErrRedirect {
                    target: expression,
                    append: true,
                },
                _ => unreachable!(),
            };
            self.create_node(node, span_start, span_end)
        } else {
            self.error("expected redirection operator")
        }
    }

    fn pipe_element(&mut self) -> NodeId {
        let start = self.position();
        let expression = self.expression();
        let redirection = if self.is_redirection() {
            Some(self.redirection())
        } else {
            None
        };
        let end = self.position();
        self.create_node(
            AstNode::PipeElement {
                expr: expression,
                redirection,
            },
            start,
            end,
        )
    }

    fn pipeline(&mut self, first_element: NodeId, span_start: usize) -> NodeId {
        let mut pipe_elements = vec![first_element];
        let mut nexts = vec![];
        while self.is_pipelike() || self.skip_to_continuation_pipe() {
            let pipe = self.pipelike();
            nexts.push(pipe);
            self.skip_trivia();
            pipe_elements.push(self.pipe_element());
        }
        self.compiler
            .pipelines
            .push(Pipeline::new(pipe_elements, nexts));
        let span_end = self.position();
        self.create_node(
            AstNode::Pipeline(PipelineId::new(self.compiler.pipelines.len() - 1)),
            span_start,
            span_end,
        )
    }

    pub fn pipeline_or_expression_or_assignment(&mut self) -> NodeId {
        // get the first expression
        let _span = span!();
        let span_start = self.position();
        // Because we check `assignment` first
        // it's not good to invoke `pipe_elem` for pipeline element.
        let first = self.math_expression(true);
        let mut first_id = first.get_node_id();
        if let AssignmentOrExpression::Assignment(_) = &first {
            return first_id;
        }
        // additional check for redirection, because `match_expression` itself doesn't do this
        if self.is_redirection() {
            let redirection = self.redirection();
            let span_end = self.position();
            first_id = self.create_node(
                AstNode::PipeElement {
                    expr: first_id,
                    redirection: Some(redirection),
                },
                span_start,
                span_end,
            );
        }
        // pipeline with one element is an expression actually
        if !self.is_pipelike() && !self.skip_to_continuation_pipe() {
            return first_id;
        }
        self.pipeline(first_id, span_start)
    }

    pub fn pipeline_or_expression(&mut self) -> NodeId {
        let _span = span!();
        let span_start = self.position();
        let first_id = self.pipe_element();
        // pipeline with one element is an expression actually.
        if !self.is_pipelike() && !self.skip_to_continuation_pipe() {
            return first_id;
        }
        self.pipeline(first_id, span_start)
    }

    /// A leading pipe continues the previous expression across comment/newline
    /// trivia. Leave trivia untouched when the next token starts a statement.
    fn skip_to_continuation_pipe(&mut self) -> bool {
        if !matches!(self.tokens.peek_token(), Token::Newline | Token::Comment) {
            return false;
        }
        let saved = self.tokens.pos();
        let mut newline = false;
        while matches!(self.tokens.peek_token(), Token::Newline | Token::Comment) {
            newline |= self.tokens.peek_token() == Token::Newline;
            self.tokens.advance();
        }
        if newline
            && matches!(
                self.tokens.peek_token(),
                Token::Pipe | Token::ErrGreaterThanPipe | Token::OutErrGreaterThanPipe
            )
        {
            true
        } else {
            self.tokens.set_pos(saved);
            false
        }
    }

    fn skip_trivia(&mut self) {
        while self.is_newline() || self.is_comment() {
            self.tokens.advance();
        }
    }

    fn skip_soft_trivia(&mut self) {
        if self.soft_newlines {
            self.skip_trivia();
        }
    }

    fn has_expression_space(&self) -> bool {
        if self.soft_newlines && matches!(self.tokens.peek_token(), Token::Newline | Token::Comment)
        {
            return true;
        }
        let start = self.tokens.peek_span().start;
        start > 0
            && self.compiler.source.get(start - 1).is_some_and(|byte| {
                matches!(byte, b' ' | b'\t') || self.soft_newlines && matches!(byte, b'\r' | b'\n')
            })
    }

    fn math_expression(&mut self, allow_assignment: bool) -> AssignmentOrExpression {
        self.math_expression_from(allow_assignment, 0)
    }

    fn math_expression_from(
        &mut self,
        allow_assignment: bool,
        minimum_precedence: usize,
    ) -> AssignmentOrExpression {
        let _span = span!();
        let mut expr_stack = Vec::<(NodeId, NodeId)>::new();

        let mut last_prec = 1000000;

        let span_start = self.position();

        // Check for special forms
        if self.is_keyword(b"if") {
            return AssignmentOrExpression::Expression(self.if_expression());
        } else if self.is_keyword(b"match") {
            return AssignmentOrExpression::Expression(self.match_expression());
        } else if self.is_keyword(b"try") {
            return AssignmentOrExpression::Expression(self.try_expression());
        }
        if self.is_keyword(b"where") {
            return AssignmentOrExpression::Expression(self.where_expression());
        } else if self.is_keyword(b"run") {
            return AssignmentOrExpression::Expression(self.run_expression());
        } else if self.is_source_env_keyword() {
            return AssignmentOrExpression::Expression(self.source_env_expression());
        } else if self.is_keyword(b"source") {
            return AssignmentOrExpression::Expression(self.source_expression());
        } else if self.is_export_env_keyword() {
            return AssignmentOrExpression::Expression(self.export_env_expression());
        } else if self.is_keyword(b"overlay") {
            return AssignmentOrExpression::Expression(self.overlay_expression());
        }

        // Otherwise assume a math expression
        let mut leftmost = self.simple_expression(if self.row_mode {
            BarewordContext::String
        } else {
            BarewordContext::Call
        });

        if self.is_equals() {
            if !allow_assignment {
                self.error("assignment found in expression");
            }
            let op = self.operator();

            let rhs = self.pipeline_or_expression();
            let span_end = self.get_span_end(rhs);

            return AssignmentOrExpression::Assignment(self.create_node(
                AstNode::BinaryOp {
                    lhs: leftmost,
                    op,
                    rhs,
                },
                span_start,
                span_end,
            ));
        }

        while self.has_tokens() {
            self.skip_soft_trivia();
            if self.is_operator() {
                let missing_space_before_op = !self.has_expression_space();
                let op = if minimum_precedence > 0 {
                    let saved = self.tokens.pos();
                    let checkpoint = self.compiler.ast_nodes.len();
                    let candidate = self.operator();
                    if self.operator_precedence(candidate) < minimum_precedence {
                        self.compiler.ast_nodes.truncate(checkpoint);
                        self.compiler.spans.truncate(checkpoint);
                        self.tokens.set_pos(saved);
                        break;
                    }
                    candidate
                } else {
                    self.operator()
                };
                let missing_space_after_op = !self.has_expression_space();
                self.skip_soft_trivia();

                if missing_space_before_op {
                    self.error_on_node("missing space before operator", op);
                }

                if missing_space_after_op {
                    self.error_on_node("missing space after operator", op);
                }

                let op_prec = self.operator_precedence(op);

                if op_prec == ASSIGNMENT_PRECEDENCE && !allow_assignment {
                    self.error_on_node("assignment found in expression", op);
                }

                let rhs = if self.is_simple_expression() {
                    let context = if self.is_keyword(b"not") {
                        BarewordContext::Call
                    } else {
                        BarewordContext::String
                    };
                    self.simple_expression(context)
                } else {
                    self.error("incomplete math expression")
                };

                while op_prec <= last_prec {
                    let Some((op, rhs)) = expr_stack.pop() else {
                        break;
                    };

                    last_prec = self.operator_precedence(op);

                    if last_prec < op_prec {
                        expr_stack.push((op, rhs));
                        break;
                    }

                    let lhs = expr_stack.last_mut().map_or(&mut leftmost, |l| &mut l.1);

                    let (span_start, span_end) = self.spanning(*lhs, rhs);
                    *lhs = self.create_node(
                        AstNode::BinaryOp { lhs: *lhs, op, rhs },
                        span_start,
                        span_end,
                    );
                }

                expr_stack.push((op, rhs));

                last_prec = op_prec;
            } else {
                break;
            }
        }

        while let Some((op, rhs)) = expr_stack.pop() {
            let lhs = expr_stack.last_mut().map_or(&mut leftmost, |l| &mut l.1);

            let (span_start, span_end) = self.spanning(*lhs, rhs);

            *lhs = self.create_node(
                AstNode::BinaryOp { lhs: *lhs, op, rhs },
                span_start,
                span_end,
            );
        }

        AssignmentOrExpression::Expression(leftmost)
    }

    fn range_expression(&mut self, start: Option<NodeId>, span_start: usize) -> NodeId {
        self.tokens.advance(); // ..
        let inclusive =
            if self.tokens.peek_token() == Token::LessThan && !self.is_horizontal_space() {
                self.tokens.advance();
                false
            } else if self.tokens.peek_token() == Token::Equals && !self.is_horizontal_space() {
                self.tokens.advance();
                true
            } else {
                true
            };
        let rhs = if !self.is_horizontal_space() && self.is_simple_expression() {
            Some(self.simple_expression(BarewordContext::String))
        } else {
            None
        };
        let span_end = rhs.map_or(self.position(), |node| self.get_span_end(node));
        let (next, end, inclusive) = match rhs.map(|node| *self.compiler.get_node(node)) {
            Some(AstNode::Range { lhs, rhs }) => {
                if !inclusive {
                    self.error_on_node("only the final range separator can be exclusive", lhs);
                }
                (Some(lhs), Some(rhs), inclusive)
            }
            Some(AstNode::RangeBounds {
                start: next,
                next: extra,
                end,
                inclusive: inner,
            }) => {
                if let Some(rhs) = rhs {
                    if !inclusive {
                        self.error_on_node("only the final range separator can be exclusive", rhs);
                    }
                    if extra.is_some() {
                        self.error_on_node("too many range bounds", rhs);
                    }
                }
                (next, end, inner)
            }
            _ => (None, rhs, inclusive),
        };
        if start.is_none() && end.is_none() {
            return self.error("range requires a bound");
        }
        if let (Some(lhs), None, Some(rhs), true) = (start, next, end, inclusive) {
            self.create_node(AstNode::Range { lhs, rhs }, span_start, span_end)
        } else {
            self.create_node(
                AstNode::RangeBounds {
                    start,
                    next,
                    end,
                    inclusive,
                },
                span_start,
                span_end,
            )
        }
    }

    pub fn simple_expression(&mut self, bareword_context: BarewordContext) -> NodeId {
        let _span = span!();

        // skip comments and newlines
        while self.is_comment() || self.is_newline() {
            self.tokens.advance()
        }

        let span_start = self.position();

        let (token, span) = self.tokens.peek();

        if (matches!(bareword_context, BarewordContext::Call) || self.row_mode)
            && self.is_keyword(b"not")
        {
            self.tokens.advance();
            let operand = self.math_expression_from(false, 60).get_node_id();
            return self.create_node(
                AstNode::Not(operand),
                span_start,
                self.get_span_end(operand),
            );
        }

        let mut expr = match token {
            Token::LCurly => self.record_or_closure(),
            Token::Caret | Token::Percent => self.call(false),
            Token::LParen => {
                self.tokens.advance();
                let row_mode = self.row_mode;
                self.row_mode = false;
                if self.tokens.peek_token() == Token::RParen {
                    let end = self.tokens.peek_span().end;
                    self.tokens.advance();
                    self.row_mode = row_mode;
                    let node = self.create_node(AstNode::Null, span_start, end);
                    if row_mode {
                        self.compiler.row_subexpressions.insert(node);
                    }
                    node
                } else {
                    let nodes = self.statement_sequence(BlockContext::Parentheses);
                    self.rparen();
                    self.row_mode = row_mode;
                    if nodes.len() == 1 {
                        if row_mode {
                            self.compiler.row_subexpressions.insert(nodes[0]);
                        }
                        nodes[0]
                    } else {
                        self.compiler.blocks.push(Block::new(nodes));
                        {
                            let end = self.position();
                            self.create_node(
                                AstNode::Block(BlockId::new(self.compiler.blocks.len() - 1)),
                                span_start,
                                end,
                            )
                        }
                    }
                }
            }
            Token::StrInterpLParen => {
                self.tokens.advance();
                // handle for empty string interpolation, e.g. `$()`
                if self.tokens.peek_token() == Token::StrInterpRParen {
                    self.tokens.advance();
                    // replace it with empty string.
                    self.create_node(AstNode::String, span.start, span.start)
                } else {
                    let nodes = self.statement_sequence(BlockContext::Interpolation);
                    let output = if nodes.len() == 1 {
                        nodes[0]
                    } else {
                        self.compiler.blocks.push(Block::new(nodes));
                        let end = self.position();
                        self.create_node(
                            AstNode::Block(BlockId::new(self.compiler.blocks.len() - 1)),
                            span_start,
                            end,
                        )
                    };
                    self.string_interp_rparen();
                    output
                }
            }
            Token::DotDot
                if matches!(bareword_context, BarewordContext::Call)
                    && self.tokens.peek_ahead(1).is_some_and(|(next, s)| {
                        next == Token::ForwardSlash && s.start == span.end
                    }) =>
            {
                self.call(false)
            }
            Token::DotDot => self.range_expression(None, span_start),
            Token::LSquare => self.list_or_table(),
            Token::BinaryPrefix => self.binary_literal(),
            Token::Int => self.number_literal(AstNode::Int, span),
            Token::Float => self.number_literal(AstNode::Float, span),
            Token::Datetime => self.advance_node(AstNode::Datetime, span),
            Token::Dash => {
                self.tokens.advance();
                let (next, number) = self.tokens.peek();
                let quantity = self.quantity_kind(number.start, number.end);
                if number.start == span.end && next == Token::Bareword && quantity.is_some() {
                    self.advance_node(quantity.unwrap(), Span::new(span.start, number.end))
                } else if number.start == span.end && matches!(next, Token::Int | Token::Float) {
                    self.number_literal(
                        if next == Token::Int {
                            AstNode::Int
                        } else {
                            AstNode::Float
                        },
                        Span::new(span.start, number.end),
                    )
                } else {
                    let mut end = span.end;
                    while self.has_tokens()
                        && self.tokens.peek_span().start == end
                        && matches!(
                            self.tokens.peek_token(),
                            Token::Bareword | Token::Dash | Token::Int | Token::QuestionMark
                        )
                    {
                        end = self.tokens.peek_span().end;
                        self.tokens.advance();
                    }
                    if end == span.end {
                        self.error("expected a value after minus")
                    } else {
                        self.create_node(AstNode::String, span.start, end)
                    }
                }
            }
            Token::DoubleQuotedString => self.advance_node(AstNode::String, span),
            Token::SingleQuotedString => self.advance_node(AstNode::String, span),
            Token::RawString => self.advance_node(AstNode::RawString, span),
            Token::BacktickBareword => self.advance_node(AstNode::String, span),
            Token::Dollar
                if self.tokens.peek_ahead(1).is_some_and(|(token, next)| {
                    (token == Token::Dot
                        || token == Token::Float
                            && self
                                .compiler
                                .get_span_contents_manual(next.start, next.end)
                                .starts_with(b"."))
                        && next.start == span.end
                }) =>
            {
                self.tokens.advance();
                self.tokens.advance();
                let mut end = self
                    .tokens
                    .previous()
                    .map_or(span.end, |(_, span)| span.end);
                while self.has_tokens()
                    && self.tokens.peek_span().start == end
                    && !matches!(
                        self.tokens.peek_token(),
                        Token::Newline
                            | Token::Comment
                            | Token::Semicolon
                            | Token::Comma
                            | Token::RParen
                            | Token::RCurly
                            | Token::RSquare
                            | Token::Pipe
                            | Token::StrInterpRParen
                    )
                {
                    end = self.tokens.peek_span().end;
                    self.tokens.advance();
                }
                self.create_node(AstNode::CellPath, span_start, end)
            }
            Token::Dollar => self.variable(),
            Token::DqStringInterpStart => self.string_interp(Token::DqStrInterpEnd),
            Token::SqStringInterpStart => self.string_interp(Token::SqStrInterpEnd),
            Token::Bareword if self.quantity_kind(span.start, span.end).is_some() => {
                self.advance_node(self.quantity_kind(span.start, span.end).unwrap(), span)
            }
            Token::Dot | Token::ForwardSlash
                if matches!(bareword_context, BarewordContext::Call)
                    && self.tokens.peek_ahead(1).is_some_and(|(next, s)| {
                        s.start == span.end && next == Token::ForwardSlash
                    }) =>
            {
                self.call(false)
            }
            Token::ForwardSlash if matches!(bareword_context, BarewordContext::Call) => {
                self.call(false)
            }
            Token::Bareword => match self.compiler.get_span_contents_manual(span.start, span.end) {
                b"true" if self.literal_keyword_boundary(span.end) => {
                    self.advance_node(AstNode::True, span)
                }
                b"false" if self.literal_keyword_boundary(span.end) => {
                    self.advance_node(AstNode::False, span)
                }
                b"null" if self.literal_keyword_boundary(span.end) => {
                    self.advance_node(AstNode::Null, span)
                }
                _ => match bareword_context {
                    BarewordContext::String => {
                        let node_id = self.identifier();
                        self.compiler.ast_nodes[node_id.get()] = AstNode::String;
                        node_id
                    }
                    BarewordContext::Call => self.call(false),
                },
            },
            _ => self.error("incomplete expression"),
        };

        loop {
            if self.is_horizontal_space() {
                return expr;
            } else if self.is_question_mark()
                && matches!(self.compiler.get_node(expr), AstNode::MemberAccess { .. })
            {
                let end = self.tokens.peek_span().end;
                self.tokens.advance();
                if let AstNode::MemberAccess { field, .. } = *self.compiler.get_node(expr) {
                    self.compiler.optional_fields.insert(field);
                    self.compiler.spans[expr.get()].end = end;
                }
            } else if self.is_dotdot() {
                expr = self.range_expression(Some(expr), span_start);
            } else if self.tokens.peek_token() == Token::Float
                && self
                    .compiler
                    .get_span_contents_manual(
                        self.tokens.peek_span().start,
                        self.tokens.peek_span().end,
                    )
                    .starts_with(b".")
            {
                // The lexer also recognizes `.0` as a float. Adjacent to a
                // completed value it denotes a numeric cell-path member.
                let span = self.tokens.peek_span();
                self.tokens.advance();
                let field = self.create_node(AstNode::Int, span.start + 1, span.end);
                expr = self.create_node(
                    AstNode::MemberAccess {
                        target: expr,
                        field,
                    },
                    span_start,
                    span.end,
                );
            } else if self.is_dot() {
                // Member access
                let dot_end = self.tokens.peek_span().end;
                self.tokens.advance();

                if self.is_horizontal_space() {
                    if self.editing {
                        let field = self.create_node(AstNode::Garbage, dot_end, dot_end);
                        self.error_on_node("missing path name", field);
                        expr = self.create_node(
                            AstNode::MemberAccess {
                                target: expr,
                                field,
                            },
                            span_start,
                            dot_end,
                        );
                        return expr;
                    } else {
                        self.error("missing path name");
                        return expr;
                    }
                }

                let name = match self.tokens.peek() {
                    (Token::Int, span) => self.advance_node(AstNode::Int, span),
                    (Token::DoubleQuotedString | Token::SingleQuotedString, span) => {
                        self.advance_node(AstNode::String, span)
                    }
                    (
                        Token::Eof
                        | Token::RParen
                        | Token::RCurly
                        | Token::RSquare
                        | Token::Semicolon
                        | Token::Newline
                        | Token::StrInterpRParen,
                        span,
                    ) if self.editing => {
                        let missing = self.create_node(AstNode::Garbage, span.start, span.start);
                        self.error_on_node("missing path name", missing);
                        missing
                    }
                    _ => self.identifier_allow_dash(),
                };

                let field_or_call = if self.is_lparen() && !self.is_horizontal_space() {
                    self.variable()
                } else {
                    name
                };
                let span_end = self.get_span_end(field_or_call);

                match self.compiler.get_node_mut(field_or_call) {
                    AstNode::Garbage if self.editing => {
                        expr = self.create_node(
                            AstNode::MemberAccess {
                                target: expr,
                                field: field_or_call,
                            },
                            span_start,
                            span_end,
                        );
                    }
                    AstNode::Variable | AstNode::Name | AstNode::String | AstNode::Int => {
                        expr = self.create_node(
                            AstNode::MemberAccess {
                                target: expr,
                                field: field_or_call,
                            },
                            span_start,
                            span_end,
                        );
                    }
                    _ => {
                        self.error("expected field");
                    }
                }
            } else {
                return expr;
            }
        }
    }

    pub fn advance_node(&mut self, node: AstNode, span: Span) -> NodeId {
        self.tokens.advance();
        self.create_node(node, span.start, span.end)
    }

    fn quantity_kind(&self, start: usize, end: usize) -> Option<AstNode> {
        let source =
            std::str::from_utf8(self.compiler.get_span_contents_manual(start, end)).ok()?;
        let (suffix, unit) = crate::ir_generator::literal::quantity_unit(source)?;
        // A shell word ending in a unit remains a word unless its prefix is a number.
        source[..suffix].replace('_', "").parse::<f64>().ok()?;
        Some(if matches!(unit, nu_protocol::Unit::Filesize(_)) {
            AstNode::Filesize
        } else {
            AstNode::Duration
        })
    }

    fn number_literal(&mut self, kind: AstNode, span: Span) -> NodeId {
        self.tokens.advance();
        let (token, unit) = self.tokens.peek();
        if token == Token::Bareword && unit.start == span.end {
            let name = self.compiler.get_span_contents_manual(span.start, unit.end);
            if let Ok(name) = std::str::from_utf8(name)
                && let Some((_, unit_kind)) = crate::ir_generator::literal::quantity_unit(name)
            {
                self.tokens.advance();
                return self.create_node(
                    if matches!(unit_kind, nu_protocol::Unit::Filesize(_)) {
                        AstNode::Filesize
                    } else {
                        AstNode::Duration
                    },
                    span.start,
                    unit.end,
                );
            }
        }
        self.create_node(kind, span.start, span.end)
    }

    fn binary_literal(&mut self) -> NodeId {
        let start = self.tokens.peek_span().start;
        self.tokens.advance();
        while self.has_tokens() && !self.is_rsquare() {
            self.tokens.advance();
        }
        let end = self.tokens.peek_span().end;
        self.rsquare();
        self.create_node(AstNode::Binary, start, end)
    }

    pub fn string_interp(&mut self, end_token: Token) -> NodeId {
        let mut parts = vec![];
        let mut chunks = vec![];
        let start = self.position();
        self.tokens.advance();
        while self.has_tokens() {
            let (token, span) = self.tokens.peek();
            match token {
                Token::StrInterpChunk => {
                    let chunk = self.create_node(AstNode::String, span.start, span.end);
                    parts.push(chunk);
                    chunks.push(chunk);
                    self.tokens.advance();
                }
                Token::StrInterpLParen => parts.push(self.expression()),
                other => {
                    if other == end_token {
                        self.tokens.advance();
                        break;
                    } else {
                        parts.push(self.error("unexpected token in string interpolation"));
                    }
                }
            }
        }
        self.compiler
            .string_interps
            .push(StringInterp::new(parts, chunks));
        let end = self.position();
        self.create_node(
            AstNode::StringInterp(StringInterpId::new(self.compiler.string_interps.len() - 1)),
            start,
            end,
        )
    }

    pub fn variable(&mut self) -> NodeId {
        if self.is_dollar() {
            let span_start = self.position();
            self.tokens.advance();

            if let (Token::Bareword, name_span) = self.tokens.peek() {
                self.tokens.advance();
                self.create_node(AstNode::Variable, span_start, name_span.end)
            } else {
                if self.editing {
                    let node = self.create_node(AstNode::Variable, span_start, span_start + 1);
                    self.error_on_node("variable name must be a bareword", node);
                    node
                } else {
                    self.error("variable name must be a bareword")
                }
            }
        } else {
            self.error("expected variable starting with '$'")
        }
    }

    pub fn variable_decl(&mut self) -> NodeId {
        let _span = span!();

        let span_start = self.position();

        if self.is_dollar() {
            self.tokens.advance();
        }

        if let (Token::Bareword, name_span) = self.tokens.peek() {
            self.tokens.advance();
            self.create_node(AstNode::Variable, span_start, name_span.end)
        } else {
            self.error("variable assignment name must be a bareword")
        }
    }

    fn call_name(&mut self) -> Vec<NodeId> {
        let mut parts = Vec::new();
        loop {
            let part = if self.is_name()
                || matches!(
                    self.tokens.peek_token(),
                    Token::Dot | Token::DotDot | Token::ForwardSlash
                ) {
                // Bare call words can later be either multiword command names
                // or positional values. Keep each shell word intact, including
                // path punctuation and numeric suffixes, until resolution.
                let word = self.argument();
                if matches!(
                    self.compiler.get_node(word),
                    AstNode::String | AstNode::Name
                ) {
                    self.compiler.ast_nodes[word.get()] = AstNode::Name;
                }
                word
            } else {
                self.identifier_allow_dash()
            };
            parts.push(part);
            if !self.has_tokens() || !self.is_name() || self.is_newline() {
                break;
            }
        }
        parts
    }

    fn literal_keyword_boundary(&self, end: usize) -> bool {
        !self.tokens.peek_ahead(1).is_some_and(|(token, span)| {
            span.start == end && matches!(token, Token::Dash | Token::ForwardSlash)
        })
    }

    // In nushell, a call can be external call or internal call
    // But during parsing stage, it's impossible to distinguish them
    // so we just parse them as a call, and let the resolver to decide which one it is.
    pub fn call(&mut self, as_alias: bool) -> NodeId {
        let _span = span!();
        let span_start = self.position();
        let force_builtin = self.tokens.peek_token() == Token::Percent;
        if force_builtin {
            self.tokens.advance();
        }
        let has_caret = if self.is_caret() {
            self.tokens.advance();
            true
        } else {
            false
        };
        let mut parts = if has_caret {
            // An external executable is one shell word, including a quoted name
            // or a path. Reuse argument parsing so completion can insert those
            // words without splitting the executable into separate arguments.
            let token = self.tokens.peek_token();
            let head = self.argument();
            if matches!(token, Token::Bareword | Token::Int | Token::Float)
                && matches!(
                    self.compiler.get_node(head),
                    AstNode::String
                        | AstNode::Name
                        | AstNode::Int
                        | AstNode::Float
                        | AstNode::True
                        | AstNode::False
                        | AstNode::Null
                )
            {
                self.compiler.ast_nodes[head.get()] = AstNode::Name;
            }
            vec![head]
        } else {
            self.call_name()
        };

        // Arguments.
        loop {
            self.skip_soft_trivia();
            if !self.has_tokens()
                || self.is_newline()
                || self.is_semicolon()
                || self.is_rcurly()
                || self.is_rsquare()
                || self.is_rparen()
                || self.is_pipelike()
                || self.is_redirection()
                || self.is_comment()
                || matches!(
                    self.tokens.peek_token(),
                    Token::StrInterpRParen | Token::DqStrInterpEnd | Token::SqStrInterpEnd
                )
            {
                break;
            }
            parts.push(self.argument());
        }

        let span_end = self.position();

        self.compiler
            .calls
            .push(Call::new(parts, has_caret, as_alias));
        if let Some(call) = self.compiler.calls.last_mut() {
            call.force_builtin = force_builtin;
        }
        self.create_node(
            AstNode::Call(CallId::new(self.compiler.calls.len() - 1)),
            span_start,
            span_end,
        )
    }

    pub fn is_caret(&self) -> bool {
        self.tokens.peek_token() == Token::Caret
    }

    fn argument(&mut self) -> NodeId {
        match self.tokens.peek_token() {
            Token::DotDotDot => self.spread(),
            Token::DashDash => self.flag_long(),
            Token::Dash => {
                let end = self.tokens.peek_span().end;
                if self.tokens.peek_ahead(1).is_some_and(|(token, span)| {
                    span.start == end && matches!(token, Token::Int | Token::Float)
                }) {
                    self.simple_expression(BarewordContext::String)
                } else {
                    self.short_flag()
                }
            }
            // A bare filename or glob is one string argument, even when the
            // lexer splits its punctuation into separate tokens.
            Token::Bareword
            | Token::ForwardSlash
            | Token::ForwardSlashForwardSlash
            | Token::Dot
            | Token::DotDot
            | Token::Asterisk
            | Token::AsteriskAsterisk
            | Token::QuestionMark => {
                let saved = self.tokens.pos();
                let start = self.tokens.peek_span().start;
                let mut end = self.tokens.peek_span().end;
                let first = self.tokens.peek_token();
                let first_end = end;
                self.tokens.advance();
                while self.tokens.peek_token() != Token::Eof
                    && self.tokens.peek_span().start == end
                    && !matches!(
                        self.tokens.peek_token(),
                        Token::Newline
                            | Token::Semicolon
                            | Token::RParen
                            | Token::RCurly
                            | Token::RSquare
                            | Token::Pipe
                            | Token::ErrGreaterThanPipe
                            | Token::OutErrGreaterThanPipe
                            | Token::LParen
                            | Token::LCurly
                            | Token::LSquare
                            | Token::StrInterpLParen
                            | Token::StrInterpRParen
                            | Token::DqStrInterpEnd
                            | Token::SqStrInterpEnd
                            | Token::Comment
                            | Token::OutGreaterThan
                            | Token::OutGreaterGreaterThan
                            | Token::ErrGreaterThan
                            | Token::ErrGreaterGreaterThan
                            | Token::OutErrGreaterThan
                            | Token::OutErrGreaterGreaterThan
                    )
                {
                    end = self.tokens.peek_span().end;
                    self.tokens.advance();
                }
                if end == first_end && first == Token::Bareword {
                    self.tokens.set_pos(saved);
                    self.simple_expression(BarewordContext::String)
                } else {
                    self.create_node(AstNode::String, start, end)
                }
            }
            _ if self.is_bare_string_word() => self.bare_string_word(false),
            _ => self.simple_expression(BarewordContext::String),
        }
    }

    fn is_bare_string_word(&self) -> bool {
        match self.tokens.peek_token() {
            Token::Bareword
            | Token::ForwardSlash
            | Token::ForwardSlashForwardSlash
            | Token::Dot
            | Token::Asterisk
            | Token::AsteriskAsterisk
            | Token::QuestionMark
            | Token::Equals
            | Token::EqualsEquals
            | Token::ExclamationEquals
            | Token::EqualsTilde
            | Token::ExclamationTilde
            | Token::Plus
            | Token::PlusEquals
            | Token::PlusPlus
            | Token::PlusPlusEquals
            | Token::DashEquals
            | Token::AsteriskEquals
            | Token::ForwardSlashEquals
            | Token::LessThan
            | Token::LessThanEqual
            | Token::GreaterThan
            | Token::GreaterThanEqual
            | Token::Exclamation
            | Token::DashDash => true,
            Token::Dash => {
                let end = self.tokens.peek_span().end;
                !self.tokens.peek_ahead(1).is_some_and(|(token, span)| {
                    span.start == end
                        && (matches!(token, Token::Int | Token::Float)
                            || token == Token::Bareword
                                && self.quantity_kind(span.start, span.end).is_some())
                })
            }
            _ => false,
        }
    }

    /// Records and lists contain shell words, not command flags or arithmetic.
    /// Keep adjacent punctuation in one string while preserving delimiters and
    /// the special true/false/null values in value position.
    fn bare_string_word(&mut self, key: bool) -> NodeId {
        let first = self.tokens.peek();
        let saved = self.tokens.pos();
        let start = first.1.start;
        let mut end = first.1.end;
        self.tokens.advance();
        while self.tokens.peek_token() != Token::Eof
            && self.tokens.peek_span().start == end
            && !matches!(
                self.tokens.peek_token(),
                Token::Newline
                    | Token::Comment
                    | Token::Semicolon
                    | Token::Comma
                    | Token::LParen
                    | Token::RParen
                    | Token::LCurly
                    | Token::RCurly
                    | Token::LSquare
                    | Token::RSquare
                    | Token::Pipe
                    | Token::ErrGreaterThanPipe
                    | Token::OutErrGreaterThanPipe
                    | Token::StrInterpLParen
                    | Token::StrInterpRParen
                    | Token::DqStrInterpEnd
                    | Token::SqStrInterpEnd
            )
            && !(key && self.tokens.peek_token() == Token::Colon)
        {
            end = self.tokens.peek_span().end;
            self.tokens.advance();
        }
        if !key && self.tokens.peek_token() == Token::LParen && self.tokens.peek_span().start == end
        {
            let first = self.create_node(AstNode::String, start, end);
            self.bareword_interpolation(first, start)
        } else if !key && first.0 == Token::Bareword && end == first.1.end {
            self.tokens.set_pos(saved);
            self.simple_expression(BarewordContext::String)
        } else {
            self.create_node(AstNode::String, start, end)
        }
    }

    /// Unquoted words can interpolate adjacent parenthesized expressions in
    /// collection values, e.g. `[prefix(1)suffix]`.
    fn bareword_interpolation(&mut self, first: NodeId, start: usize) -> NodeId {
        let mut parts = vec![first];
        let mut chunks = vec![first];
        let mut end = self.get_span_end(first);
        loop {
            if self.tokens.peek_token() == Token::LParen && self.tokens.peek_span().start == end {
                let open = self.tokens.peek_span();
                self.tokens.advance();
                let nodes = self.statement_sequence(BlockContext::Parentheses);
                end = self.tokens.peek_span().end;
                self.rparen();
                let part = if nodes.len() == 1 {
                    nodes[0]
                } else {
                    self.compiler.blocks.push(Block::new(nodes));
                    self.create_node(
                        AstNode::Block(BlockId::new(self.compiler.blocks.len() - 1)),
                        open.start,
                        end,
                    )
                };
                parts.push(part);
            } else if self.has_tokens()
                && self.tokens.peek_span().start == end
                && self.is_bare_string_word()
            {
                let chunk_start = end;
                while self.has_tokens()
                    && self.tokens.peek_span().start == end
                    && !matches!(
                        self.tokens.peek_token(),
                        Token::Newline
                            | Token::Comment
                            | Token::Comma
                            | Token::Semicolon
                            | Token::LParen
                            | Token::RParen
                            | Token::LCurly
                            | Token::RCurly
                            | Token::LSquare
                            | Token::RSquare
                            | Token::Pipe
                    )
                {
                    end = self.tokens.peek_span().end;
                    self.tokens.advance();
                }
                let chunk = self.create_node(AstNode::String, chunk_start, end);
                parts.push(chunk);
                chunks.push(chunk);
            } else {
                break;
            }
        }
        self.compiler
            .string_interps
            .push(StringInterp::new(parts, chunks));
        self.create_node(
            AstNode::StringInterp(StringInterpId::new(self.compiler.string_interps.len() - 1)),
            start,
            end,
        )
    }

    fn spread(&mut self) -> NodeId {
        let span_start = self.position();
        self.tokens.advance();
        let expression = self.simple_expression(BarewordContext::String);
        let span_end = self.compiler.get_span(expression).end;
        self.create_node(AstNode::Spread(expression), span_start, span_end)
    }

    fn flag_long(&mut self) -> NodeId {
        let span_start = self.position();
        if !self.is_dashdash() {
            return self.error("Expect dashdash(--)");
        }
        self.tokens.advance();
        let flag_name = self.flag_name();
        let span_end = self.compiler.get_span(flag_name).end;
        let result = self.create_node(AstNode::FlagLong(flag_name), span_start, span_end);

        // may skip additional `=`
        if self.is_equals() {
            self.tokens.advance();
            if self.editing {
                let value = if self.has_tokens()
                    && !self.is_newline()
                    && !self.is_semicolon()
                    && !self.is_rparen()
                    && !self.is_rcurly()
                    && !self.is_rsquare()
                    && !self.is_pipelike()
                    && !self.is_redirection()
                    && !self.is_comment()
                {
                    self.argument()
                } else {
                    let end = self.position();
                    let missing = self.create_node(AstNode::Garbage, end, end);
                    self.error_on_node("missing flag value", missing);
                    missing
                };
                let end = self.get_span_end(value);
                return self.create_node(
                    AstNode::NamedValue {
                        name: result,
                        value,
                    },
                    span_start,
                    end,
                );
            }
        }
        result
    }

    fn short_flag(&mut self) -> NodeId {
        let span_start = self.position();
        if !self.is_dash() {
            return self.error("Expect dash(-)");
        }
        self.tokens.advance();
        let flag_name = if self.is_question_mark() {
            let span = self.tokens.peek_span();
            self.advance_node(AstNode::Name, span)
        } else {
            self.identifier()
        };
        let span_end = self.compiler.get_span(flag_name).end;
        let result = if self.compiler.get_span_contents(flag_name).len() > 1 {
            self.create_node(AstNode::FlagShortGroup(flag_name), span_start, span_end)
        } else {
            self.create_node(AstNode::FlagShort(flag_name), span_start, span_end)
        };

        // may skip additional `=`
        if self.is_equals() {
            self.tokens.advance();
            if self.editing {
                let value = if self.has_tokens()
                    && !self.is_newline()
                    && !self.is_semicolon()
                    && !self.is_rparen()
                    && !self.is_rcurly()
                    && !self.is_rsquare()
                    && !self.is_pipelike()
                    && !self.is_redirection()
                    && !self.is_comment()
                {
                    self.argument()
                } else {
                    let end = self.position();
                    let missing = self.create_node(AstNode::Garbage, end, end);
                    self.error_on_node("missing flag value", missing);
                    missing
                };
                let end = self.get_span_end(value);
                return self.create_node(
                    AstNode::NamedValue {
                        name: result,
                        value,
                    },
                    span_start,
                    end,
                );
            }
        }
        result
    }

    pub fn list_or_table(&mut self) -> NodeId {
        let _span = span!();
        let span_start = self.position();
        let mut is_table = false;
        let mut items = vec![];

        self.lsquare();
        let mut span_end = self.position();

        loop {
            if self.is_rsquare() {
                span_end = self.position();
                self.tokens.advance();
                break;
            } else if self.is_comma() || self.is_newline() || self.is_comment() {
                // TODO: should we disallow `[,,,]`?
                self.tokens.advance();
            } else if self.is_semicolon() {
                if items.len() != 1 {
                    if self.editing {
                        let span = self.tokens.peek_span();
                        let node = self.create_node(AstNode::Garbage, span.start, span.end);
                        self.error_on_node(
                            "semicolon to create table should immediately follow headers",
                            node,
                        );
                    } else {
                        self.error("semicolon to create table should immediately follow headers");
                    }
                } else if !matches!(self.compiler.get_node(items[0]), AstNode::List(_)) {
                    self.error_on_node("tables require a list for their headers", items[0])
                }
                self.tokens.advance();
                is_table = true;
            } else if self.is_dotdotdot() {
                items.push(self.spread());
            } else if self.is_bare_string_word() {
                items.push(self.bare_string_word(false));
            } else if self.is_simple_expression() {
                items.push(self.simple_expression(BarewordContext::String));
            } else {
                items.push(self.error("expected list item"));
                if self.is_eof() {
                    // prevent forever looping if there is no token to put the error on
                    break;
                }
            }
        }

        if self.editing && self.is_eof() {
            span_end = self.position();
        }
        if self.editing
            && is_table
            && !items
                .first()
                .is_some_and(|&id| matches!(self.compiler.get_node(id), AstNode::List(_)))
        {
            is_table = false;
        }
        if is_table {
            let header = items.remove(0);
            let header_len = self.compiler.get_list(header).items.len();
            let mut cols = vec![vec![]; header_len];

            // make items to be column oriented.
            for row in items {
                if !matches!(self.compiler.get_node(row), AstNode::List(_)) {
                    self.error_on_node("tables require a list for each row", row)
                } else {
                    let row_items = &self.compiler.get_list(row).items;
                    if row_items.len() != header_len {
                        self.error_on_node(
                            "table row must have the same number of items as the header",
                            row,
                        )
                    } else {
                        for (indx, col) in row_items.iter().enumerate() {
                            cols[indx].push(*col)
                        }
                    }
                }
            }

            self.compiler.tables.push(Table::new(header, cols));
            self.create_node(
                AstNode::Table(TableId::new(self.compiler.tables.len() - 1)),
                span_start,
                span_end,
            )
        } else {
            self.compiler.lists.push(List::new(items));
            self.create_node(
                AstNode::List(ListId::new(self.compiler.lists.len() - 1)),
                span_start,
                span_end,
            )
        }
    }

    pub fn record_or_closure(&mut self) -> NodeId {
        let _span = span!();
        let span_start = self.position();
        let mut span_end = self.position(); // TODO: make sure we only initialize it expectedly

        let mut is_closure = false;
        let mut first_pass = true;
        // For the record
        let mut items = vec![];

        self.lcurly();
        self.skip_trivia();

        // The lexer groups an empty parameter list into one || token.
        if self.tokens.peek_token() == Token::PipePipe {
            let pipes = self.tokens.peek_span();
            self.tokens.advance();
            self.compiler.params.push(Params { nodes: vec![] });
            let params = self.create_node(
                AstNode::Params(ParamsId::new(self.compiler.params.len() - 1)),
                pipes.start,
                pipes.end,
            );
            let block = self.block(BlockContext::Closure);
            self.rcurly();
            let end = self.position();
            return self.create_node(
                AstNode::Closure {
                    params: Some(params),
                    block,
                },
                span_start,
                end,
            );
        }

        // Explicit closure case
        if self.is_pipe() {
            let params = Some(self.signature_params(ParamsContext::Pipes));
            let block = self.block(BlockContext::Closure);
            self.rcurly();
            span_end = self.position();

            return self.create_node(AstNode::Closure { params, block }, span_start, span_end);
        }

        let rollback_point = self.get_rollback_point();
        loop {
            self.skip_trivia();
            if self.is_rcurly() {
                self.rcurly();
                span_end = self.position();
                break;
            }
            let key = if self.is_bare_string_word() {
                self.bare_string_word(true)
            } else {
                self.simple_expression(BarewordContext::String)
            };
            self.skip_trivia();
            if first_pass && !self.is_colon() {
                is_closure = true;
                break;
            }
            self.colon();
            self.skip_trivia();
            let val = if self.is_bare_string_word() {
                self.bare_string_word(false)
            } else {
                self.simple_expression(BarewordContext::String)
            };
            items.push((key, val));
            first_pass = false;

            if self.is_comma() {
                self.comma()
            }
            if self.is_eof() {
                // abort when appropriate
                break;
            }
        }

        if is_closure {
            self.apply_rollback(rollback_point);
            let block = self.block(BlockContext::Closure);
            self.rcurly();

            span_end = self.position();

            self.create_node(
                AstNode::Closure {
                    params: None,
                    block,
                },
                span_start,
                span_end,
            )
        } else {
            if self.editing && self.is_eof() {
                span_end = self.position();
            }
            self.compiler.records.push(Record::new(items));
            self.create_node(
                AstNode::Record(RecordId::new(self.compiler.records.len() - 1)),
                span_start,
                span_end,
            )
        }
    }

    pub fn operator(&mut self) -> NodeId {
        if let Some((operator, count, span)) = self.word_operator() {
            for _ in 0..count {
                self.tokens.advance();
            }
            return self.create_node(operator, span.start, span.end);
        }
        let (token, span) = self.tokens.peek();

        match token {
            Token::Plus => self.advance_node(AstNode::Plus, span),
            Token::PlusPlus => self.advance_node(AstNode::Append, span),
            Token::Dash => self.advance_node(AstNode::Minus, span),
            Token::Asterisk => self.advance_node(AstNode::Multiply, span),
            Token::ForwardSlash => self.advance_node(AstNode::Divide, span),
            Token::ForwardSlashForwardSlash => self.advance_node(AstNode::FloorDiv, span),
            Token::LessThan => self.advance_node(AstNode::LessThan, span),
            Token::LessThanEqual => self.advance_node(AstNode::LessThanOrEqual, span),
            Token::GreaterThan => self.advance_node(AstNode::GreaterThan, span),
            Token::GreaterThanEqual => self.advance_node(AstNode::GreaterThanOrEqual, span),
            Token::EqualsEquals => self.advance_node(AstNode::Equal, span),
            Token::ExclamationEquals => self.advance_node(AstNode::NotEqual, span),
            Token::EqualsTilde => self.advance_node(AstNode::RegexMatch, span),
            Token::ExclamationTilde => self.advance_node(AstNode::NotRegexMatch, span),
            Token::AsteriskAsterisk => self.advance_node(AstNode::Pow, span),
            Token::Equals => self.advance_node(AstNode::Assignment, span),
            Token::PlusEquals => self.advance_node(AstNode::AddAssignment, span),
            Token::DashEquals => self.advance_node(AstNode::SubtractAssignment, span),
            Token::AsteriskEquals => self.advance_node(AstNode::MultiplyAssignment, span),
            Token::ForwardSlashEquals => self.advance_node(AstNode::DivideAssignment, span),
            Token::PlusPlusEquals => self.advance_node(AstNode::AppendAssignment, span),
            Token::Bareword => match self.compiler.get_span_contents_manual(span.start, span.end) {
                b"mod" => self.advance_node(AstNode::Modulo, span),
                b"in" => self.advance_node(AstNode::In, span),
                b"and" => self.advance_node(AstNode::And, span),
                b"xor" => self.advance_node(AstNode::Xor, span),
                b"or" => self.advance_node(AstNode::Or, span),
                op => self.error(format!(
                    "Unknown operator: '{}'",
                    String::from_utf8_lossy(op)
                )),
            },
            _ => self.error("expected: operator"),
        }
    }

    pub fn operator_precedence(&mut self, operator: NodeId) -> usize {
        self.compiler.get_node(operator).precedence()
    }

    pub fn spanning(&mut self, from: NodeId, to: NodeId) -> (usize, usize) {
        (
            self.compiler.spans[from.get()].start,
            self.compiler.spans[to.get()].end,
        )
    }

    pub fn command_name(&mut self) -> NodeId {
        match self.tokens.peek_token() {
            Token::DoubleQuotedString | Token::SingleQuotedString => self.string(),
            _ => self.identifier_allow_dash(),
        }
    }

    pub fn string(&mut self) -> NodeId {
        match self.tokens.peek() {
            (Token::DoubleQuotedString, span) => self.advance_node(AstNode::String, span),
            (Token::SingleQuotedString, span) => self.advance_node(AstNode::String, span),
            _ => self.error("expected: string"),
        }
    }

    pub fn identifier(&mut self) -> NodeId {
        match self.tokens.peek() {
            (Token::Bareword, span) => self.advance_node(AstNode::Name, span),
            (Token::Eof, span) if self.editing => {
                let missing = self.create_node(AstNode::Garbage, span.start, span.start);
                self.error_on_node("expected: name", missing);
                missing
            }
            _ => self.error("expected: name"),
        }
    }

    fn flag_name(&mut self) -> NodeId {
        self.identifier_allow_dash()
    }

    fn identifier_allow_dash(&mut self) -> NodeId {
        let span = self.tokens.peek_span();
        let (span_start, mut span_end) = (span.start, span.end);
        let (Token::Bareword, _) = self.tokens.peek() else {
            if self.editing {
                return self.identifier();
            }
            return self.error("expected: name");
        };
        while self.has_tokens()
            && matches!(
                self.tokens.peek_token(),
                Token::Bareword | Token::Dash | Token::DashDash | Token::Int
            )
        {
            span_end = self.tokens.peek_span().end;
            self.tokens.advance();
            let next_span = self.tokens.peek_span();
            if next_span.start > span_end {
                // horizontal whitespace.
                break;
            }
        }

        self.create_node(AstNode::Name, span_start, span_end)
    }

    pub fn has_tokens(&mut self) -> bool {
        self.tokens.peek_token() != Token::Eof
    }

    /// Lists in patterns have rest bindings, unlike ordinary value lists.
    fn match_pattern_expression(&mut self) -> NodeId {
        if self.tokens.peek_token() != Token::LSquare {
            return self.simple_expression(BarewordContext::String);
        }
        let start = self.tokens.peek_span().start;
        self.tokens.advance();
        let mut items = vec![];
        let mut has_rest = false;
        while self.has_tokens() && !self.is_rsquare() {
            if self.is_comma() || self.is_newline() || self.is_comment() {
                self.tokens.advance();
                continue;
            }
            let rest = self.is_dotdot()
                && self.tokens.peek_ahead(1).is_some_and(|(token, span)| {
                    span.start > self.tokens.peek_span().end
                        || matches!(
                            token,
                            Token::Dollar
                                | Token::RSquare
                                | Token::Comma
                                | Token::Newline
                                | Token::Comment
                        )
                });
            let item = if rest {
                let span = self.tokens.peek_span();
                self.tokens.advance();
                let variable = if self.is_dollar() && self.tokens.peek_span().start == span.end {
                    Some(self.variable())
                } else {
                    None
                };
                let end = variable.map_or(span.end, |node| self.get_span_end(node));
                let node = self.create_node(AstNode::RestPattern(variable), span.start, end);
                if has_rest {
                    self.error_on_node("Only one rest pattern is allowed per list", node);
                }
                has_rest = true;
                node
            } else if self.is_bare_string_word() {
                self.bare_string_word(false)
            } else {
                self.match_pattern_expression()
            };
            items.push(item);
        }
        let end = self.tokens.peek_span().end;
        self.rsquare();
        self.compiler.lists.push(List::new(items));
        self.create_node(
            AstNode::List(ListId::new(self.compiler.lists.len() - 1)),
            start,
            end,
        )
    }

    pub fn match_expression(&mut self) -> NodeId {
        let _span = span!();
        let span_start = self.position();
        let span_end;

        self.keyword(b"match");
        let target = self.simple_expression(BarewordContext::String);

        let mut match_arms = vec![];
        let mut guards = vec![];

        if !self.is_lcurly() {
            return self.error("expected left curly brace '{'");
        }

        self.lcurly();

        loop {
            self.skip_trivia();
            if self.is_rcurly() {
                span_end = self.position() + 1;
                self.rcurly();
                break;
            } else if self.is_simple_expression() {
                let pattern = self.match_pattern_expression();

                self.skip_trivia();
                let guard = if self.is_keyword(b"if") {
                    self.tokens.advance();
                    Some(self.expression())
                } else {
                    None
                };

                self.skip_trivia();
                if !self.is_thick_arrow() {
                    return self.error("expected thick arrow (=>) between match cases");
                }
                self.tokens.advance();

                let pattern_result = self.simple_expression(BarewordContext::String);
                // Braces in an arm execute inline; outside match they denote a closure.
                if let AstNode::Closure {
                    params: None,
                    block,
                } = *self.compiler.get_node(pattern_result)
                {
                    self.compiler.ast_nodes[pattern_result.get()] = *self.compiler.get_node(block);
                }

                if self.is_comma() {
                    self.tokens.advance();
                }

                match_arms.push((pattern, pattern_result));
                guards.push(guard);
            } else if self.is_newline() {
                self.tokens.advance();
            } else {
                return self.error("expected match arm in match");
            }
        }

        let mut matched = Match::new(target, match_arms);
        matched.guards = guards;
        self.compiler.matches.push(matched);
        self.create_node(
            AstNode::Match(MatchId::new(self.compiler.matches.len() - 1)),
            span_start,
            span_end,
        )
    }

    pub fn if_expression(&mut self) -> NodeId {
        let _span = span!();
        let span_start = self.position();
        let span_end;

        self.keyword(b"if");

        let condition = self.expression();
        self.skip_newlines();

        let then_block = self.block(BlockContext::Curlies);
        self.skip_newlines();

        let else_block = if self.is_keyword(b"else") {
            self.tokens.advance();
            self.skip_newlines();

            let block = if self.is_lcurly() {
                self.block(BlockContext::Curlies)
            } else {
                self.expression()
            };
            span_end = self.get_span_end(block);
            Some(block)
        } else {
            span_end = self.get_span_end(then_block);
            None
        };

        self.create_node(
            AstNode::If {
                condition,
                then_block,
                else_block,
            },
            span_start,
            span_end,
        )
    }

    pub fn try_expression(&mut self) -> NodeId {
        let _span = span!();
        let span_start = self.position();

        self.keyword(b"try");

        let try_block = self.block(BlockContext::Curlies);
        let mut span_end = self.get_span_end(try_block);
        self.skip_newlines();

        // catch
        let catch_block = if self.is_keyword(b"catch") {
            self.tokens.advance();
            self.skip_newlines();

            let explicit = self
                .tokens
                .peek_ahead(1)
                .is_some_and(|(token, _)| matches!(token, Token::Pipe | Token::PipePipe));
            let block = if explicit {
                self.record_or_closure()
            } else {
                self.block(BlockContext::Curlies)
            };
            span_end = self.get_span_end(block);
            Some(block)
        } else {
            None
        };

        // finally
        let finally_block = if self.is_keyword(b"finally") {
            self.tokens.advance();
            self.skip_newlines();

            let block = self.block(BlockContext::Curlies);
            span_end = self.get_span_end(block);
            Some(block)
        } else {
            None
        };

        self.create_node(
            AstNode::Try {
                try_block,
                catch_block,
                finally_block,
            },
            span_start,
            span_end,
        )
    }

    // directly ripped from `type_params` just changed delimiters
    // FIXME: simplify if appropriate
    pub fn signature_params(&mut self, params_context: ParamsContext) -> NodeId {
        let _span = span!();
        let span_start = self.position();
        let span_end;
        let param_list = {
            match params_context {
                ParamsContext::Pipes => self.pipe(),
                ParamsContext::Squares => self.lsquare(),
                ParamsContext::Angles => self.less_than(),
            }

            let mut output = vec![];

            while self.has_tokens() {
                match params_context {
                    ParamsContext::Pipes => {
                        if self.is_pipe() {
                            break;
                        }
                    }
                    ParamsContext::Squares => {
                        if self.is_rsquare() {
                            break;
                        }
                    }
                    ParamsContext::Angles => {
                        if self.is_greater_than() {
                            break;
                        }
                    }
                }

                if self.is_comma() || self.is_newline() || self.is_comment() {
                    self.tokens.advance();
                    continue;
                }

                let is_flag_param = self.is_dashdash();
                let mut is_switch_flag = is_flag_param;
                let is_rest_param = self.is_dotdotdot();
                let mut is_pos_param_optional = false;

                let (name, short_name) = if is_rest_param
                    && matches!(params_context, ParamsContext::Squares)
                {
                    // reset parameter
                    self.tokens.advance();
                    (self.identifier_allow_dash(), None)
                } else if is_flag_param && matches!(params_context, ParamsContext::Squares) {
                    // flag_parameter.
                    let start = self.position();
                    self.tokens.advance();
                    let flag = self.flag_name();
                    let result =
                        self.create_node(AstNode::FlagLong(flag), start, self.get_span_end(flag));
                    if self.is_lparen() {
                        self.tokens.advance();
                        let short = self.short_flag();
                        self.rparen();
                        (result, Some(short))
                    } else {
                        (result, None)
                    }
                } else {
                    // positional parameter
                    if self.is_dollar() {
                        self.tokens.advance();
                    }
                    let result = (self.identifier_allow_dash(), None);
                    if self.is_question_mark() {
                        self.tokens.advance();
                        is_pos_param_optional = true;
                    }
                    result
                };

                let (ty, custom_completion) = if self.is_colon() {
                    is_switch_flag = false;
                    // We have a type
                    self.colon();

                    let type_name = self.typename();
                    // We have custom completer
                    let custom_completion = if self.is_at() {
                        self.tokens.advance();
                        Some(self.command_name())
                    } else {
                        None
                    };
                    (Some(type_name), custom_completion)
                } else {
                    (None, None)
                };

                let default_val = if self.is_equals() {
                    // We have a default value.
                    self.equals();
                    is_switch_flag = false;
                    Some(self.simple_expression(BarewordContext::String))
                } else {
                    None
                };

                let name_span = self.compiler.spans[name.get()];
                let param_span_end = default_val.map_or_else(
                    || ty.map_or(name_span.end, |ty_node| self.get_span_end(ty_node)),
                    |default_val| self.get_span_end(default_val),
                );

                let param = if is_switch_flag {
                    self.create_node(
                        AstNode::SwitchFlagParam {
                            long: name,
                            short: short_name,
                        },
                        name_span.start,
                        param_span_end,
                    )
                } else if is_flag_param {
                    self.create_node(
                        AstNode::FlagParam {
                            long: name,
                            short: short_name,
                            ty,
                            custom_completion,
                            default: default_val,
                        },
                        name_span.start,
                        param_span_end,
                    )
                } else if is_rest_param {
                    self.create_node(
                        AstNode::RestParam {
                            name,
                            ty,
                            custom_completion,
                        },
                        name_span.start,
                        param_span_end,
                    )
                } else {
                    self.create_node(
                        AstNode::PosParam {
                            name,
                            ty,
                            custom_completion,
                            default: default_val,
                            is_optional: is_pos_param_optional,
                        },
                        name_span.start,
                        param_span_end,
                    )
                };

                // output.push(self.name());
                output.push(param);
            }

            span_end = self.position() + 1;

            match params_context {
                ParamsContext::Pipes => self.pipe(),
                ParamsContext::Squares => self.rsquare(),
                ParamsContext::Angles => self.greater_than(),
            }

            output
        };

        self.compiler.params.push(Params::new(param_list));
        self.create_node(
            AstNode::Params(ParamsId::new(self.compiler.params.len() - 1)),
            span_start,
            span_end,
        )
    }

    pub fn type_params(&mut self) -> NodeId {
        let _span = span!();
        let span_start = self.position();
        self.less_than();

        let mut param_list = vec![];

        while self.has_tokens() {
            if self.is_greater_than() {
                break;
            }

            if self.is_comma() || self.is_newline() || self.is_comment() {
                self.tokens.advance();
                continue;
            }

            param_list.push(self.identifier());
        }

        let span_end = self.position() + 1;
        self.greater_than();

        self.compiler.params.push(Params::new(param_list));
        self.create_node(
            AstNode::Params(ParamsId::new(self.compiler.params.len() - 1)),
            span_start,
            span_end,
        )
    }

    pub fn type_args(&mut self) -> NodeId {
        let _span = span!();
        let span_start = self.position();
        let span_end;
        let arg_list = {
            self.less_than();

            let mut output = vec![];

            while self.has_tokens() {
                if self.is_greater_than() {
                    break;
                }

                if self.is_comma() || self.is_newline() || self.is_comment() {
                    self.tokens.advance();
                    continue;
                }

                output.push(self.typename());
            }

            span_end = self.position() + 1;
            self.greater_than();

            output
        };

        self.compiler.type_args.push(TypeArgs::new(arg_list));
        self.create_node(
            AstNode::TypeArgs(TypeArgsId::new(self.compiler.type_args.len() - 1)),
            span_start,
            span_end,
        )
    }

    pub fn typename(&mut self) -> NodeId {
        let _span = span!();
        if let (Token::Bareword, span) = self.tokens.peek() {
            let name = self.identifier_allow_dash();
            let name_text = self.compiler.get_span_contents(name);

            if name_text == b"record" || name_text == b"table" {
                let is_record = name_text == b"record";
                let fields = if self.is_less_than() {
                    self.signature_params(ParamsContext::Angles)
                } else {
                    self.compiler.params.push(Params::new(vec![]));
                    self.create_node(
                        AstNode::Params(ParamsId::new(self.compiler.params.len() - 1)),
                        span.end,
                        span.end,
                    )
                };
                let optional = if self.is_question_mark() {
                    // We have an optional type
                    self.tokens.advance();
                    true
                } else {
                    false
                };
                let span_end = self.position();
                if is_record {
                    return self.create_node(
                        AstNode::RecordType { fields, optional },
                        span.start,
                        span_end,
                    );
                } else {
                    return self.create_node(
                        AstNode::TableType { fields, optional },
                        span.start,
                        span_end,
                    );
                }
            }

            let mut args = None;
            if self.is_less_than() {
                // We have generics
                args = Some(self.type_args());
            }

            let optional = if self.is_question_mark() {
                // We have an optional type
                self.tokens.advance();
                true
            } else {
                false
            };
            self.create_node(
                AstNode::Type {
                    name,
                    args,
                    optional,
                },
                span.start,
                span.end, // FIXME: this uses the end of the name as its end
            )
        } else {
            self.error("expect name")
        }
    }

    pub fn in_out_type(&mut self) -> NodeId {
        let _span = span!();
        let span_start = self.position();

        let in_ty = self.typename();
        self.skip_trivia();
        self.thin_arrow();
        self.skip_trivia();
        let out_ty = self.typename();

        let span_end = self.position();
        self.create_node(AstNode::InOutType(in_ty, out_ty), span_start, span_end)
    }

    pub fn in_out_types(&mut self) -> NodeId {
        let _span = span!();
        self.colon();
        self.skip_trivia();

        if self.is_lsquare() {
            let span_start = self.position();

            self.tokens.advance();

            let mut output = vec![];
            while self.has_tokens() {
                if self.is_rsquare() {
                    break;
                }

                if self.is_comma() || self.is_newline() || self.is_comment() {
                    self.tokens.advance();
                    continue;
                }

                output.push(self.in_out_type());
            }

            self.rsquare();
            let span_end = self.position();

            self.compiler.in_out_types.push(InOutTypes::new(output));
            self.create_node(
                AstNode::InOutTypes(InOutTypesId::new(self.compiler.in_out_types.len() - 1)),
                span_start,
                span_end,
            )
        } else {
            let ty = self.in_out_type();
            let span = self.compiler.get_span(ty);
            self.compiler.in_out_types.push(InOutTypes::new(vec![ty]));
            self.create_node(
                AstNode::InOutTypes(InOutTypesId::new(self.compiler.in_out_types.len() - 1)),
                span.start,
                span.end,
            )
        }
    }

    fn attribute(&mut self) -> NodeId {
        if !self.is_at() {
            return self.error("expected '@' to start an attribute");
        }
        self.tokens.advance();
        self.call(false)
    }

    pub fn def_decl(&mut self, attributes: Option<AttributeId>, span_start: usize) -> NodeId {
        let _span = span!();

        self.keyword(b"def");
        let mut has_env_flag = false;
        let mut has_wrapped_flag = false;

        // maybe `--env` or `--wrapped`
        while let (Token::DashDash, _) = self.tokens.peek() {
            self.tokens.advance();
            match self.tokens.peek() {
                // let's make sure that the word is `env` or `wrapped`
                (Token::Bareword, span) => {
                    let flag_name = self.compiler.get_span_contents_manual(span.start, span.end);
                    if flag_name == b"env" {
                        if has_env_flag {
                            return self.error("duplicated --env flag");
                        }
                        has_env_flag = true;
                    } else if flag_name == b"wrapped" {
                        if has_wrapped_flag {
                            return self.error("duplicated --wrapped flag");
                        }
                        has_wrapped_flag = true
                    } else {
                        return self.error("expect --env or --wrapped");
                    }
                    self.tokens.advance();
                }
                _ => return self.error("incomplete flag name"),
            }
        }

        let name = match self.tokens.peek() {
            (Token::Bareword, _) => self.identifier_allow_dash(),
            (Token::DoubleQuotedString | Token::SingleQuotedString, span) => {
                self.advance_node(AstNode::String, span)
            }
            _ => return self.error("expected def name"),
        };

        let type_params = if self.is_less_than() {
            Some(self.type_params())
        } else {
            None
        };

        let params = self.signature_params(ParamsContext::Squares);
        let in_out_types = if self.is_colon() {
            Some(self.in_out_types())
        } else {
            None
        };
        let block = self.block(BlockContext::Curlies);

        let span_end = self.get_span_end(block);

        self.create_node(
            AstNode::Def {
                attributes,
                name,
                type_params,
                params,
                in_out_types,
                block,
                env: has_env_flag,
                wrapped: has_wrapped_flag,
            },
            span_start,
            span_end,
        )
    }

    pub fn extern_decl(&mut self) -> NodeId {
        let _span = span!();
        let span_start = self.position();

        self.keyword(b"extern");

        let name = match self.tokens.peek() {
            (Token::Bareword, _) => self.identifier_allow_dash(),
            (Token::DoubleQuotedString | Token::SingleQuotedString, span) => {
                self.advance_node(AstNode::String, span)
            }
            _ => return self.error("expected def name"),
        };

        let params = self.signature_params(ParamsContext::Squares);
        let span_end = self.position();

        self.create_node(AstNode::Extern { name, params }, span_start, span_end)
    }

    // TODO: Deduplicate code between let/mut/const assignments
    pub fn let_decl(&mut self) -> NodeId {
        let _span = span!();
        let is_mutable = false;
        let span_start = self.position();

        self.keyword(b"let");

        let variable_name = self.variable_decl();

        let ty = if self.is_colon() {
            // We have a type
            self.colon();

            Some(self.typename())
        } else {
            None
        };

        self.equals();

        let initializer = self.pipeline_or_expression();

        let span_end = self.get_span_end(initializer);

        self.create_node(
            AstNode::Let {
                variable_name,
                ty,
                initializer,
                is_mutable,
            },
            span_start,
            span_end,
        )
    }

    pub fn const_decl(&mut self) -> NodeId {
        let _span = span!();
        let span_start = self.position();

        self.keyword(b"const");

        let variable_name = self.variable_decl();

        let ty = if self.is_colon() {
            self.colon();
            Some(self.typename())
        } else {
            None
        };

        self.equals();

        let initializer = self.pipeline_or_expression();
        let span_end = self.get_span_end(initializer);

        self.create_node(
            AstNode::Const {
                variable_name,
                ty,
                initializer,
            },
            span_start,
            span_end,
        )
    }

    // TODO: Deduplicate code between let/mut/const assignments
    pub fn mut_decl(&mut self) -> NodeId {
        let _span = span!();
        let is_mutable = true;
        let span_start = self.position();

        self.keyword(b"mut");

        let variable_name = self.variable_decl();

        let ty = if self.is_colon() {
            // We have a type
            self.colon();

            Some(self.typename())
        } else {
            None
        };

        self.equals();

        let initializer = self.pipeline_or_expression();

        let span_end = self.get_span_end(initializer);

        self.create_node(
            AstNode::Let {
                variable_name,
                ty,
                initializer,
                is_mutable,
            },
            span_start,
            span_end,
        )
    }

    pub fn type_alias_decl(&mut self) -> NodeId {
        let _span = span!();
        let span_start = self.position();
        self.keyword(b"type");

        let name = self.identifier_allow_dash();
        self.equals();
        let ty = self.typename();
        let span_end = self.get_span_end(ty);

        self.create_node(AstNode::TypeAlias { name, ty }, span_start, span_end)
    }

    pub fn module_decl(&mut self) -> NodeId {
        let _span = span!();
        let span_start = self.position();
        self.keyword(b"module");

        let name = match self.tokens.peek() {
            (Token::Bareword, _) => self.identifier_allow_dash(),
            (Token::DoubleQuotedString | Token::SingleQuotedString, span) => {
                self.advance_node(AstNode::String, span)
            }
            _ => return self.error("expected module name"),
        };
        let block = self.block(BlockContext::Curlies);
        let span_end = self.get_span_end(block);

        self.create_node(AstNode::Module { name, block }, span_start, span_end)
    }

    pub fn use_decl(&mut self) -> NodeId {
        let _span = span!();
        let span_start = self.position();
        self.keyword(b"use");

        let module = self.argument();
        let members = if self.is_lsquare() {
            Some(self.list_or_table())
        } else {
            let mut items = vec![];
            while self.has_tokens()
                && !self.is_newline()
                && !self.is_semicolon()
                && !self.is_rcurly()
                && !self.is_rparen()
                && !self.is_pipelike()
                && !self.is_redirection()
            {
                items.push(self.argument());
            }
            if items.is_empty() {
                None
            } else {
                let span_start = self.compiler.get_span(items[0]).start;
                let span_end = self.get_span_end(*items.last().unwrap());
                self.compiler.lists.push(List::new(items));
                Some(self.create_node(
                    AstNode::List(ListId::new(self.compiler.lists.len() - 1)),
                    span_start,
                    span_end,
                ))
            }
        };

        let span_end = members
            .map(|node| self.get_span_end(node))
            .unwrap_or_else(|| self.get_span_end(module));
        self.create_node(AstNode::Use { module, members }, span_start, span_end)
    }

    pub fn export_decl(&mut self) -> NodeId {
        let _span = span!();
        let span_start = self.position();
        self.keyword(b"export");

        let inner = if self.is_keyword(b"def") {
            let declaration_start = self.position();
            self.def_decl(None, declaration_start)
        } else if self.is_keyword(b"extern") {
            self.extern_decl()
        } else if self.is_keyword(b"alias") {
            self.alias_decl()
        } else if self.is_keyword(b"const") {
            self.const_decl()
        } else if self.is_keyword(b"module") {
            self.module_decl()
        } else if self.is_keyword(b"type") {
            self.type_alias_decl()
        } else if self.is_keyword(b"use") {
            self.use_decl()
        } else {
            return self.error("expected declaration after `export`");
        };
        let span_end = self.get_span_end(inner);
        self.create_node(AstNode::Export { inner }, span_start, span_end)
    }

    pub fn hide_decl(&mut self) -> NodeId {
        let _span = span!();
        let span_start = self.position();
        self.keyword(b"hide");
        let mut items = vec![];
        while self.has_tokens()
            && !self.is_newline()
            && !self.is_semicolon()
            && !self.is_rcurly()
            && !self.is_rparen()
            && !self.is_pipelike()
            && !self.is_redirection()
        {
            items.push(self.argument());
        }
        if items.is_empty() {
            return self.error("expected name after `hide`");
        }
        let list_start = self.compiler.get_span(items[0]).start;
        let list_end = self.get_span_end(*items.last().unwrap());
        self.compiler.lists.push(List::new(items));
        let names = self.create_node(
            AstNode::List(ListId::new(self.compiler.lists.len() - 1)),
            list_start,
            list_end,
        );
        self.create_node(AstNode::Hide { names }, span_start, list_end)
    }

    pub fn where_expression(&mut self) -> NodeId {
        let _span = span!();
        let span_start = self.position();
        let call = self.call(false);
        let span_end = self.get_span_end(call);
        self.create_node(AstNode::Where { call }, span_start, span_end)
    }

    pub fn run_expression(&mut self) -> NodeId {
        let _span = span!();
        let span_start = self.position();
        let call = self.call(false);
        let span_end = self.get_span_end(call);
        self.create_node(AstNode::Run { call }, span_start, span_end)
    }

    pub fn source_expression(&mut self) -> NodeId {
        let _span = span!();
        let span_start = self.position();
        let call = self.call(false);
        let span_end = self.get_span_end(call);
        self.create_node(AstNode::Source { call }, span_start, span_end)
    }

    pub fn source_env_expression(&mut self) -> NodeId {
        let _span = span!();
        let span_start = self.position();
        let call = self.call(false);
        let span_end = self.get_span_end(call);
        self.create_node(AstNode::SourceEnv { call }, span_start, span_end)
    }

    pub fn export_env_expression(&mut self) -> NodeId {
        let _span = span!();
        let span_start = self.position();
        // The compound keyword was checked as a whole by the caller.
        self.tokens.advance();
        if !self.is_dash() {
            return self.error("expected `export-env`");
        }
        self.tokens.advance();
        self.keyword(b"env");
        let block = self.block(BlockContext::Curlies);
        let span_end = self.get_span_end(block);
        self.create_node(AstNode::ExportEnv { block }, span_start, span_end)
    }

    pub fn overlay_expression(&mut self) -> NodeId {
        let _span = span!();
        let span_start = self.position();
        self.keyword(b"overlay");
        if self.is_keyword(b"new") {
            self.keyword(b"new");
            let name = self.identifier_allow_dash();
            let span_end = self.get_span_end(name);
            return self.create_node(AstNode::OverlayNew { name }, span_start, span_end);
        }
        if self.is_keyword(b"hide") {
            self.keyword(b"hide");
            let name = self.identifier_allow_dash();
            let span_end = self.get_span_end(name);
            return self.create_node(AstNode::OverlayHide { name }, span_start, span_end);
        }
        if self.is_keyword(b"use") {
            self.keyword(b"use");
            let module = self.argument();
            let members = if self.is_lsquare() {
                Some(self.list_or_table())
            } else {
                let mut items = vec![];
                while self.has_tokens()
                    && !self.is_newline()
                    && !self.is_semicolon()
                    && !self.is_rcurly()
                    && !self.is_rparen()
                    && !self.is_pipelike()
                    && !self.is_redirection()
                {
                    items.push(self.argument());
                }
                if items.is_empty() {
                    None
                } else {
                    let member_start = self.compiler.get_span(items[0]).start;
                    let member_end = self.get_span_end(*items.last().unwrap());
                    self.compiler.lists.push(List::new(items));
                    Some(self.create_node(
                        AstNode::List(ListId::new(self.compiler.lists.len() - 1)),
                        member_start,
                        member_end,
                    ))
                }
            };
            let span_end = members
                .map(|node| self.get_span_end(node))
                .unwrap_or_else(|| self.get_span_end(module));
            return self.create_node(
                AstNode::OverlayUse { module, members },
                span_start,
                span_end,
            );
        }
        self.error("expected `overlay new` or `overlay use`")
    }

    pub fn keyword(&mut self, keyword: &[u8]) {
        let _span = span!();
        if self.is_keyword(keyword) {
            self.tokens.advance();
        } else {
            self.error(format!(
                "expected keyword: {}",
                String::from_utf8_lossy(keyword)
            ));
        }
    }

    pub fn block(&mut self, context: BlockContext) -> NodeId {
        let _span = span!();
        let span_start = self.position();

        let code_body = self.statement_sequence(context.clone());
        self.compiler.blocks.push(Block::new(code_body));
        let span_end = if self.editing && context == BlockContext::Curlies {
            self.tokens
                .previous()
                .filter(|(token, _)| *token == Token::RCurly)
                .map_or_else(|| self.position(), |(_, span)| span.end)
        } else {
            self.position()
        };

        self.create_node(
            AstNode::Block(BlockId::new(self.compiler.blocks.len() - 1)),
            span_start,
            span_end,
        )
    }

    pub fn statement_sequence(&mut self, context: BlockContext) -> Vec<NodeId> {
        let mut code_body = vec![];
        let mut closed = false;
        let outer_soft_newlines = self.soft_newlines;
        self.soft_newlines = matches!(
            context,
            BlockContext::Parentheses | BlockContext::Interpolation
        );

        if let BlockContext::Curlies = context {
            self.lcurly();
        }
        while self.has_tokens() {
            if (self.is_rparen() && context == BlockContext::Parentheses)
                || (self.is_string_interp_rparen() && context == BlockContext::Interpolation)
            {
                break;
            } else if self.is_rcurly() && context == BlockContext::Curlies {
                self.rcurly();
                closed = true;
                break;
            } else if self.is_rcurly() && context == BlockContext::Closure {
                // not responsible for parsing it, yield back to the closure pass
                break;
            } else if self.is_semicolon() || self.is_newline() || self.is_comment() {
                self.tokens.advance();
                continue;
            } else {
                let before = self.tokens.pos();
                self.statement(&mut code_body);
                if self.tokens.pos() == before && self.has_tokens() {
                    code_body.push(self.error("unexpected token in block"));
                }
            }
        }
        if self.editing && context == BlockContext::Curlies && !closed && self.is_eof() {
            self.error("expected: right bracket '}'");
        }
        self.soft_newlines = outer_soft_newlines;
        code_body
    }

    pub fn statement(&mut self, code_body: &mut Vec<NodeId>) {
        if self.is_at() {
            let declaration_start = self.position();
            let mut attributes = vec![];
            let mut has_attribute_parse_error = false;

            while self.is_at() {
                let prev_error_count = self.error_count();
                attributes.push(self.attribute());
                let after_error_count = self.error_count();
                has_attribute_parse_error |= after_error_count > prev_error_count;

                if !self.is_newline() && !self.is_eof() {
                    code_body.push(
                        self.error("custom-command attributes must be terminated by a newline"),
                    );
                    has_attribute_parse_error = true;
                    break;
                }

                while self.is_newline() {
                    self.tokens.advance();
                }
            }

            if !has_attribute_parse_error {
                let exported = self.is_keyword(b"export");
                if exported {
                    self.tokens.advance();
                }
                if self.is_keyword(b"def") {
                    self.compiler.attributes.push(Attributes::new(attributes));
                    let attributes_id = AttributeId::new(self.compiler.attributes.len() - 1);
                    let declaration = self.def_decl(Some(attributes_id), declaration_start);
                    if exported {
                        let end = self.get_span_end(declaration);
                        code_body.push(self.create_node(
                            AstNode::Export { inner: declaration },
                            declaration_start,
                            end,
                        ));
                    } else {
                        code_body.push(declaration);
                    }
                } else {
                    let node_id =
                        self.error("attribute prefix must be followed by a `def` declaration");
                    code_body.push(node_id);
                }
            }
        } else if self.is_keyword(b"def") {
            let declaration_start = self.position();
            code_body.push(self.def_decl(None, declaration_start));
        } else if self.is_keyword(b"let") {
            code_body.push(self.let_decl());
        } else if self.is_keyword(b"const") {
            code_body.push(self.const_decl());
        } else if self.is_keyword(b"mut") {
            code_body.push(self.mut_decl());
        } else if self.is_keyword(b"type") {
            code_body.push(self.type_alias_decl());
        } else if self.is_keyword(b"module") {
            code_body.push(self.module_decl());
        } else if self.is_keyword(b"use") {
            code_body.push(self.use_decl());
        } else if self.is_export_env_keyword() {
            code_body.push(self.export_env_expression());
        } else if self.is_keyword(b"export") {
            code_body.push(self.export_decl());
        // `hide-env` is a separate builtin command. The lexer keeps its dash as
        // a separate token, so require a word boundary before treating `hide`
        // as the parser keyword.
        } else if self.is_hide_keyword() {
            code_body.push(self.hide_decl());
        } else if self.is_keyword(b"overlay") {
            code_body.push(self.overlay_expression());
        } else if self.is_keyword(b"while") {
            code_body.push(self.while_statement());
        } else if self.is_flow_statement() {
            code_body.push(self.flow_statement());
        } else if self.is_keyword(b"for") {
            code_body.push(self.for_statement());
        } else if self.is_keyword(b"loop") {
            code_body.push(self.loop_forever());
        } else if self.is_keyword(b"alias") {
            code_body.push(self.alias_decl());
        } else if self.is_keyword(b"extern") {
            code_body.push(self.extern_decl());
        } else {
            let exp_span_start = self.position();
            let pipeline = self.pipeline_or_expression_or_assignment();
            let exp_span_end = self.get_span_end(pipeline);

            if self.is_semicolon() {
                // This is a statement, not an expression
                self.tokens.advance();
                code_body.push(self.create_node(
                    AstNode::Statement(pipeline),
                    exp_span_start,
                    exp_span_end,
                ))
            } else {
                code_body.push(pipeline);
            }
        }
    }

    pub fn is_flow_statement(&mut self) -> bool {
        self.is_keyword(b"return") || self.is_keyword(b"continue") || self.is_keyword(b"break")
    }

    pub fn flow_statement(&mut self) -> NodeId {
        if self.is_keyword(b"return") {
            self.return_statement()
        } else if self.is_keyword(b"continue") {
            self.continue_statement()
        } else if self.is_keyword(b"break") {
            self.break_statement()
        } else {
            self.error("expect flow_statement")
        }
    }

    pub fn while_statement(&mut self) -> NodeId {
        let _span = span!();
        let span_start = self.position();
        self.keyword(b"while");

        if self.is_operator() {
            // TODO: flag parsing
            self.error("WIP: Flags on while are not supported yet");
            self.tokens.advance();
        }

        let condition = self.expression();
        let block = self.block(BlockContext::Curlies);
        let span_end = self.get_span_end(block);

        self.create_node(AstNode::While { condition, block }, span_start, span_end)
    }

    pub fn for_statement(&mut self) -> NodeId {
        let _span = span!();
        let span_start = self.position();
        self.keyword(b"for");

        let variable = self.variable_decl();
        self.keyword(b"in");

        let range = self.simple_expression(BarewordContext::String);
        let block = self.block(BlockContext::Curlies);
        let span_end = self.get_span_end(block);

        self.create_node(
            AstNode::For {
                variable,
                range,
                block,
            },
            span_start,
            span_end,
        )
    }

    pub fn loop_forever(&mut self) -> NodeId {
        let _span = span!();
        let span_start = self.position();
        self.keyword(b"loop");
        let block = self.block(BlockContext::Curlies);
        let span_end = self.get_span_end(block);

        self.create_node(AstNode::Loop { block }, span_start, span_end)
    }

    pub fn return_statement(&mut self) -> NodeId {
        let _span = span!();
        let span_start = self.position();
        let span_end;

        self.keyword(b"return");

        let ret_val = if self.is_expression() {
            let expr = self.expression();
            span_end = self.get_span_end(expr);
            Some(expr)
        } else {
            span_end = span_start + b"return".len();
            None
        };

        self.create_node(AstNode::Return(ret_val), span_start, span_end)
    }

    pub fn continue_statement(&mut self) -> NodeId {
        let _span = span!();
        let span_start = self.position();
        self.keyword(b"continue");
        let span_end = span_start + b"continue".len();

        self.create_node(AstNode::Continue, span_start, span_end)
    }

    pub fn break_statement(&mut self) -> NodeId {
        let _span = span!();
        let span_start = self.position();
        self.keyword(b"break");
        let span_end = span_start + b"break".len();

        self.create_node(AstNode::Break, span_start, span_end)
    }

    pub fn alias_decl(&mut self) -> NodeId {
        let _span = span!();
        let span_start = self.position();
        self.keyword(b"alias");
        let new_name = if self.is_string() {
            self.string()
        } else {
            self.identifier_allow_dash()
        };
        self.equals();
        let call = self.call(true);
        let span_end = self.get_span_end(call);
        self.create_node(
            AstNode::Alias {
                new_name,
                old_name: call,
            },
            span_start,
            span_end,
        )
    }

    fn word_operator(&self) -> Option<(AstNode, usize, Span)> {
        if self.tokens.peek_token() != Token::Bareword {
            return None;
        }
        let start = self.tokens.peek_span().start;
        let mut end = self.tokens.peek_span().end;
        let mut count = 1;
        while let Some((token, span)) = self.tokens.peek_ahead(count) {
            if span.start != end || !matches!(token, Token::Bareword | Token::Dash) {
                break;
            }
            end = span.end;
            count += 1;
        }
        let operator = match self.compiler.get_span_contents_manual(start, end) {
            b"mod" => AstNode::Modulo,
            b"like" => AstNode::RegexMatch,
            b"not-like" => AstNode::NotRegexMatch,
            b"in" => AstNode::In,
            b"not-in" => AstNode::NotIn,
            b"has" => AstNode::Has,
            b"not-has" => AstNode::NotHas,
            b"starts-with" => AstNode::StartsWith,
            b"not-starts-with" => AstNode::NotStartsWith,
            b"ends-with" => AstNode::EndsWith,
            b"not-ends-with" => AstNode::NotEndsWith,
            b"older-than" => AstNode::OlderThan,
            b"newer-than" => AstNode::NewerThan,
            b"and" => AstNode::And,
            b"or" => AstNode::Or,
            b"xor" => AstNode::Xor,
            _ => return None,
        };
        Some((operator, count, Span::new(start, end)))
    }

    pub fn is_operator(&mut self) -> bool {
        if self.word_operator().is_some() {
            return true;
        }
        let (token, span) = self.tokens.peek();

        match token {
            Token::Plus
            | Token::PlusPlus
            | Token::Dash
            | Token::Asterisk
            | Token::ForwardSlash
            | Token::ForwardSlashForwardSlash
            | Token::LessThan
            | Token::LessThanEqual
            | Token::GreaterThan
            | Token::GreaterThanEqual
            | Token::EqualsEquals
            | Token::ExclamationEquals
            | Token::EqualsTilde
            | Token::ExclamationTilde
            | Token::AsteriskAsterisk
            | Token::Equals
            | Token::PlusEquals
            | Token::DashEquals
            | Token::AsteriskEquals
            | Token::ForwardSlashEquals
            | Token::PlusPlusEquals => true,
            Token::Bareword => {
                let op = self.compiler.get_span_contents_manual(span.start, span.end);
                op == b"mod" || op == b"in" || op == b"and" || op == b"xor" || op == b"or"
            }
            _ => false,
        }
    }

    pub fn is_equals(&mut self) -> bool {
        self.tokens.peek_token() == Token::Equals
    }

    pub fn is_at(&mut self) -> bool {
        self.tokens.peek_token() == Token::At
    }

    pub fn is_comma(&mut self) -> bool {
        self.tokens.peek_token() == Token::Comma
    }

    pub fn is_lcurly(&mut self) -> bool {
        self.tokens.peek_token() == Token::LCurly
    }

    pub fn is_dash(&self) -> bool {
        self.tokens.peek_token() == Token::Dash
    }

    pub fn is_hide_keyword(&self) -> bool {
        if !matches!(self.tokens.peek_token(), Token::Bareword) {
            return false;
        }
        let span = self.tokens.peek_span();
        if self.compiler.get_span_contents_manual(span.start, span.end) != b"hide" {
            return false;
        }
        self.tokens
            .peek_ahead(1)
            .is_none_or(|(token, _)| token != Token::Dash)
    }

    /// `source-env` is lexed as `source`, `-`, `env`; recognize the compound
    /// parser keyword without mistaking ordinary `source-*` commands for it.
    pub fn is_source_env_keyword(&self) -> bool {
        if !matches!(self.tokens.peek_token(), Token::Bareword) {
            return false;
        }
        let first = self.tokens.peek_span();
        if self
            .compiler
            .get_span_contents_manual(first.start, first.end)
            != b"source"
        {
            return false;
        }
        let Some((Token::Dash, dash)) = self.tokens.peek_ahead(1) else {
            return false;
        };
        let Some((Token::Bareword, last)) = self.tokens.peek_ahead(2) else {
            return false;
        };
        last.start == dash.end
            && dash.start == first.end
            && self.compiler.get_span_contents_manual(last.start, last.end) == b"env"
            && self.compiler.source.get(last.end).is_none_or(|byte| {
                byte.is_ascii_whitespace()
                    || matches!(byte, b';' | b'|' | b')' | b']' | b'}' | b',')
            })
    }

    /// `export-env` is lexed as `export`, `-`, `env`.
    pub fn is_export_env_keyword(&self) -> bool {
        if !matches!(self.tokens.peek_token(), Token::Bareword) {
            return false;
        }
        let first = self.tokens.peek_span();
        if self
            .compiler
            .get_span_contents_manual(first.start, first.end)
            != b"export"
        {
            return false;
        }
        let Some((Token::Dash, dash)) = self.tokens.peek_ahead(1) else {
            return false;
        };
        let Some((Token::Bareword, last)) = self.tokens.peek_ahead(2) else {
            return false;
        };
        last.start == dash.end
            && dash.start == first.end
            && self.compiler.get_span_contents_manual(last.start, last.end) == b"env"
            && self.compiler.source.get(last.end).is_none_or(|byte| {
                byte.is_ascii_whitespace()
                    || matches!(byte, b';' | b'|' | b')' | b']' | b'}' | b',')
            })
    }

    pub fn is_dashdash(&self) -> bool {
        self.tokens.peek_token() == Token::DashDash
    }

    pub fn is_rcurly(&mut self) -> bool {
        self.tokens.peek_token() == Token::RCurly
    }

    pub fn is_lparen(&mut self) -> bool {
        self.tokens.peek_token() == Token::LParen
    }

    pub fn is_rparen(&mut self) -> bool {
        self.tokens.peek_token() == Token::RParen
    }

    pub fn is_string_interp_rparen(&self) -> bool {
        self.tokens.peek_token() == Token::StrInterpRParen
    }

    pub fn is_lsquare(&mut self) -> bool {
        self.tokens.peek_token() == Token::LSquare
    }

    pub fn is_rsquare(&mut self) -> bool {
        self.tokens.peek_token() == Token::RSquare
    }

    pub fn is_less_than(&mut self) -> bool {
        self.tokens.peek_token() == Token::LessThan
    }

    pub fn is_greater_than(&mut self) -> bool {
        self.tokens.peek_token() == Token::GreaterThan
    }

    pub fn is_pipe(&mut self) -> bool {
        self.tokens.peek_token() == Token::Pipe
    }

    pub fn is_pipelike(&mut self) -> bool {
        [
            Token::Pipe,
            Token::ErrGreaterThanPipe,
            Token::OutErrGreaterThanPipe,
        ]
        .contains(&self.tokens.peek_token())
    }

    pub fn pipelike(&mut self) -> NodeId {
        if self.is_pipelike() {
            let (token, span) = self.tokens.peek();
            self.tokens.advance();
            match token {
                Token::Pipe => self.create_node(AstNode::Pipe, span.start, span.end),
                Token::ErrGreaterThanPipe => {
                    self.create_node(AstNode::ErrPipe, span.start, span.end)
                }
                Token::OutErrGreaterThanPipe => {
                    self.create_node(AstNode::OutErrPipe, span.start, span.end)
                }
                _ => unreachable!(),
            }
        } else {
            self.error("expected pipe-like operator")
        }
    }

    pub fn is_dollar(&mut self) -> bool {
        self.tokens.peek_token() == Token::Dollar
    }

    pub fn is_comment(&mut self) -> bool {
        self.tokens.peek_token() == Token::Comment
    }

    pub fn is_question_mark(&mut self) -> bool {
        self.tokens.peek_token() == Token::QuestionMark
    }

    pub fn is_thin_arrow(&mut self) -> bool {
        self.tokens.peek_token() == Token::ThinArrow
    }

    pub fn is_thick_arrow(&mut self) -> bool {
        self.tokens.peek_token() == Token::ThickArrow
    }

    pub fn is_colon(&mut self) -> bool {
        self.tokens.peek_token() == Token::Colon
    }

    pub fn is_newline(&mut self) -> bool {
        self.tokens.peek_token() == Token::Newline
    }

    pub fn is_semicolon(&mut self) -> bool {
        self.tokens.peek_token() == Token::Semicolon
    }

    pub fn is_dot(&mut self) -> bool {
        self.tokens.peek_token() == Token::Dot
    }

    pub fn is_dotdot(&mut self) -> bool {
        self.tokens.peek_token() == Token::DotDot
    }

    pub fn is_dotdotdot(&mut self) -> bool {
        self.tokens.peek_token() == Token::DotDotDot
    }

    pub fn is_coloncolon(&mut self) -> bool {
        self.tokens.peek_token() == Token::ColonColon
    }

    pub fn is_int(&mut self) -> bool {
        self.tokens.peek_token() == Token::Int
    }

    pub fn is_float(&mut self) -> bool {
        self.tokens.peek_token() == Token::Float
    }

    pub fn is_string(&mut self) -> bool {
        self.tokens.peek_token() == Token::DoubleQuotedString
            || self.tokens.peek_token() == Token::SingleQuotedString
    }

    pub fn is_keyword(&mut self, keyword: &[u8]) -> bool {
        if let (Token::Bareword, span) = self.tokens.peek() {
            self.compiler.get_span_contents_manual(span.start, span.end) == keyword
                && self.compiler.source.get(span.end).is_none_or(|byte| {
                    byte.is_ascii_whitespace()
                        || matches!(byte, b';' | b'|' | b')' | b']' | b'}' | b',')
                })
        } else {
            false
        }
    }

    pub fn is_name(&mut self) -> bool {
        self.tokens.peek_token() == Token::Bareword
    }

    pub fn is_eof(&mut self) -> bool {
        self.tokens.peek_token() == Token::Eof
    }

    pub fn is_horizontal_space(&self) -> bool {
        let span_position = self.tokens.peek_span().start;
        let whitespace: &[u8] = b" \t";

        span_position > 0 && whitespace.contains(&self.compiler.source[span_position - 1])
    }

    pub fn is_expression(&mut self) -> bool {
        self.is_simple_expression()
            || self.is_keyword(b"if")
            || self.is_keyword(b"match")
            || self.is_keyword(b"where")
    }

    pub fn is_simple_expression(&mut self) -> bool {
        self.is_string()
            || self.tokens.peek_token() == Token::Datetime
            || self.tokens.peek_token() == Token::BinaryPrefix
            || self.is_int()
            || self.is_float()
            || self.is_lcurly()
            || self.is_lsquare()
            || self.is_lparen()
            || self.is_dot()
            || self.is_dotdot()
            || self.tokens.peek_token() == Token::BacktickBareword
            || self.tokens.peek_token() == Token::RawString
            || matches!(
                self.tokens.peek_token(),
                Token::DqStringInterpStart | Token::SqStringInterpStart | Token::Percent
            )
            || self.is_dollar()
            || self.is_keyword(b"true")
            || self.is_keyword(b"false")
            || self.is_keyword(b"null")
            || self.is_name()
            || self.is_caret()
            || self.is_dash()
    }

    pub fn error_on_node(&mut self, message: impl Into<String>, node_id: NodeId) {
        if self.editing {
            let span = self.compiler.get_span(node_id);
            let end = self.tokens.peek_span();
            let status = if span.end >= self.compiler.source.len()
                || (span.start == span.end && end.start == span.start)
            {
                InputCompleteness::Incomplete
            } else {
                InputCompleteness::Invalid
            };
            self.completeness = self.completeness.combine(status);
        }
        self.compiler.errors.push(SourceError {
            message: message.into(),
            node_id,
            severity: Severity::Error,
        });
    }

    pub fn error(&mut self, message: impl Into<String>) -> NodeId {
        let (token, span) = self.tokens.peek();

        if self.editing {
            self.completeness = self.completeness.combine(if token == Token::Eof {
                InputCompleteness::Incomplete
            } else {
                InputCompleteness::Invalid
            });
        }

        if token != Token::Eof {
            self.tokens.advance();
        }

        let node_id = self.create_node(AstNode::Garbage, span.start, span.end);
        self.compiler.errors.push(SourceError {
            message: message.into(),
            node_id,
            severity: Severity::Error,
        });

        node_id
    }

    pub fn error_count(&self) -> usize {
        self.compiler.errors.len()
    }

    pub fn create_node(&mut self, ast_node: AstNode, span_start: usize, span_end: usize) -> NodeId {
        let span_end = if self.editing {
            span_end.min(self.compiler.source.len())
        } else {
            span_end
        };
        self.compiler.spans.push(Span {
            start: span_start,
            end: span_end,
        });
        self.compiler.push_node(ast_node)
    }

    pub fn lparen(&mut self) {
        if self.is_lparen() {
            self.tokens.advance();
        } else {
            self.error("expected: left paren '('");
        }
    }

    pub fn rparen(&mut self) {
        if self.is_rparen() {
            self.tokens.advance();
        } else {
            self.error("expected: right paren ')'");
        }
    }

    pub fn string_interp_rparen(&mut self) {
        if self.is_string_interp_rparen() {
            self.tokens.advance();
        } else {
            self.error("expected: right paren ')'");
        }
    }

    pub fn lsquare(&mut self) {
        if self.is_lsquare() {
            self.tokens.advance();
        } else {
            self.error("expected: left bracket '['");
        }
    }

    pub fn rsquare(&mut self) {
        if self.is_rsquare() {
            self.tokens.advance();
        } else {
            self.error("expected: right bracket ']'");
        }
    }

    pub fn lcurly(&mut self) {
        if self.is_lcurly() {
            self.tokens.advance();
        } else {
            self.error("expected: left bracket '{'");
        }
    }

    pub fn rcurly(&mut self) {
        if self.is_rcurly() {
            self.tokens.advance();
        } else {
            self.error("expected: right bracket '}'");
        }
    }

    pub fn pipe(&mut self) {
        if self.is_pipe() {
            self.tokens.advance();
        } else {
            self.error("expected: pipe symbol '|'");
        }
    }

    pub fn less_than(&mut self) {
        if self.is_less_than() {
            self.tokens.advance();
        } else {
            self.error("expected: less than/left angle bracket '<'");
        }
    }

    pub fn greater_than(&mut self) {
        if self.is_greater_than() {
            self.tokens.advance();
        } else {
            self.error("expected: greater than/right angle bracket '>'");
        }
    }

    pub fn equals(&mut self) {
        if self.is_equals() {
            self.tokens.advance();
        } else {
            self.error("expected: equals '='");
        }
    }

    pub fn thin_arrow(&mut self) {
        if self.is_thin_arrow() {
            self.tokens.advance();
        } else {
            self.error("expected: thin arrow '->'");
        }
    }

    pub fn colon(&mut self) {
        if self.is_colon() {
            self.tokens.advance();
        } else {
            self.error("expected: colon ':'");
        }
    }

    pub fn comma(&mut self) {
        if self.is_comma() {
            self.tokens.advance();
        } else {
            self.error("expected: comma ','");
        }
    }

    pub fn skip_newlines(&mut self) {
        while self.is_newline() {
            self.tokens.advance();
        }
    }

    fn get_rollback_point(&self) -> RollbackPoint {
        self.compiler.get_rollback_point(self.tokens.pos())
    }

    fn apply_rollback(&mut self, rbp: RollbackPoint) {
        let token_pos = self.compiler.apply_compiler_rollback(rbp);
        self.tokens.set_pos(token_pos);
    }
}
