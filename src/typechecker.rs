//! See typechecking.md in the contributing/ folder for more information on
//! how the typechecker works

use serde::{Deserialize, Serialize};

use crate::compiler::Compiler;
use crate::errors::{Severity, SourceError};
use crate::id::{
    AllOfId, NodeId, OneOfId, RecordTypeId, TableTypeId, TypeDeclId, TypeId, TypeVarId,
};
use crate::parser::AstNode;
use crate::resolver::{Decl, ResolvedArg, ResolvedParam, TypeDecl};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

/// Input/output type pair of a closure/command
#[derive(Debug, Clone)]
pub struct InOutType {
    pub in_type: TypeId,
    pub out_type: TypeId,
}

/// A type variable used for type inference
#[derive(Clone)]
pub struct TypeVar {
    lower_bound: TypeId,
    upper_bound: TypeId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Type {
    /// Any node that hasn't been touched by the typechecker will have this type
    Unknown,
    /// Some nodes shouldn't be directly evaluated (like operators). These will have a "forbidden"
    /// to differentiate them from the "unknown" type.
    Forbidden,
    Error,
    /// None type means that a node has no type. For example, statements like let x = ... do not
    /// output anything and thus don't have any type.
    None,
    /// Supertype of all types
    Top,
    /// Subtype of all types
    Bottom,
    Any,
    Number,
    Nothing,
    Int,
    Float,
    Bool,
    String,
    Binary,
    Closure,
    List(TypeId),
    Stream(TypeId),
    Record(RecordTypeId),
    Table(TableTypeId),
    /// Union type. OneOf types should not be nested and should have at least two elements.
    /// They can contain allof types.
    OneOf(OneOfId),
    /// Intersection type. AllOf types should not be nested and should have at least two elements.
    /// They also cannot contain oneof types.
    AllOf(AllOfId),
    /// A reference to a type declaration such as a type parameter
    Ref(TypeDeclId),
    /// A type variable that must be solved
    Var(TypeVarId),
    // ??? are they necessary?
    CellPath,
}

pub struct Types {
    pub types: Vec<Type>,
    pub node_types: Vec<TypeId>,
    pub errors: Vec<SourceError>,
}

// The below are predefined simple types hardcoded into the Typechecker to avoid re-adding them all
// the time:

pub const UNKNOWN_TYPE: TypeId = TypeId::new(0);
pub const FORBIDDEN_TYPE: TypeId = TypeId::new(1);
pub const NONE_TYPE: TypeId = TypeId::new(2);
pub const ANY_TYPE: TypeId = TypeId::new(3);
pub const NUMBER_TYPE: TypeId = TypeId::new(4);
pub const NOTHING_TYPE: TypeId = TypeId::new(5);
pub const INT_TYPE: TypeId = TypeId::new(6);
pub const FLOAT_TYPE: TypeId = TypeId::new(7);
pub const BOOL_TYPE: TypeId = TypeId::new(8);
pub const STRING_TYPE: TypeId = TypeId::new(9);
pub const BINARY_TYPE: TypeId = TypeId::new(10);
pub const CLOSURE_TYPE: TypeId = TypeId::new(11);
pub const CELLPATH_TYPE: TypeId = TypeId::new(12);

// Common composite types can be hardcoded as well, like list<any>:

pub const LIST_ANY_TYPE: TypeId = TypeId::new(13);
pub const BYTE_STREAM_TYPE: TypeId = TypeId::new(14);
pub const ERROR_TYPE: TypeId = TypeId::new(15);
pub const TOP_TYPE: TypeId = TypeId::new(16);
pub const BOTTOM_TYPE: TypeId = TypeId::new(17);

/// Small, non-backtracking scope for one generic call signature.
struct CallInference {
    first_var: usize,
    ambiguous: bool,
}

pub struct Typechecker<'a> {
    /// Immutable reference to a compiler after the name binding pass
    compiler: &'a Compiler,

    /// Types referenced by TypeId
    types: Vec<Type>,

    /// Types of nodes. Each type in this vector matches a node in compiler.ast_nodes at the same position.
    pub node_types: Vec<TypeId>,
    /// Record fields used for `RecordType`. Each value in this vector matches with the index in RecordTypeId.
    /// The individual field lists are stored sorted by field name.
    pub record_types: Vec<Vec<(NodeId, TypeId)>>,
    /// Types used for `TableType`. Each value in this vector matches with the index in TableTypeId.
    pub table_types: Vec<Vec<(NodeId, TypeId)>>,
    /// Types used for `OneOf`. Each value in this vector matches with the index in OneOfId.
    pub oneof_types: Vec<HashSet<TypeId>>,
    /// Types used for `AllOf`. Each value in this vector matches with the index in AllOfId.
    pub allof_types: Vec<HashSet<TypeId>>,
    /// Type variables, indexed by TypeVarId
    pub type_vars: Vec<TypeVar>,
    call_inference: Option<CallInference>,
    /// Type of each Variable in compiler.variables, indexed by VarId
    pub variable_types: Vec<TypeId>,
    /// Input/output type pairs of each declaration in compiler.decls, indexed by DeclId
    pub decl_types: Vec<Vec<InOutType>>,
    /// Errors encountered during type checking
    pub errors: Vec<SourceError>,
}

impl<'a> Typechecker<'a> {
    pub fn new(compiler: &'a Compiler) -> Self {
        Self {
            compiler,
            types: vec![
                // The order must be the same as with the xxx_TYPE constants above
                Type::Unknown,
                Type::Forbidden,
                Type::None,
                Type::Any,
                Type::Number,
                Type::Nothing,
                Type::Int,
                Type::Float,
                Type::Bool,
                Type::String,
                Type::Binary,
                Type::Closure,
                Type::CellPath,
                Type::List(ANY_TYPE),
                Type::Stream(BINARY_TYPE),
                Type::Error,
                Type::Top,
                Type::Bottom,
            ],
            node_types: vec![UNKNOWN_TYPE; compiler.ast_nodes.len()],
            record_types: Vec::new(),
            table_types: Vec::new(),
            oneof_types: Vec::new(),
            allof_types: Vec::new(),
            type_vars: Vec::new(),
            call_inference: None,
            variable_types: vec![UNKNOWN_TYPE; compiler.variables.len()],
            decl_types: vec![
                vec![InOutType {
                    in_type: ANY_TYPE,
                    out_type: ANY_TYPE,
                }];
                compiler.decls.len()
            ],
            errors: vec![],
        }
    }

    pub fn to_types(self) -> Types {
        Types {
            types: self.types,
            node_types: self.node_types,
            errors: self.errors,
        }
    }

    pub fn print(&self) {
        let output = self.display_state();
        print!("{output}");
    }

    pub fn display_state(&self) -> String {
        let mut result = String::new();

        result.push_str("==== TYPES ====\n");

        for (idx, node_type_id) in self.node_types.iter().enumerate() {
            result.push_str(&format!(
                "{}: {}\n",
                idx,
                self.type_to_string(*node_type_id)
            ));
        }

        if !self.errors.is_empty() {
            result.push_str("==== TYPE ERRORS ====\n");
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

    /// Typecheck AST nodes, starting from the last node
    pub fn typecheck(&mut self) {
        if !self.compiler.ast_nodes.is_empty() {
            let last = self.compiler.ast_nodes.len() - 1;
            let last_node_id = NodeId::new(last);
            self.typecheck_node(last_node_id);

            for i in 0..self.type_vars.len() {
                let var = &self.type_vars[i];
                let bound = var.lower_bound;
                let cleaned = self.eliminate_type_vars(bound, TypeVarId::ZERO, true);
                self.types[bound.get()] = self.types[cleaned.get()];
            }

            for i in 0..self.types.len() {
                if let Type::Var(var_id) = &self.types[i] {
                    let bound = self.type_vars[var_id.get()].lower_bound;
                    self.types[i] = self.types[bound.get()];
                }
            }
        }
    }

    /// Get type ID of a node
    pub fn type_id_of(&self, node_id: NodeId) -> TypeId {
        self.node_types[node_id.get()]
    }

    /// Get type of node
    pub fn type_of(&self, node_id: NodeId) -> Type {
        let type_id = self.type_id_of(node_id);
        self.types[type_id.get()]
    }

    fn typecheck_node(&mut self, node_id: NodeId) {
        match self.compiler.ast_nodes[node_id.get()] {
            AstNode::Params(_) => {
                let params = self.compiler.get_params(node_id);
                for param in &params.nodes {
                    self.typecheck_node(*param);
                }
                // Params are not supposed to be evaluated
                self.set_node_type_id(node_id, FORBIDDEN_TYPE);
            }
            // TODO: handle default.
            AstNode::PosParam {
                name,
                ty,
                custom_completion: _,
                default: _,
                is_optional: _,
            } => {
                if let Some(ty) = ty {
                    let ty_id = self.typecheck_type(ty);

                    let var_id = self
                        .compiler
                        .var_resolution
                        .get(&name)
                        .expect("missing resolved variable");
                    self.variable_types[var_id.get()] = ty_id;
                    self.set_node_type_id(node_id, ty_id);
                } else {
                    self.set_node_type_id(node_id, ANY_TYPE);
                }
            }
            AstNode::FlagParam { long, ty, .. } => {
                let AstNode::FlagLong(long) = self.compiler.ast_nodes[long.get()] else {
                    panic!("internal error: switch flag's long name is not a long flag");
                };
                if let Some(ty) = ty {
                    let ty_id = self.typecheck_type(ty);

                    let var_id = self
                        .compiler
                        .var_resolution
                        .get(&long)
                        .expect("missing resolved variable");
                    self.variable_types[var_id.get()] = ty_id;
                    self.set_node_type_id(node_id, ty_id);
                } else {
                    self.set_node_type_id(node_id, ANY_TYPE);
                }
            }
            AstNode::SwitchFlagParam { long, .. } => {
                let AstNode::FlagLong(_) = self.compiler.ast_nodes[long.get()] else {
                    panic!("internal error: switch flag's long name is not a long flag");
                };
                self.set_node_type_id(node_id, ANY_TYPE);
            }
            AstNode::RestParam { name, ty, .. } => {
                if let Some(ty) = ty {
                    let ty_id = self.typecheck_type(ty);

                    let var_id = self
                        .compiler
                        .var_resolution
                        .get(&name)
                        .expect("missing resolved variable");
                    self.variable_types[var_id.get()] = ty_id;
                    self.set_node_type_id(node_id, ty_id);
                } else {
                    self.set_node_type_id(node_id, ANY_TYPE);
                }
            }
            AstNode::TypeArgs(_) => {
                for arg in &self.compiler.get_type_args(node_id).args {
                    self.typecheck_type(*arg);
                }
                // Type argument lists are not supposed to be evaluated
                self.set_node_type_id(node_id, FORBIDDEN_TYPE);
            }
            AstNode::Block(_) => {
                self.typecheck_block(node_id, TOP_TYPE);
            }
            _ => self.error(
                format!(
                    "unsupported/unexpected ast node '{:?}' in typechecker",
                    self.compiler.ast_nodes[node_id.get()]
                ),
                node_id,
            ),
        }
    }

    fn typecheck_block(&mut self, node_id: NodeId, expected: TypeId) -> TypeId {
        let block = self.compiler.get_block(node_id);
        for (i, inner_node_id) in block.nodes.iter().enumerate() {
            if i == block.nodes.len() - 1 && self.is_expr(*inner_node_id) {
                self.typecheck_expr(*inner_node_id, expected);
            } else {
                self.typecheck_stmt(*inner_node_id);
            }
        }

        // Block type is the type of the last statement, since blocks
        // by themselves aren't supposed to be typed
        let block_type = block
            .nodes
            .last()
            .map_or(NONE_TYPE, |node_id| self.type_id_of(*node_id));
        self.set_node_type_id(node_id, block_type);
        block_type
    }

    fn typecheck_stmt(&mut self, node_id: NodeId) {
        match self.compiler.ast_nodes[node_id.get()] {
            AstNode::Let {
                variable_name,
                ty,
                initializer,
                is_mutable: _,
            } => self.typecheck_let(variable_name, ty, initializer, node_id),
            AstNode::Def {
                name,
                params,
                in_out_types,
                block,
                ..
            } => self.typecheck_def(name, params, in_out_types, block, node_id),
            AstNode::Alias { new_name, old_name } => {
                self.typecheck_alias(new_name, old_name, node_id)
            }
            AstNode::For {
                variable,
                range,
                block,
            } => {
                // We don't need to typecheck variable after this
                self.typecheck_expr(range, TOP_TYPE);

                let var_id = self
                    .compiler
                    .var_resolution
                    .get(&variable)
                    .expect("missing resolved variable");
                if let Type::List(type_id) = self.type_of(range) {
                    self.variable_types[var_id.get()] = type_id;
                    self.set_node_type_id(variable, type_id);
                } else {
                    self.variable_types[var_id.get()] = ANY_TYPE;
                    self.set_node_type_id(variable, ERROR_TYPE);
                    self.error("For loop range is not a list", range);
                }

                self.typecheck_node(block);
                if self.type_id_of(block) != NONE_TYPE {
                    self.error("Blocks in looping constructs cannot return values", block);
                }

                if self.type_id_of(node_id) != ERROR_TYPE {
                    self.set_node_type_id(node_id, NONE_TYPE);
                }
            }
            AstNode::While { condition, block } => {
                self.typecheck_expr(condition, BOOL_TYPE);
                self.typecheck_node(block);
                self.set_node_type_id(node_id, NONE_TYPE);
            }
            AstNode::Loop { block } => {
                self.typecheck_node(block);
                self.set_node_type_id(node_id, NONE_TYPE);
            }
            AstNode::Break | AstNode::Continue => {
                // TODO make sure we're in a loop
                self.set_node_type_id(node_id, NONE_TYPE);
            }
            _ if self.is_expr(node_id) => {
                self.typecheck_expr(node_id, TOP_TYPE);
            }
            _ => self.error(
                format!(
                    "Expected statement to typecheck, got '{:?}'",
                    self.compiler.ast_nodes[node_id.get()]
                ),
                node_id,
            ),
        }
    }

    fn typecheck_expr(&mut self, node_id: NodeId, expected: TypeId) -> TypeId {
        self.typecheck_expr_with_input(node_id, expected, NOTHING_TYPE)
    }

    fn typecheck_expr_with_input(
        &mut self,
        node_id: NodeId,
        expected: TypeId,
        pipeline_input: TypeId,
    ) -> TypeId {
        let error_count = self.errors.len();
        let ty_id = match self.compiler.ast_nodes[node_id.get()] {
            AstNode::Null => NOTHING_TYPE,
            AstNode::Int => INT_TYPE,
            AstNode::Float => FLOAT_TYPE,
            AstNode::True | AstNode::False => BOOL_TYPE,
            AstNode::String => STRING_TYPE,
            AstNode::Table(_) => {
                let table = self.compiler.get_table(node_id);
                let mut field_types = Vec::new();
                let header = self.compiler.get_list(table.header);
                let expected_columns = match self.types[expected.get()] {
                    Type::Table(table_id) => self.table_types[table_id.get()].clone(),
                    _ => Vec::new(),
                };

                for (col_index, one_head) in header.items.iter().enumerate() {
                    let expected_column = expected_columns
                        .iter()
                        .find(|(name, _)| {
                            self.compiler.get_span_contents(*name)
                                == self.compiler.get_span_contents(*one_head)
                        })
                        .map_or(TOP_TYPE, |(_, ty)| *ty);
                    let mut col_types = HashSet::new();
                    for row in table.cols[col_index].iter() {
                        self.typecheck_expr(*row, expected_column);
                        col_types.insert(self.type_id_of(*row));
                    }
                    let column_type = if col_types.is_empty() && expected_column != TOP_TYPE {
                        expected_column
                    } else {
                        self.create_oneof(col_types)
                    };
                    field_types.push((*one_head, column_type));
                }
                field_types.sort_by_cached_key(|(name, _)| self.compiler.get_span_contents(*name));

                self.table_types.push(field_types);
                self.push_type(Type::Table(TableTypeId::new(self.table_types.len() - 1)))
            }
            AstNode::List(_) => {
                let items = self.compiler.get_list(node_id);
                let expected_elem = self.extract_elem_type(expected).unwrap_or(TOP_TYPE);
                let mut item_types = HashSet::new();
                let mut is_all_list_of_records = true;
                // TODO infer a union type instead
                if let Some(first_id) = items.items.first() {
                    self.typecheck_expr(*first_id, expected_elem);
                    let first_type = self.type_of(*first_id);
                    if !matches!(first_type, Type::Record(_)) {
                        is_all_list_of_records = false;
                    }
                    item_types.insert(self.type_id_of(*first_id));

                    let mut all_numbers = self.is_type_compatible(first_type, Type::Number);
                    let mut all_same = true;

                    for item_id in items.items.iter().skip(1) {
                        self.typecheck_expr(*item_id, expected_elem);
                        let item_type = self.type_of(*item_id);
                        if !matches!(item_type, Type::Record(_)) {
                            is_all_list_of_records = false;
                        }

                        if all_numbers && !self.is_type_compatible(item_type, Type::Number) {
                            all_numbers = false;
                        }

                        if all_same && item_type != first_type {
                            all_same = false;
                        }
                        item_types.insert(self.type_id_of(*item_id));
                    }

                    let elem_type = if all_same {
                        self.type_id_of(*first_id)
                    } else if all_numbers {
                        NUMBER_TYPE
                    } else if is_all_list_of_records {
                        self.join_record_types(item_types)
                    } else {
                        self.create_oneof(item_types)
                    };
                    self.push_type(Type::List(elem_type))
                } else if matches!(self.types[expected.get()], Type::List(_)) {
                    expected
                } else {
                    LIST_ANY_TYPE
                }
            }
            AstNode::Record(_) => {
                let pairs = &self.compiler.get_record(node_id).pairs;
                let mut field_types = pairs
                    .iter()
                    .map(|(name, value)| (*name, self.typecheck_expr(*value, TOP_TYPE)))
                    .collect::<Vec<_>>();
                field_types.sort_by_cached_key(|(name, _)| self.compiler.get_span_contents(*name));

                self.record_types.push(field_types);
                self.push_type(Type::Record(RecordTypeId::new(self.record_types.len() - 1)))
            }
            AstNode::Pipeline(pipeline_id) => {
                let pipeline = &self.compiler.pipelines[pipeline_id.get()];
                let expressions = pipeline.get_expressions();
                let mut input = NOTHING_TYPE;
                for (index, inner) in expressions.iter().enumerate() {
                    let inner_expected = if index + 1 == expressions.len() {
                        expected
                    } else {
                        TOP_TYPE
                    };
                    input = self.typecheck_expr_with_input(*inner, inner_expected, input);
                }

                // pipeline type is the type of the last expression, since blocks
                // by themselves aren't supposed to be typed
                expressions.last().map_or(NONE_TYPE, |_| input)
            }
            AstNode::PipeElement {
                expr,
                redirection: _,
            } => self.typecheck_expr_with_input(expr, expected, pipeline_input),
            AstNode::Closure { params, block } => {
                // TODO: input/output types
                if let Some(params_node_id) = params {
                    self.typecheck_node(params_node_id);
                }

                self.typecheck_node(block);
                CLOSURE_TYPE
            }
            AstNode::StringInterp(string_interp) => {
                let string_interp = &self.compiler.string_interps[string_interp.get()];
                for part in &string_interp.parts {
                    self.typecheck_expr(*part, TOP_TYPE);
                }
                STRING_TYPE
            }
            AstNode::BinaryOp { lhs, op, rhs } => self.typecheck_binary_op(lhs, op, rhs),
            AstNode::Variable => {
                let var_id = self
                    .compiler
                    .var_resolution
                    .get(&node_id)
                    .expect("missing resolved variable");

                self.variable_types[var_id.get()]
            }
            AstNode::If {
                condition,
                then_block,
                else_block,
            } => {
                self.typecheck_expr(condition, BOOL_TYPE);

                let then_type_id = self.typecheck_block(then_block, expected);

                if let Some(else_blk) = else_block {
                    let else_type_id =
                        if let AstNode::Block(_) = self.compiler.ast_nodes[else_blk.get()] {
                            self.typecheck_block(else_blk, expected)
                        } else {
                            self.typecheck_expr(else_blk, expected)
                        };
                    let mut types = HashSet::new();
                    types.insert(then_type_id);
                    types.insert(else_type_id);
                    self.create_oneof(types)
                } else if then_type_id != NONE_TYPE {
                    // If the then-block is not a statement, then the
                    // resulting type is OneOf(Nothing, then_type)
                    let mut types = HashSet::new();
                    types.insert(then_type_id);
                    types.insert(NONE_TYPE);
                    self.create_oneof(types)
                } else {
                    NONE_TYPE
                }
            }
            AstNode::Call(_) => {
                let parts = self.compiler.get_call(node_id).parts.clone();
                self.typecheck_call(&parts, node_id, pipeline_input)
            }
            AstNode::Match(_) => {
                let match_node = self.compiler.get_match(node_id);
                // Check all the output types of match
                let output_types =
                    self.typecheck_match(&match_node.target, &match_node.match_arms, expected);
                if output_types.is_empty() {
                    NOTHING_TYPE
                } else {
                    self.create_oneof(output_types)
                }
            }
            _ => {
                self.error(
                    format!(
                        "Expected an expression to typecheck, got '{:?}'",
                        self.compiler.ast_nodes[node_id.get()]
                    ),
                    node_id,
                );
                ERROR_TYPE
            }
        };
        self.set_node_type_id(node_id, ty_id);

        // Using self.errors.len() == error_count
        // to make sure that typechecker doesn't report duplicate errors.
        // Because some errors maybe produced in recursive call.
        if !self.constrain_subtype(ty_id, expected) && self.errors.len() == error_count {
            self.error(
                format!(
                    "Expected {}, got {}",
                    self.type_to_string(expected),
                    self.type_to_string(ty_id)
                ),
                node_id,
            );
        }

        ty_id
    }

    fn join_record_types(&mut self, types: HashSet<TypeId>) -> TypeId {
        let record_count = types.len();
        let mut common_fields = HashMap::<&[u8], (NodeId, Vec<TypeId>)>::new();

        for ty in types {
            let Type::Record(record_id) = self.types[ty.get()] else {
                unreachable!("merge_list_of_record_types only accepts record types")
            };
            for (name, ty) in &self.record_types[record_id.get()] {
                common_fields
                    .entry(self.compiler.get_span_contents(*name))
                    .and_modify(|(_, types)| types.push(*ty))
                    .or_insert((*name, vec![*ty]));
            }
        }

        let mut fields = common_fields
            .into_values()
            .filter(|(_, types)| types.len() == record_count)
            .map(|(name, types)| (name, self.create_oneof(types.into_iter().collect())))
            .collect::<Vec<_>>();
        fields.sort_by_cached_key(|(name, _)| self.compiler.get_span_contents(*name));

        let record_id = RecordTypeId::new(self.record_types.len());
        self.record_types.push(fields);
        self.push_type(Type::Record(record_id))
    }

    fn is_expr(&mut self, node_id: NodeId) -> bool {
        matches!(
            self.compiler.ast_nodes[node_id.get()],
            AstNode::Null
                | AstNode::Int
                | AstNode::Float
                | AstNode::True
                | AstNode::False
                | AstNode::String
                | AstNode::Variable
                | AstNode::List(_)
                | AstNode::Record(_)
                | AstNode::Table(_)
                | AstNode::Pipeline(_)
                | AstNode::Closure { .. }
                | AstNode::BinaryOp { .. }
                | AstNode::If { .. }
                | AstNode::Call(_)
                | AstNode::Match(_)
                | AstNode::StringInterp(_)
        )
    }

    fn typecheck_match(
        &mut self,
        target: &NodeId,
        match_arms: &Vec<(NodeId, NodeId)>,
        expected: TypeId,
    ) -> HashSet<TypeId> {
        self.typecheck_expr(*target, TOP_TYPE);

        let mut output_types = HashSet::new();
        // typecheck each node
        let target_id = self.type_id_of(*target);
        for (match_node, result_node) in match_arms {
            self.typecheck_node(*match_node);
            self.typecheck_expr(*result_node, expected);

            let match_id = self.type_id_of(*match_node);
            match (self.type_of(*target), self.type_of(*match_node)) {
                // First is of type Any which will always match
                (Type::Any, _) => {
                    self.add_resolved_types(&mut output_types, &self.type_id_of(*result_node));
                }
                // Same as above but for second
                (_, Type::Any) => {
                    self.add_resolved_types(&mut output_types, &self.type_id_of(*result_node));
                }
                // the second is one of the possible types of the first
                (Type::OneOf(id), _) if self.oneof_types[id.get()].contains(&match_id) => {
                    self.add_resolved_types(&mut output_types, &self.type_id_of(*result_node));
                }
                // the first is one of the possible types of the second
                (_, Type::OneOf(id)) if self.oneof_types[id.get()].contains(&target_id) => {
                    self.add_resolved_types(&mut output_types, &self.type_id_of(*result_node));
                }
                // the both the target and the one matched against are
                // oneof<many types> then we need to check if they have any type in common
                (Type::OneOf(id1), Type::OneOf(id2)) => {
                    if self.oneof_types[id1.get()]
                        .intersection(&self.oneof_types[id2.get()])
                        .count()
                        != 0
                    {
                        self.add_resolved_types(&mut output_types, &self.type_id_of(*result_node));
                    } else {
                        self.error("The target to be matched against and the possible types of the matched arm are completely disjoint", *match_node);
                    }
                }
                // Check if the two types can be matched
                (target_id, match_id) if self.is_type_compatible(target_id, match_id) => {
                    self.add_resolved_types(&mut output_types, &self.type_id_of(*result_node));
                }
                _ => {
                    self.error("The types do not match", *match_node);
                }
            }
        }
        output_types
    }

    fn typecheck_binary_op(&mut self, lhs: NodeId, op: NodeId, rhs: NodeId) -> TypeId {
        self.set_node_type_id(op, FORBIDDEN_TYPE);

        // TODO: better error messages for type mismatches, the previous messages were better
        match self.compiler.ast_nodes[op.get()] {
            AstNode::Equal | AstNode::NotEqual => {
                let lhs_ty = self.typecheck_expr(lhs, TOP_TYPE);
                let rhs_ty = self.typecheck_expr(rhs, TOP_TYPE);
                if !(self.is_subtype(lhs_ty, rhs_ty)
                    || self.is_subtype(rhs_ty, lhs_ty)
                    || (self.is_subtype(lhs_ty, NUMBER_TYPE)
                        && self.is_subtype(rhs_ty, NUMBER_TYPE)))
                {
                    self.binary_op_err("incompatible types for equal", lhs, op, rhs);
                }
                BOOL_TYPE
            }
            AstNode::LessThan
            | AstNode::GreaterThan
            | AstNode::LessThanOrEqual
            | AstNode::GreaterThanOrEqual => {
                self.typecheck_expr(lhs, NUMBER_TYPE);
                self.typecheck_expr(rhs, NUMBER_TYPE);
                BOOL_TYPE
            }
            AstNode::Minus
            | AstNode::Multiply
            | AstNode::Divide
            | AstNode::FloorDiv
            | AstNode::Modulo
            | AstNode::Pow => {
                let lhs_ty = self.typecheck_expr(lhs, NUMBER_TYPE);
                let rhs_ty = self.typecheck_expr(rhs, NUMBER_TYPE);

                match (self.types[lhs_ty.get()], self.types[rhs_ty.get()]) {
                    (Type::Int, Type::Int) => INT_TYPE,
                    (Type::Int, Type::Float) => FLOAT_TYPE,
                    (Type::Float, Type::Int) => FLOAT_TYPE,
                    (Type::Float, Type::Float) => FLOAT_TYPE,
                    _ => NUMBER_TYPE,
                }
            }
            AstNode::RegexMatch | AstNode::NotRegexMatch => {
                self.typecheck_expr(lhs, STRING_TYPE);
                self.typecheck_expr(rhs, STRING_TYPE);
                BOOL_TYPE
            }
            AstNode::In => {
                let rhs_type = self.typecheck_expr(rhs, TOP_TYPE);
                match self.types[rhs_type.get()] {
                    Type::String => {
                        self.typecheck_expr(lhs, STRING_TYPE);
                        BOOL_TYPE
                    }
                    Type::List(elem_ty) => {
                        self.typecheck_expr(lhs, elem_ty);
                        BOOL_TYPE
                    }
                    Type::Any | Type::Bottom => {
                        self.typecheck_expr(lhs, TOP_TYPE);
                        BOOL_TYPE
                    }
                    _ => {
                        self.binary_op_err("list/string operation", lhs, op, rhs);
                        ERROR_TYPE
                    }
                }
            }
            AstNode::And | AstNode::Xor | AstNode::Or => {
                self.typecheck_expr(lhs, BOOL_TYPE);
                self.typecheck_expr(rhs, BOOL_TYPE);
                BOOL_TYPE
            }
            AstNode::Plus => {
                let mut types = HashSet::new();
                types.insert(STRING_TYPE);
                types.insert(NUMBER_TYPE);
                let common_ty = self.create_oneof(types);

                let lhs_ty = self.typecheck_expr(lhs, common_ty);
                let lhs_bottom = self.is_subtype(lhs_ty, BOTTOM_TYPE);
                if !lhs_bottom && self.is_subtype(lhs_ty, STRING_TYPE) {
                    self.typecheck_expr(rhs, STRING_TYPE);
                    STRING_TYPE
                } else if !lhs_bottom && self.is_subtype(lhs_ty, NUMBER_TYPE) {
                    let rhs_ty = self.typecheck_expr(rhs, NUMBER_TYPE);
                    self.numeric_op_type(lhs_ty, rhs_ty)
                } else {
                    let rhs_ty = self.typecheck_expr(rhs, common_ty);
                    let rhs_bottom = self.is_subtype(rhs_ty, BOTTOM_TYPE);
                    if !rhs_bottom && self.is_subtype(rhs_ty, STRING_TYPE) {
                        if !self.constrain_subtype(lhs_ty, STRING_TYPE) {
                            self.error(
                                format!("Expected string, got {}", self.type_to_string(lhs_ty)),
                                lhs,
                            );
                        }
                        STRING_TYPE
                    } else if !rhs_bottom && self.is_subtype(rhs_ty, NUMBER_TYPE) {
                        if !self.constrain_subtype(lhs_ty, NUMBER_TYPE) {
                            self.error(
                                format!("Expected number, got {}", self.type_to_string(lhs_ty)),
                                lhs,
                            );
                        }
                        self.numeric_op_type(lhs_ty, rhs_ty)
                    } else if lhs_bottom && rhs_bottom {
                        common_ty
                    } else {
                        ERROR_TYPE
                    }
                }
            }
            AstNode::Append => {
                // TODO cache these two types
                let top_list = self.push_type(Type::List(TOP_TYPE));
                let bottom_list = self.push_type(Type::List(BOTTOM_TYPE));

                let res_var = self.new_typevar(bottom_list, top_list);
                let res_type = self.push_type(Type::Var(res_var));
                let lhs_type = self.typecheck_expr(lhs, res_type);
                let rhs_type = self.typecheck_expr(rhs, res_type);

                if self.is_subtype(lhs_type, LIST_ANY_TYPE)
                    && self.is_subtype(rhs_type, LIST_ANY_TYPE)
                {
                    res_type
                } else {
                    self.binary_op_err("append", lhs, op, rhs);
                    ERROR_TYPE
                }
            }
            AstNode::Assignment
            | AstNode::AddAssignment
            | AstNode::SubtractAssignment
            | AstNode::MultiplyAssignment
            | AstNode::DivideAssignment
            | AstNode::AppendAssignment => {
                // TODO: actually check if operands are right for operator
                self.typecheck_expr(lhs, TOP_TYPE);
                self.typecheck_expr(rhs, TOP_TYPE);
                NONE_TYPE
            }
            _ => panic!("internal error: unsupported node passed as binary op: {op:?}"),
        }
    }

    fn numeric_op_type(&self, lhs: TypeId, rhs: TypeId) -> TypeId {
        match (self.types[lhs.get()], self.types[rhs.get()]) {
            (Type::Int, Type::Int) => INT_TYPE,
            (Type::Int, Type::Float) => FLOAT_TYPE,
            (Type::Float, Type::Int) => FLOAT_TYPE,
            (Type::Float, Type::Float) => FLOAT_TYPE,
            _ => NUMBER_TYPE,
        }
    }

    fn typecheck_def(
        &mut self,
        name: NodeId,
        params: NodeId,
        in_out_types: Option<NodeId>,
        block: NodeId,
        node_id: NodeId,
    ) {
        let in_out_types = in_out_types
            .map(|ty| {
                self.compiler
                    .get_in_out_types(ty)
                    .nodes
                    .iter()
                    .map(|ty| {
                        let AstNode::InOutType(in_ty, out_ty) = self.compiler.get_node(*ty) else {
                            panic!("internal error: return type is not a return type");
                        };
                        InOutType {
                            in_type: self.typecheck_type(*in_ty),
                            out_type: self.typecheck_type(*out_ty),
                        }
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        self.typecheck_node(params);
        self.typecheck_node(block);
        self.set_node_type_id(node_id, NONE_TYPE);

        // set input/output types for the command
        let decl_id = self
            .compiler
            .decl_resolution
            .get(&name)
            .expect("missing declared decl");

        if in_out_types.is_empty() {
            self.decl_types[decl_id.get()] = vec![InOutType {
                in_type: ANY_TYPE,
                out_type: self.type_id_of(block),
            }];
        } else {
            let block_out_type = self.type_id_of(block);
            let declared_outputs = in_out_types
                .iter()
                .map(|io| io.out_type)
                .collect::<HashSet<_>>();
            let declared_output = self.create_oneof(declared_outputs);
            let in_out_type_matched = self.constrain_subtype(block_out_type, declared_output);
            if !in_out_type_matched {
                self.error(
                    format!(
                        "Block output type `{}` does not match any of the declared output types: `{}`",
                        self.type_to_string(block_out_type),
                        in_out_types
                            .iter()
                            .map(|io| self.type_to_string(io.out_type))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                    block,
                );
            }
            self.decl_types[decl_id.get()] = in_out_types;
        }
    }

    fn typecheck_alias(&mut self, new_name: NodeId, old_name: NodeId, node_id: NodeId) {
        self.set_node_type_id(node_id, NONE_TYPE);

        // set input/output types for the command
        let decl_id_new = self
            .compiler
            .decl_resolution
            .get(&new_name)
            .expect("missing declared new name for alias");

        let decl_id_old = self.compiler.decl_resolution.get(&old_name);

        self.decl_types[decl_id_new.get()] = decl_id_old.map_or(
            vec![InOutType {
                in_type: ANY_TYPE,
                out_type: BYTE_STREAM_TYPE,
            }],
            |decl_id| self.decl_types[decl_id.get()].clone(),
        );
    }

    fn check_arg_type(&mut self, arg: NodeId, expected: TypeId) {
        if matches!(self.compiler.ast_nodes[arg.get()], AstNode::Name) {
            self.set_node_type_id(arg, STRING_TYPE);
            if !self.constrain_subtype(STRING_TYPE, expected) {
                self.error(
                    format!("Expected {}, got string", self.type_to_string(expected)),
                    arg,
                );
            }
        } else {
            self.typecheck_expr(arg, expected);
        }
    }

    fn typecheck_arg(
        &mut self,
        resolved_arg: &ResolvedArg,
        type_substs: &HashMap<TypeDeclId, TypeVarId>,
    ) {
        match resolved_arg {
            ResolvedArg::RequiedPosParam { param, value } => match param {
                ResolvedParam::Custom(param) => {
                    let expected = self.type_id_of(*param);
                    let expected = self.subst(expected, type_substs);
                    self.check_arg_type(*value, expected);
                }
                ResolvedParam::Builtin(_param) => {
                    todo!("builtin param typechecking not implemented yet");
                }
            },
            ResolvedArg::FlagParam { param, value }
            | ResolvedArg::OptionalPosParam { param, value } => match param {
                ResolvedParam::Custom(param) => {
                    let expected = self.type_id_of(*param);
                    let expected = self.subst(expected, type_substs);
                    if let Some(value) = value {
                        self.check_arg_type(*value, expected);
                    }
                }
                ResolvedParam::Builtin(_param) => {
                    todo!("builtin param typechecking not implemented yet");
                }
            },
            ResolvedArg::RestParam { param, values } => match param {
                ResolvedParam::Custom(param) => {
                    let expected = self.type_id_of(*param);
                    let expected = self.subst(expected, type_substs);
                    for value in values {
                        self.check_arg_type(*value, expected);
                    }
                }
                ResolvedParam::Builtin(_param) => {
                    todo!("builtin param typechecking not implemented yet");
                }
            },
            ResolvedArg::SwitchFlagParam { .. } => {}
        }
    }
    fn typecheck_call(
        &mut self,
        parts: &[NodeId],
        node_id: NodeId,
        pipeline_input: TypeId,
    ) -> TypeId {
        if let Some(call_resolution) = self.compiler.call_resolution.get(&node_id) {
            let Decl::Custom(decl_id) = call_resolution.decl_id else {
                unimplemented!("doesn't implement for bulit in id yet")
            };
            let decl_info = call_resolution.get_custom_decl_info(self.compiler);

            let pipeline_input = self.call_evidence(pipeline_input);
            let mut signatures = self.decl_types[decl_id.get()].clone();
            for io in &mut signatures {
                io.in_type = self.call_evidence(io.in_type);
                io.out_type = self.call_evidence(io.out_type);
            }
            let mut out_types = HashSet::new();
            if decl_info.type_params.is_none() {
                // Concrete calls need neither fresh variables nor solver checkpoints.
                for io in signatures {
                    if self.is_subtype(pipeline_input, io.in_type) {
                        out_types.insert(io.out_type);
                    }
                }
                if !out_types.is_empty() {
                    for arg in &call_resolution.resolved {
                        self.typecheck_arg(arg, &HashMap::new());
                    }
                }
            } else {
                // Evaluate each argument once, before opening any candidate-local inference
                // scope. Nested calls finish their own inference before we use their types.
                let args = self.call_arg_types(&call_resolution.resolved);
                for io in signatures {
                    let first_var = self.type_vars.len();
                    let first_type = self.types.len();
                    debug_assert!(self.call_inference.is_none());
                    self.call_inference = Some(CallInference {
                        first_var,
                        ambiguous: false,
                    });
                    let substs = self.instantiate_type_params(decl_info.type_params);
                    let input = self.subst(io.in_type, &substs);
                    let input_matches = self.constrain_subtype(pipeline_input, input);
                    let mut mismatches = Vec::new();
                    if input_matches {
                        for &(arg, declared, actual) in &args {
                            let expected = self.subst(declared, &substs);
                            if !self.constrain_subtype(actual, expected) {
                                mismatches.push((arg, expected, actual));
                            }
                        }
                    }
                    let output = self.subst(io.out_type, &substs);
                    let ambiguous = self.call_inference.as_ref().unwrap().ambiguous;
                    self.finish_call_inference(first_var, first_type);
                    if input_matches {
                        if ambiguous {
                            self.error(
                                "Cannot infer generic call unambiguously through union alternatives; output uses conservative upper bounds",
                                node_id,
                            );
                        }
                        // Do not prune input-compatible signatures using arguments: that
                        // would silently narrow ambiguous outputs and hide mismatches.
                        out_types.insert(output);
                        for (arg, expected, actual) in mismatches {
                            self.error(
                                format!(
                                    "Expected {}, got {}",
                                    self.type_to_string(expected),
                                    self.type_to_string(actual),
                                ),
                                arg,
                            );
                        }
                    }
                }
            }

            if out_types.is_empty() {
                self.error(
                    format!(
                        "Pipeline input type `{}` does not match any of the command input types: `{}`",
                        self.type_to_string(pipeline_input),
                        self.decl_types[decl_id.get()]
                            .iter()
                            .map(|io| self.type_to_string(io.in_type))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                    node_id,
                );
                ERROR_TYPE
            } else {
                self.create_oneof(out_types)
            }
        } else {
            // external call
            for part in &parts[1..] {
                if matches!(self.compiler.ast_nodes[part.get()], AstNode::Name) {
                    self.set_node_type_id(*part, STRING_TYPE);
                } else {
                    self.typecheck_expr(*part, TOP_TYPE);
                }
            }

            BYTE_STREAM_TYPE
        }
    }

    /// Freeze evidence from variables created outside this candidate, e.g. by `++`.
    /// Their lower bounds are the inferred value types chosen by the final sweep;
    /// using upper bounds would discard known element types (list<int> -> list<top>).
    /// This traverses only the referenced type graph, allocates resolved composites
    /// as needed, and never changes an existing variable's bounds or type slots.
    fn call_evidence(&mut self, ty: TypeId) -> TypeId {
        if self.type_vars.is_empty() {
            ty
        } else {
            debug_assert!(self.call_inference.is_none());
            self.eliminate_type_vars(ty, TypeVarId::ZERO, true)
        }
    }

    /// Infer argument expressions once for generic calls; constraints are then replayed
    /// against each candidate's fresh parameter types, not against one chosen signature.
    fn call_arg_types(&mut self, args: &[ResolvedArg]) -> Vec<(NodeId, TypeId, TypeId)> {
        let mut result = Vec::new();
        for arg in args {
            let (param, values) = match arg {
                ResolvedArg::RequiedPosParam { param, value } => (param, vec![*value]),
                ResolvedArg::FlagParam { param, value }
                | ResolvedArg::OptionalPosParam { param, value } => {
                    (param, value.iter().copied().collect())
                }
                ResolvedArg::RestParam { param, values } => (param, values.clone()),
                ResolvedArg::SwitchFlagParam { .. } => continue,
            };
            let ResolvedParam::Custom(param) = param else {
                todo!("builtin param typechecking not implemented yet");
            };
            let expected = self.call_evidence(self.type_id_of(*param));
            for value in values {
                self.check_arg_type(value, TOP_TYPE);
                let actual = self.call_evidence(self.type_id_of(value));
                result.push((value, expected, actual));
            }
        }
        result
    }

    /// Close a candidate-local inference scope without rolling back any type arenas.
    /// All new Var slots (including those from failed candidates) are materialized
    /// before their variables are released. Composite types keep valid, stable IDs.
    /// No node/argument is checked while this scope is open. Boundary evidence has
    /// already resolved older variables, so constraints only touch fresh variables
    /// and no older inference state needs to be copied.
    fn finish_call_inference(&mut self, first_var: usize, first_type: usize) {
        let ambiguous = self
            .call_inference
            .take()
            .is_some_and(|scope| scope.ambiguous);
        for i in first_var..self.type_vars.len() {
            if ambiguous || self.type_vars[i].lower_bound == BOTTOM_TYPE {
                // No evidence is not evidence of an impossible result. Preserve a
                // conservative upper bound instead of leaking bottom into the output.
                self.type_vars[i].lower_bound = self.type_vars[i].upper_bound;
            }
        }
        let end = self.types.len();
        for i in first_type..end {
            if matches!(self.types[i], Type::Var(_)) {
                let solved =
                    self.eliminate_type_vars(TypeId::new(i), TypeVarId::new(first_var), true);
                self.types[i] = self.types[solved.get()];
            }
        }
        self.type_vars.truncate(first_var);
    }

    fn instantiate_type_params(
        &mut self,
        type_params: Option<NodeId>,
    ) -> HashMap<TypeDeclId, TypeVarId> {
        let mut type_substs = HashMap::new();
        if let Some(type_params) = type_params {
            for type_param in &self.compiler.get_params(type_params).nodes {
                let type_decl_id = self.compiler.type_resolution[type_param];
                let var = self.new_typevar(BOTTOM_TYPE, TOP_TYPE);
                type_substs.insert(type_decl_id, var);
            }
        }
        type_substs
    }

    fn typecheck_let(
        &mut self,
        variable_name: NodeId,
        ty: Option<NodeId>,
        initializer: NodeId,
        node_id: NodeId,
    ) {
        let type_id = if let Some(ty) = ty {
            let ty_id = self.typecheck_type(ty);
            self.typecheck_expr(initializer, ty_id);
            ty_id
        } else {
            self.typecheck_expr(initializer, TOP_TYPE)
        };

        let var_id = self
            .compiler
            .var_resolution
            .get(&variable_name)
            .expect("missing declared variable");

        self.variable_types[var_id.get()] = type_id;
        self.set_node_type_id(variable_name, type_id);
        self.set_node_type_id(node_id, NONE_TYPE);
    }

    fn typecheck_type(&mut self, node_id: NodeId) -> TypeId {
        let ty_id = match self.compiler.ast_nodes[node_id.get()] {
            AstNode::Type {
                name,
                args,
                optional,
            } => self.typecheck_type_ref(name, args, optional),
            AstNode::RecordType {
                fields,
                optional: _, // TODO handle optional record types
            }
            | AstNode::TableType {
                fields,
                optional: _,
            } => {
                let is_record = matches!(
                    self.compiler.ast_nodes[node_id.get()],
                    AstNode::RecordType { .. }
                );
                let field_nodes = self.compiler.get_params(fields);
                let mut fields = field_nodes
                    .nodes
                    .iter()
                    .map(|field| {
                        // TODO: handle default.
                        let AstNode::PosParam {
                            name,
                            ty,
                            custom_completion: _,
                            default: _,
                            is_optional: _,
                        } = self.compiler.get_node(*field)
                        else {
                            panic!("internal error: record field isn't Param");
                        };
                        let ty_id = match ty {
                            Some(ty) => {
                                self.typecheck_type(*ty);
                                self.type_id_of(*ty)
                            }
                            None => ANY_TYPE,
                        };
                        (*name, ty_id)
                    })
                    .collect::<Vec<_>>();
                // Store fields sorted by name
                fields.sort_by_cached_key(|(name, _)| self.compiler.get_span_contents(*name));

                if is_record {
                    self.record_types.push(fields);
                    self.push_type(Type::Record(RecordTypeId::new(self.record_types.len() - 1)))
                } else {
                    self.table_types.push(fields);
                    self.push_type(Type::Table(TableTypeId::new(self.table_types.len() - 1)))
                }
            }
            _ => {
                self.error(
                    format!(
                        "Internal error: expected type, got '{:?}'",
                        self.compiler.ast_nodes[node_id.get()]
                    ),
                    node_id,
                );
                ERROR_TYPE
            }
        };
        self.set_node_type_id(node_id, ty_id);
        ty_id
    }

    fn typecheck_type_ref(
        &mut self,
        name_id: NodeId,
        args_id: Option<NodeId>,
        _optional: bool,
    ) -> TypeId {
        let name = self.compiler.get_span_contents(name_id);

        // taken from parse_shape_name() in Nushell:
        match name {
            b"any" => ANY_TYPE,
            // b"binary" => SyntaxShape::Binary,
            // b"block" => // not possible to pass blocks
            b"list" => {
                if let Some(args_id) = args_id {
                    self.typecheck_node(args_id);

                    if let AstNode::TypeArgs(_) = self.compiler.get_node(args_id) {
                        let args = &self.compiler.get_type_args(args_id).args;
                        if args.len() > 1 {
                            let types =
                                String::from_utf8_lossy(self.compiler.get_span_contents(args_id));
                            self.error(format!("list must have only one type argument (to allow selection of types, use oneof{} -- WIP)", types), args_id);
                            self.push_type(Type::List(UNKNOWN_TYPE))
                        } else if args.is_empty() {
                            self.error("list must have one type argument", args_id);
                            self.push_type(Type::List(UNKNOWN_TYPE))
                        } else {
                            let args_ty_id = self.type_id_of(args[0]);
                            self.push_type(Type::List(args_ty_id))
                        }
                    } else {
                        panic!("args are not args");
                    }
                } else {
                    LIST_ANY_TYPE
                }
            }
            b"oneof" => {
                if let Some(args_id) = args_id {
                    self.typecheck_node(args_id);
                    if let AstNode::TypeArgs(_) = self.compiler.get_node(args_id) {
                        let args = &self.compiler.get_type_args(args_id).args;
                        if args.len() > 1 {
                            let oneof_types: HashSet<TypeId> =
                                args.iter().map(|arg| self.type_id_of(*arg)).collect();
                            self.oneof_types.push(oneof_types);
                            self.push_type(Type::OneOf(OneOfId::new(self.oneof_types.len() - 1)))
                        } else if args.is_empty() {
                            self.error("oneof must have atleast one type argument", args_id);
                            self.push_type(Type::Unknown)
                        } else {
                            // oneof<xyz> == xyz
                            let args_ty = self.type_of(args[0]);
                            self.push_type(args_ty)
                        }
                    } else {
                        panic!("args are not args");
                    }
                } else {
                    self.error("oneof must have type arguments", name_id);
                    self.push_type(Type::Unknown)
                }
            }
            b"bool" => BOOL_TYPE,
            // b"cell-path" => SyntaxShape::CellPath,
            b"closure" => CLOSURE_TYPE, //FIXME: Closures should have known output types
            // b"datetime" => SyntaxShape::DateTime,
            // b"directory" => SyntaxShape::Directory,
            // b"duration" => SyntaxShape::Duration,
            // b"error" => SyntaxShape::Error,
            b"float" => FLOAT_TYPE,
            // b"filesize" => SyntaxShape::Filesize,
            // b"glob" => SyntaxShape::GlobPattern,
            b"int" => INT_TYPE,
            // _ if bytes.starts_with(b"list") => parse_list_shape(working_set, bytes, span, use_loc),
            b"nothing" => NOTHING_TYPE,
            b"number" => NUMBER_TYPE,
            // b"path" => SyntaxShape::Filepath,
            // b"range" => SyntaxShape::Range,
            // _ if bytes.starts_with(b"record") => {
            //     parse_collection_shape(working_set, bytes, span, use_loc)
            // }
            b"string" => STRING_TYPE,
            // _ if bytes.starts_with(b"table") => {
            //     parse_collection_shape(working_set, bytes, span, use_loc)
            // }
            _ => {
                // if bytes.contains(&b'@') {
                //     // type with completion
                // } else {
                if let Some(type_decl) = self.compiler.type_resolution.get(&name_id) {
                    self.push_type(Type::Ref(*type_decl))
                } else {
                    UNKNOWN_TYPE
                }
                // }
            }
        }
    }

    /// Add a new type and return its ID. To save space, common types are not pushed and their ID is
    /// returned directly.
    fn push_type(&mut self, ty: Type) -> TypeId {
        match ty {
            Type::Unknown => UNKNOWN_TYPE,
            Type::Forbidden => FORBIDDEN_TYPE,
            Type::Error => ERROR_TYPE,
            Type::None => NONE_TYPE,
            Type::Top => TOP_TYPE,
            Type::Bottom => BOTTOM_TYPE,
            Type::Any => ANY_TYPE,
            Type::Number => NUMBER_TYPE,
            Type::Nothing => NOTHING_TYPE,
            Type::Int => INT_TYPE,
            Type::Float => FLOAT_TYPE,
            Type::Bool => BOOL_TYPE,
            Type::String => STRING_TYPE,
            Type::Closure => CLOSURE_TYPE,
            Type::CellPath => CELLPATH_TYPE,
            Type::List(ANY_TYPE) => LIST_ANY_TYPE,
            _ => {
                self.types.push(ty);
                TypeId::new(self.types.len() - 1)
            }
        }
    }

    /// Replace type parameters (universal type variables) with existential type variables that can be solved
    fn subst(&mut self, ty_id: TypeId, substs: &HashMap<TypeDeclId, TypeVarId>) -> TypeId {
        if substs.is_empty() {
            return ty_id;
        }
        match self.types[ty_id.get()] {
            Type::Unknown
            | Type::Forbidden
            | Type::Error
            | Type::None
            | Type::Top
            | Type::Bottom
            | Type::Any
            | Type::Number
            | Type::Nothing
            | Type::Int
            | Type::Float
            | Type::Bool
            | Type::String
            | Type::Binary
            | Type::CellPath
            | Type::Var(_) => ty_id,
            Type::Closure => todo!(),
            Type::List(elem_ty) => {
                let new_elem = self.subst(elem_ty, substs);
                if elem_ty == new_elem {
                    ty_id
                } else {
                    self.push_type(Type::List(new_elem))
                }
            }
            Type::Stream(elem_ty) => {
                let new_elem = self.subst(elem_ty, substs);
                if elem_ty == new_elem {
                    ty_id
                } else {
                    self.push_type(Type::Stream(new_elem))
                }
            }
            Type::Table(table_type_id) => {
                let mut columns = self.table_types[table_type_id.get()].clone();
                for (_, ty) in columns.iter_mut() {
                    *ty = self.subst(*ty, substs);
                }
                self.table_types.push(columns);
                self.push_type(Type::Table(TableTypeId::new(self.table_types.len() - 1)))
            }
            Type::Record(record_type_id) => {
                let mut fields = self.record_types[record_type_id.get()].clone();
                for (_, ty) in fields.iter_mut() {
                    *ty = self.subst(*ty, substs);
                }
                self.record_types.push(fields);
                self.push_type(Type::Record(RecordTypeId::new(self.record_types.len() - 1)))
            }
            Type::OneOf(id) => {
                let orig_types = self.oneof_types[id.get()].clone();
                let mut new_types = HashSet::new();
                for ty in orig_types.iter() {
                    new_types.insert(self.subst(*ty, substs));
                }
                self.oneof_types.push(new_types);
                self.push_type(Type::OneOf(OneOfId::new(self.oneof_types.len() - 1)))
            }
            Type::AllOf(id) => {
                let orig_types = self.allof_types[id.get()].clone();
                let mut new_types = HashSet::new();
                for ty in orig_types.iter() {
                    new_types.insert(self.subst(*ty, substs));
                }
                self.allof_types.push(new_types);
                self.push_type(Type::AllOf(AllOfId::new(self.allof_types.len() - 1)))
            }
            Type::Ref(type_decl_id) => {
                if let Some(var) = substs.get(&type_decl_id) {
                    self.push_type(Type::Var(*var))
                } else {
                    ty_id
                }
            }
        }
    }

    /// Given the type for a list, extract the type of its elements
    fn extract_elem_type(&mut self, list_ty: TypeId) -> Option<TypeId> {
        match self.types[list_ty.get()] {
            Type::List(elem) => Some(elem),
            Type::Top => Some(TOP_TYPE),
            Type::Bottom => Some(BOTTOM_TYPE),
            Type::Any => Some(ANY_TYPE),
            Type::Unknown => Some(UNKNOWN_TYPE),
            _ => None,
        }
    }

    fn set_node_type_id(&mut self, node_id: NodeId, type_id: TypeId) {
        self.node_types[node_id.get()] = type_id;
    }

    fn new_typevar(&mut self, lower_bound: TypeId, upper_bound: TypeId) -> TypeVarId {
        self.type_vars.push(TypeVar {
            lower_bound,
            upper_bound,
        });
        TypeVarId::new(self.type_vars.len() - 1)
    }

    /// Check if `sub` is a subtype of `supe`
    /// Here `sub` means actual/inferred type, `supe` means required/expected type.
    ///
    /// Returns `false` if there is a type mismatch, `true` otherwise
    /// TODO: return a Result with a message about constraints not being solvable or something
    fn constrain_subtype(&mut self, sub_id: TypeId, supe_id: TypeId) -> bool {
        if sub_id == supe_id {
            return true;
        }
        match (self.types[sub_id.get()], self.types[supe_id.get()]) {
            (_, Type::Top | Type::Any | Type::Unknown) => true,
            (Type::Bottom | Type::Any | Type::Unknown, _) => true,
            (Type::Int | Type::Float | Type::Number, Type::Number) => true,
            (Type::List(inner_sub), Type::List(inner_supe)) => {
                self.constrain_subtype(inner_sub, inner_supe)
            }
            (Type::Table(sub_table_id), Type::Table(supe_table_id)) => {
                let sub_columns = self.table_types[sub_table_id.get()].clone();
                let supe_columns = self.table_types[supe_table_id.get()].clone();

                let mut i = 0;
                let mut j = 0;
                // e.g: table<a: int> is not a subtype of table<a: int, b: int>
                if sub_columns.len() < supe_columns.len() {
                    return false;
                }
                // columns are already sorted, so it's safe to check them in order
                while i < sub_columns.len() && j < supe_columns.len() {
                    let (sub_name, sub_ty) = sub_columns[i];
                    let (supe_name, supe_ty) = supe_columns[j];
                    match self
                        .compiler
                        .get_span_contents(sub_name)
                        .cmp(self.compiler.get_span_contents(supe_name))
                    {
                        Ordering::Less => i += 1,
                        Ordering::Greater => return false,
                        Ordering::Equal => {
                            if !self.constrain_subtype(sub_ty, supe_ty) {
                                return false;
                            }
                            i += 1;
                            j += 1;
                        }
                    }
                }

                j == supe_columns.len()
            }
            (Type::Record(sub_rec_id), Type::Record(supe_rec_id)) => {
                let sub_fields = self.record_types[sub_rec_id.get()].clone();
                let supe_fields = self.record_types[supe_rec_id.get()].clone();

                let mut i = 0;
                let mut j = 0;
                // e.g: record<a: int> is not a subtype of record<a: int, b: int>
                if sub_fields.len() < supe_fields.len() {
                    return false;
                }
                // columns are already sorted, so it's safe to check them in order
                while i < sub_fields.len() && j < supe_fields.len() {
                    let (sub_name, sub_ty) = sub_fields[i];
                    let (supe_name, supe_ty) = supe_fields[j];
                    let sub_text = self.compiler.get_span_contents(sub_name);
                    let supe_text = self.compiler.get_span_contents(supe_name);
                    match sub_text.cmp(supe_text) {
                        Ordering::Less => {
                            i += 1;
                        }
                        Ordering::Greater => {
                            // The field is in the supertype but not the subtype
                            return false;
                        }
                        Ordering::Equal => {
                            if !self.constrain_subtype(sub_ty, supe_ty) {
                                return false;
                            }
                            i += 1;
                            j += 1;
                        }
                    }
                }

                j == supe_fields.len()
            }
            (Type::Var(var_id), _) => {
                debug_assert!(
                    self.call_inference
                        .as_ref()
                        .is_none_or(|scope| var_id.get() >= scope.first_var)
                );
                let lb = self.type_vars[var_id.get()].lower_bound;
                let ub = self.type_vars[var_id.get()].upper_bound;
                let mut types = HashSet::new();
                types.insert(ub);
                types.insert(supe_id);
                let new_ub = self.create_allof(types);
                // Prevent forward references/cycles
                let new_ub = self.eliminate_type_vars(new_ub, var_id, true);

                if self.constrain_subtype(lb, new_ub) {
                    let var = self
                        .type_vars
                        .get_mut(var_id.get())
                        .expect("type variable must exist");
                    var.upper_bound = new_ub;
                    true
                } else {
                    false
                }
            }
            (_, Type::Var(var_id)) => {
                debug_assert!(
                    self.call_inference
                        .as_ref()
                        .is_none_or(|scope| var_id.get() >= scope.first_var)
                );
                let lb = self.type_vars[var_id.get()].lower_bound;
                let ub = self.type_vars[var_id.get()].upper_bound;
                let mut types = HashSet::new();
                types.insert(lb);
                types.insert(sub_id);
                let new_lb = self.create_oneof(types);
                // Prevent forward references/cycles
                let new_lb = self.eliminate_type_vars(new_lb, var_id, false);

                if self.constrain_subtype(new_lb, ub) {
                    let var = self
                        .type_vars
                        .get_mut(var_id.get())
                        .expect("type variable must exist");
                    var.lower_bound = new_lb;
                    true
                } else {
                    false
                }
            }
            (Type::OneOf(id), _) => self.oneof_types[id.get()]
                .clone()
                .iter()
                .all(|ty| self.constrain_subtype(*ty, supe_id)),
            (_, Type::OneOf(id)) => {
                let alternatives = self.oneof_types[id.get()].clone();
                if alternatives.iter().any(|ty| self.is_subtype(sub_id, *ty)) {
                    return true;
                }
                let Some(scope) = &self.call_inference else {
                    return false;
                };
                let first_var = TypeVarId::new(scope.first_var);
                // Test only conservative upper bounds, never speculative mutations.
                // One viable arm needs no search; several require a solver we
                // deliberately do not implement. Retain the candidate, diagnose the
                // ambiguity, and widen its outputs rather than falsely pruning it.
                let viable = alternatives
                    .into_iter()
                    .filter(|ty| {
                        let upper = self.eliminate_type_vars(*ty, first_var, false);
                        self.is_subtype(sub_id, upper)
                    })
                    .collect::<Vec<_>>();
                match viable.as_slice() {
                    [] => false,
                    [only] => self.constrain_subtype(sub_id, *only),
                    _ => {
                        self.call_inference.as_mut().unwrap().ambiguous = true;
                        true
                    }
                }
            }
            (sub, supe) if sub == supe => true,
            _ => false,
        }
    }

    /// Check if `sub` is a subtype of `supe`
    /// TODO: reduce duplication between this and constrain_subtype
    fn is_subtype(&self, sub: TypeId, supe: TypeId) -> bool {
        if sub == supe {
            return true;
        }
        match (self.types[sub.get()], self.types[supe.get()]) {
            (_, Type::Top | Type::Any | Type::Unknown) => true,
            (Type::Bottom | Type::Any | Type::Unknown, _) => true,
            (Type::Int | Type::Float | Type::Number, Type::Number) => true,
            (Type::List(inner_sub), Type::List(inner_supe)) => {
                self.is_subtype(inner_sub, inner_supe)
            }
            (Type::Table(sub_table_id), Type::Table(supe_table_id)) => {
                let sub_columns = &self.table_types[sub_table_id.get()];
                let supe_columns = &self.table_types[supe_table_id.get()];

                let mut i = 0;
                let mut j = 0;
                while i < sub_columns.len() && j < supe_columns.len() {
                    let (sub_name, sub_ty) = sub_columns[i];
                    let (supe_name, supe_ty) = supe_columns[j];
                    match self
                        .compiler
                        .get_span_contents(sub_name)
                        .cmp(self.compiler.get_span_contents(supe_name))
                    {
                        Ordering::Less => i += 1,
                        Ordering::Greater => return false,
                        Ordering::Equal => {
                            if !self.is_subtype(sub_ty, supe_ty) {
                                return false;
                            }
                            i += 1;
                            j += 1;
                        }
                    }
                }

                j == supe_columns.len()
            }
            (Type::Record(sub_rec_id), Type::Record(supe_rec_id)) => {
                let sub_fields = self.record_types[sub_rec_id.get()].clone();
                let supe_fields = self.record_types[supe_rec_id.get()].clone();

                let mut i = 0;
                let mut j = 0;
                while i < sub_fields.len() && j < supe_fields.len() {
                    let (sub_name, sub_ty) = sub_fields[i];
                    let (supe_name, supe_ty) = supe_fields[j];
                    let sub_text = self.compiler.get_span_contents(sub_name);
                    let supe_text = self.compiler.get_span_contents(supe_name);
                    match sub_text.cmp(supe_text) {
                        Ordering::Less => {
                            i += 1;
                        }
                        Ordering::Greater => {
                            // The field is in the supertype but not the subtype
                            return false;
                        }
                        Ordering::Equal => {
                            if !self.is_subtype(sub_ty, supe_ty) {
                                return false;
                            }
                            i += 1;
                            j += 1;
                        }
                    }
                }

                j == supe_fields.len()
            }
            (Type::Var(var_id), _) => {
                let var = &self.type_vars[var_id.get()];
                self.is_subtype(var.upper_bound, supe)
            }
            (_, Type::Var(var_id)) => {
                let var = &self.type_vars[var_id.get()];
                self.is_subtype(sub, var.lower_bound)
            }
            (Type::OneOf(id), _) => self.oneof_types[id.get()]
                .clone()
                .iter()
                .all(|ty| self.is_subtype(*ty, supe)),
            (_, Type::OneOf(id)) => self.oneof_types[id.get()]
                .iter()
                .any(|ty| self.is_subtype(sub, *ty)),
            (sub, supe) => sub == supe,
        }
    }

    /// Eliminate all type variables that are greater than or equal to `max_var`
    /// * `use_lower`: If true, replace type variables with their lower bound.
    ///   Otherwise, replace with their upper bound
    fn eliminate_type_vars(
        &mut self,
        ty_id: TypeId,
        max_var: TypeVarId,
        use_lower: bool,
    ) -> TypeId {
        match self.types[ty_id.get()] {
            Type::Unknown
            | Type::Forbidden
            | Type::Error
            | Type::None
            | Type::Top
            | Type::Bottom
            | Type::Any
            | Type::Number
            | Type::Nothing
            | Type::Int
            | Type::Float
            | Type::Bool
            | Type::String
            | Type::Binary
            | Type::CellPath
            | Type::Ref(_) => ty_id,
            Type::Closure => ty_id,
            Type::List(inner_ty) => {
                let new_inner = self.eliminate_type_vars(inner_ty, max_var, use_lower);
                if inner_ty == new_inner {
                    ty_id
                } else {
                    self.push_type(Type::List(new_inner))
                }
            }
            Type::Stream(inner_ty) => {
                let new_inner = self.eliminate_type_vars(inner_ty, max_var, use_lower);
                if inner_ty == new_inner {
                    ty_id
                } else {
                    self.push_type(Type::Stream(new_inner))
                }
            }
            Type::Table(table_type_id) => {
                let mut changed = false;
                let mut columns = self.table_types[table_type_id.get()].clone();
                for (_, ty) in columns.iter_mut() {
                    let res = self.eliminate_type_vars(*ty, max_var, use_lower);
                    if res != *ty {
                        *ty = res;
                        changed = true;
                    }
                }
                if changed {
                    self.table_types.push(columns);
                    self.push_type(Type::Table(TableTypeId::new(self.table_types.len() - 1)))
                } else {
                    ty_id
                }
            }
            Type::Record(record_type_id) => {
                let mut changed = false;
                let mut fields = self.record_types[record_type_id.get()].clone();
                for (_, ty) in fields.iter_mut() {
                    let res = self.eliminate_type_vars(*ty, max_var, use_lower);
                    if res != *ty {
                        *ty = res;
                        changed = true;
                    }
                }
                if changed {
                    self.record_types.push(fields);
                    self.push_type(Type::Record(RecordTypeId::new(self.record_types.len() - 1)))
                } else {
                    ty_id
                }
            }
            Type::OneOf(id) => {
                let orig_types = self.oneof_types[id.get()].clone();
                let mut new_types = HashSet::new();
                for ty in orig_types.iter() {
                    new_types.insert(self.eliminate_type_vars(*ty, max_var, use_lower));
                }
                self.oneof_types.push(new_types);
                self.push_type(Type::OneOf(OneOfId::new(self.oneof_types.len() - 1)))
            }
            Type::AllOf(id) => {
                let orig_types = self.allof_types[id.get()].clone();
                let mut new_types = HashSet::new();
                for ty in orig_types.iter() {
                    new_types.insert(self.eliminate_type_vars(*ty, max_var, use_lower));
                }
                self.allof_types.push(new_types);
                self.push_type(Type::AllOf(AllOfId::new(self.allof_types.len() - 1)))
            }
            Type::Var(var_id) => {
                if var_id.get() < max_var.get() {
                    ty_id
                } else {
                    let var = &self.type_vars[var_id.get()];
                    let repl = if use_lower {
                        var.lower_bound
                    } else {
                        var.upper_bound
                    };
                    self.eliminate_type_vars(repl, max_var, use_lower)
                }
            }
        }
    }

    fn type_to_string(&self, type_id: TypeId) -> String {
        let ty = &self.types[type_id.get()];

        match ty {
            Type::Unknown => "unknown".to_string(),
            Type::Forbidden => "forbidden".to_string(),
            Type::None => "()".to_string(),
            Type::Error => "error".to_string(),
            Type::Top => "top".to_string(),
            Type::Bottom => "bottom".to_string(),
            Type::Any => "any".to_string(),
            Type::Number => "number".to_string(),
            Type::Nothing => "nothing".to_string(),
            Type::Int => "int".to_string(),
            Type::Float => "float".to_string(),
            Type::Bool => "bool".to_string(),
            Type::Binary => "binary".to_string(),
            Type::String => "string".to_string(),
            Type::Closure => "closure".to_string(),
            Type::CellPath => "cell-path".to_string(),
            Type::List(subtype_id) => {
                format!("list<{}>", self.type_to_string(*subtype_id))
            }
            Type::Stream(subtype_id) => {
                format!("stream<{}>", self.type_to_string(*subtype_id))
            }
            Type::Table(id) => {
                let mut fmt = "table<".to_string();
                let columns = &self.table_types[id.get()];
                for (name, ty) in columns {
                    fmt += &String::from_utf8_lossy(self.compiler.get_span_contents(*name));
                    fmt += ": ";
                    fmt += &self.type_to_string(*ty);
                    fmt += ", ";
                }
                if !columns.is_empty() {
                    fmt.pop();
                    fmt.pop();
                }
                fmt.push('>');
                fmt
            }
            Type::Record(id) => {
                let mut fmt = "record<".to_string();
                let types = &self.record_types[id.get()];
                for (name, ty) in types {
                    fmt += &String::from_utf8_lossy(self.compiler.get_span_contents(*name));
                    fmt += ": ";
                    fmt += &self.type_to_string(*ty);
                    fmt += ", ";
                }
                if !types.is_empty() {
                    fmt.pop();
                    fmt.pop();
                }
                fmt.push('>');
                fmt
            }
            Type::OneOf(id) => {
                let mut fmt = "oneof<".to_string();
                let mut types: Vec<_> = self.oneof_types[id.get()]
                    .iter()
                    .map(|ty| self.type_to_string(*ty) + ", ")
                    .collect();
                types.sort();
                for ty in &types {
                    fmt += ty;
                }
                if !types.is_empty() {
                    fmt.pop();
                    fmt.pop();
                }
                fmt.push('>');
                fmt
            }
            Type::AllOf(id) => {
                let mut fmt = "allof<".to_string();
                let mut types: Vec<_> = self.allof_types[id.get()]
                    .iter()
                    .map(|ty| self.type_to_string(*ty) + ", ")
                    .collect();
                types.sort();
                for ty in &types {
                    fmt += ty;
                }
                if !types.is_empty() {
                    fmt.pop();
                    fmt.pop();
                }
                fmt.push('>');
                fmt
            }
            Type::Ref(type_decl_id) => match self.compiler.type_decls[type_decl_id.get()] {
                TypeDecl::Param(name_node) => {
                    String::from_utf8_lossy(self.compiler.get_span_contents(name_node)).to_string()
                }
            },
            Type::Var(type_var_id) => {
                let var = &self.type_vars[type_var_id.get()];
                format!(
                    "{} <: '{} <: {}",
                    self.type_to_string(var.lower_bound),
                    type_var_id.get(),
                    self.type_to_string(var.upper_bound)
                )
            }
        }
    }

    /// Check if one type can be cast to another type
    fn is_type_compatible(&self, lhs: Type, rhs: Type) -> bool {
        match (lhs, rhs) {
            (Type::Int, Type::Number) => true,
            (Type::Float, Type::Number) => true,
            (Type::Number, Type::Int) => true,
            (Type::Number, Type::Float) => true,
            (Type::Any, _) => true,
            (_, Type::Any) => true,
            (Type::Record(lhs_id), Type::Record(rhs_id)) => {
                let lhs_fields = &self.record_types[lhs_id.get()];
                let rhs_fields = &self.record_types[rhs_id.get()];

                let mut l = 0;
                let mut r = 0;
                while l < lhs_fields.len() && r < rhs_fields.len() {
                    let (lhs_name, lhs_ty) = lhs_fields[l];
                    let (rhs_name, rhs_ty) = rhs_fields[r];
                    let lhs_text = self.compiler.get_span_contents(lhs_name);
                    let rhs_text = self.compiler.get_span_contents(rhs_name);
                    match lhs_text.cmp(rhs_text) {
                        Ordering::Less => {
                            l += 1;
                        }
                        Ordering::Greater => {
                            r += 1;
                        }
                        Ordering::Equal => {
                            if !self.is_type_compatible(
                                self.types[lhs_ty.get()],
                                self.types[rhs_ty.get()],
                            ) {
                                return false;
                            }
                            l += 1;
                            r += 1;
                        }
                    }
                }
                true
            }
            _ => lhs == rhs,
        }
    }

    fn error(&mut self, msg: impl Into<String>, node_id: NodeId) {
        self.errors.push(SourceError {
            message: msg.into(),
            node_id,
            severity: Severity::Error,
        })
    }

    fn binary_op_err(&mut self, op_msg: &str, lhs: NodeId, op: NodeId, rhs: NodeId) {
        self.error(
            format!(
                "type mismatch: unsupported {} between {} and {}",
                op_msg,
                self.type_to_string(self.type_id_of(lhs)),
                self.type_to_string(self.type_id_of(rhs)),
            ),
            op,
        );
        self.set_node_type_id(op, ERROR_TYPE);
    }

    fn add_resolved_types(&mut self, types: &mut HashSet<TypeId>, ty: &TypeId) {
        if let Type::OneOf(id) = self.types[ty.get()] {
            types.extend(self.oneof_types[id.get()].clone());
        } else {
            types.insert(*ty);
        }
    }

    /// Use this to create any union types, to ensure that the created union type
    /// is as simple as possible
    fn create_oneof(&mut self, types: HashSet<TypeId>) -> TypeId {
        let mut flattened = HashSet::new();
        for ty_id in types {
            match self.types[ty_id.get()] {
                Type::Top | Type::Any | Type::Unknown => return ty_id,
                Type::Bottom => {}
                Type::OneOf(id) => {
                    flattened.extend(&self.oneof_types[id.get()]);
                }
                _ => {
                    flattened.insert(ty_id);
                }
            }
        }

        if flattened.is_empty() {
            return BOTTOM_TYPE;
        }

        let mut simple_types = HashSet::<TypeId>::new();
        let mut record_fields = HashMap::<&[u8], (NodeId, HashSet<TypeId>)>::new();
        for ty_id in flattened {
            if simple_types.contains(&ty_id) {
                continue;
            }

            let ty = self.types[ty_id.get()];

            if ty == Type::Int && simple_types.contains(&FLOAT_TYPE) {
                simple_types.remove(&FLOAT_TYPE);
                simple_types.insert(NUMBER_TYPE);
                continue;
            }
            if ty == Type::Float && simple_types.contains(&INT_TYPE) {
                simple_types.remove(&INT_TYPE);
                simple_types.insert(NUMBER_TYPE);
                continue;
            }

            match ty {
                Type::Int if simple_types.contains(&FLOAT_TYPE) => {
                    simple_types.remove(&FLOAT_TYPE);
                    simple_types.insert(NUMBER_TYPE);
                }
                Type::Float if simple_types.contains(&INT_TYPE) => {
                    simple_types.remove(&INT_TYPE);
                    simple_types.insert(NUMBER_TYPE);
                }
                Type::Record(rec_ty_id) => {
                    let new_fields = &self.record_types[rec_ty_id.get()];
                    for (name_node, ty) in new_fields.iter() {
                        let name = self.compiler.get_span_contents(*name_node);
                        if let Some((_, types)) = record_fields.get_mut(&name) {
                            types.insert(*ty);
                        } else {
                            let mut types = HashSet::new();
                            types.insert(*ty);
                            record_fields.insert(name, (*name_node, types));
                        }
                    }
                }
                _ => {
                    let mut add = true;
                    let mut remove = HashSet::new();
                    for other_id in simple_types.iter() {
                        if self.is_subtype(ty_id, *other_id) {
                            add = false;
                            break;
                        }
                        if self.is_subtype(*other_id, ty_id) {
                            remove.insert(*other_id);
                        }
                    }

                    if add {
                        simple_types.insert(ty_id);
                        for other in remove {
                            simple_types.remove(&other);
                        }
                    }
                }
            }
        }

        if !record_fields.is_empty() {
            let mut fields = Vec::new();
            for (_, (node, types)) in record_fields.into_iter() {
                fields.push((node, self.create_oneof(types)));
            }
            fields.sort_by_cached_key(|(name_node, _)| self.compiler.get_span_contents(*name_node));

            let rec_ty_id = RecordTypeId::new(self.record_types.len());
            self.record_types.push(fields);
            simple_types.insert(self.push_type(Type::Record(rec_ty_id)));
        }

        if simple_types.len() == 1 {
            *simple_types
                .iter()
                .next()
                .expect("should have exactly 1 element")
        } else {
            self.oneof_types.push(simple_types);
            self.push_type(Type::OneOf(OneOfId::new(self.oneof_types.len() - 1)))
        }
    }

    /// Use this to create any intersection types, to ensure that the created intersection type
    /// is as simple as possible
    fn create_allof(&mut self, types: HashSet<TypeId>) -> TypeId {
        let mut flattened = HashSet::new();
        for ty_id in types {
            match self.types[ty_id.get()] {
                Type::AllOf(id) => {
                    flattened.extend(&self.allof_types[id.get()]);
                }
                _ => {
                    flattened.insert(ty_id);
                }
            }
        }

        if flattened.is_empty() {
            return TOP_TYPE;
        }

        let mut vars = HashMap::<TypeVarId, TypeId>::new();
        let mut refs = HashMap::<TypeDeclId, TypeId>::new();
        let mut simple_type: Option<TypeId> = None;
        let mut list_elems = HashSet::new();
        let mut record_fields = HashMap::<&[u8], (NodeId, HashSet<TypeId>)>::new();
        let mut oneof_ids = Vec::new();
        for ty_id in flattened {
            let ty = self.types[ty_id.get()];

            match ty {
                Type::Any => return ANY_TYPE,
                Type::Unknown => return UNKNOWN_TYPE,
                Type::Top => {}
                Type::Bottom => return BOTTOM_TYPE,
                Type::Var(var_id) => {
                    vars.insert(var_id, ty_id);
                }
                Type::Ref(decl_id) => {
                    refs.insert(decl_id, ty_id);
                }
                Type::List(elem_ty) => {
                    if simple_type.is_some() || !record_fields.is_empty() {
                        return BOTTOM_TYPE;
                    }
                    list_elems.insert(elem_ty);
                }
                Type::Record(rec_ty_id) => {
                    if simple_type.is_some() || !list_elems.is_empty() {
                        return BOTTOM_TYPE;
                    }
                    let new_fields = &self.record_types[rec_ty_id.get()];
                    for (name_node, ty) in new_fields.iter() {
                        let name = self.compiler.get_span_contents(*name_node);
                        if let Some((_, types)) = record_fields.get_mut(&name) {
                            types.insert(*ty);
                        } else {
                            let mut types = HashSet::new();
                            types.insert(*ty);
                            record_fields.insert(name, (*name_node, types));
                        }
                    }
                }
                Type::OneOf(id) => {
                    oneof_ids.push(id);
                }
                _ => {
                    if !list_elems.is_empty() && !record_fields.is_empty() {
                        return BOTTOM_TYPE;
                    }
                    if let Some(other_id) = &simple_type {
                        if self.is_subtype(ty_id, *other_id) {
                            simple_type = Some(ty_id);
                        } else if self.is_subtype(*other_id, ty_id) {
                        } else {
                            return BOTTOM_TYPE;
                        }
                    } else {
                        simple_type = Some(ty_id);
                    }
                }
            }
        }

        let mut res = HashSet::new();
        res.extend(vars.values());
        res.extend(refs.values());

        if let Some(ty) = simple_type {
            res.insert(ty);
        }
        if !list_elems.is_empty() {
            let elem_allof = self.create_allof(list_elems);
            res.insert(self.push_type(Type::List(elem_allof)));
        }
        if !record_fields.is_empty() {
            let mut fields = Vec::new();
            for (_, (node, types)) in record_fields.into_iter() {
                fields.push((node, self.create_oneof(types)));
            }
            fields.sort_by_cached_key(|(name_node, _)| self.compiler.get_span_contents(*name_node));

            let rec_ty_id = RecordTypeId::new(self.record_types.len());
            self.record_types.push(fields);
            res.insert(self.push_type(Type::Record(rec_ty_id)));
        }

        let single_res = if res.is_empty() {
            TOP_TYPE
        } else if res.len() == 1 {
            *res.iter().next().expect("should have exactly 1 element")
        } else {
            self.allof_types.push(res);
            self.push_type(Type::AllOf(AllOfId::new(self.allof_types.len() - 1)))
        };

        if oneof_ids.is_empty() {
            return single_res;
        }

        let mut first_inter = HashSet::new();
        first_inter.insert(single_res);
        let mut inters = vec![first_inter];

        for oneof_id in oneof_ids {
            let mut new_inters = vec![];
            let types = &self.oneof_types[oneof_id.get()];
            for ty in types.iter() {
                for mut inter in inters.clone() {
                    inter.insert(*ty);
                    new_inters.push(inter);
                }
            }
            inters = new_inters;
        }

        let inters = inters
            .into_iter()
            .map(|inter| self.create_allof(inter))
            .collect::<HashSet<_>>();

        self.create_oneof(inters)
    }
}

#[cfg(test)]
mod call_tests {
    use super::*;
    use crate::{lexer::lex, parser::Parser, resolver::Resolver};

    fn check(source: &str, test: impl FnOnce(&Compiler, &Typechecker<'_>)) {
        let mut compiler = Compiler::new();
        compiler.add_file("call-test.nu", source.as_bytes());
        let (tokens, error) = lex(source.as_bytes(), 0);
        assert!(error.is_ok(), "{error:?}");
        compiler = Parser::new(compiler, tokens).parse();
        assert!(compiler.errors.is_empty(), "{}", compiler.display_state());
        let mut resolver = Resolver::new(&compiler);
        resolver.resolve();
        assert!(resolver.errors.is_empty(), "{}", resolver.display_state());
        compiler.merge_name_bindings(resolver.to_name_bindings());
        let mut checker = Typechecker::new(&compiler);
        checker.typecheck();
        // Operator variables may remain, but candidate-local Var slots must not
        // survive the final sweep, including unreachable arena slots.
        if !compiler
            .ast_nodes
            .iter()
            .any(|node| matches!(node, AstNode::Append))
        {
            assert!(checker.type_vars.is_empty());
        }
        assert!(checker.call_inference.is_none());
        assert!(!checker.types.iter().any(|ty| matches!(ty, Type::Var(_))));
        test(&compiler, &checker);
    }

    fn binding(compiler: &Compiler, checker: &Typechecker<'_>, name: &str) -> TypeId {
        let (_, var) = compiler
            .var_resolution
            .iter()
            .find(|(node, _)| compiler.get_span_contents(**node) == name.as_bytes())
            .unwrap_or_else(|| panic!("missing binding {name}"));
        checker.variable_types[var.get()]
    }

    fn errors<'a>(checker: &'a Typechecker<'_>) -> Vec<&'a str> {
        checker.errors.iter().map(|e| e.message.as_str()).collect()
    }

    #[test]
    fn operator_inference_is_resolved_for_generic_and_concrete_pipeline_inputs() {
        check(
            "def f<T> [] : list<T> -> int { 1 }\n\
             def concrete [] : list<int> -> string { \"ok\" }\n\
             let x = [1] ++ [2]\nlet y = $x | f\n\
             let z = $x | concrete\nlet again = $x | f",
            |c, tc| {
                assert!(tc.errors.is_empty(), "{:?}", errors(tc));
                assert_eq!(tc.type_to_string(binding(c, tc, "x")), "list<int>");
                assert_eq!(tc.type_to_string(binding(c, tc, "y")), "int");
                assert_eq!(tc.type_to_string(binding(c, tc, "z")), "string");
                assert_eq!(tc.type_to_string(binding(c, tc, "again")), "int");
                assert_eq!(tc.type_vars.len(), 1); // Only the append variable remains.
                assert_eq!(tc.type_to_string(tc.type_vars[0].lower_bound), "list<int>");
                assert_eq!(tc.type_to_string(tc.type_vars[0].upper_bound), "list<top>");
            },
        );
    }

    #[test]
    fn operator_argument_and_nested_evidence_preserve_old_bounds_across_candidates() {
        check(
            "def choose<T> [arg: list<T>] : [record<a: list<T>, z: string> -> bool, record<a: list<T>> -> int, any -> T] { 1 }\n\
             def ints [] : list<int> -> int { 1 }\n\
             def strings [] : list<string> -> string { \"ok\" }\n\
             let x = [1] ++ [2]\nlet words = [\"a\"] ++ [\"b\"]\n\
             let y = {a: $x, z: 1} | choose $words\n\
             let again = {a: $x, z: 1} | choose $words\n\
             let after = $x | ints\nlet other = $words | strings\n\
             $x | strings",
            |c, tc| {
                assert_eq!(tc.errors.len(), 1, "{:?}", errors(tc));
                assert!(
                    tc.errors[0]
                        .message
                        .starts_with("Pipeline input type `list<int>`")
                );
                for name in ["y", "again"] {
                    let ty = binding(c, tc, name);
                    assert!(tc.is_subtype(INT_TYPE, ty));
                    assert!(tc.is_subtype(STRING_TYPE, ty));
                    assert!(!tc.is_subtype(ty, INT_TYPE));
                }
                assert_eq!(tc.type_to_string(binding(c, tc, "x")), "list<int>");
                assert_eq!(tc.type_to_string(binding(c, tc, "words")), "list<string>");
                assert_eq!(tc.type_to_string(binding(c, tc, "after")), "int");
                assert_eq!(tc.type_to_string(binding(c, tc, "other")), "string");
                assert_eq!(tc.type_vars.len(), 2);
                for (var, expected) in tc.type_vars.iter().zip(["list<int>", "list<string>"]) {
                    assert_eq!(tc.type_to_string(var.lower_bound), expected);
                    assert_eq!(tc.type_to_string(var.upper_bound), "list<top>");
                }
            },
        );
    }

    #[test]
    fn operator_arguments_and_inferred_declaration_results_are_materialized() {
        check(
            "def id<T> [x: T] : nothing -> T { $x }\n\
             def make [] { [3] ++ [4] }\n\
             def generic-make<T> [x: T] { [5] ++ [6] }\n\
             let values = [1] ++ [2]\nlet a = id $values\n\
             let b = id ([7] ++ [8])\nlet nested = id {items: $values}\n\
             let c = make\nlet d = generic-make \"x\"\nlet again = id $values",
            |c, tc| {
                assert!(tc.errors.is_empty(), "{:?}", errors(tc));
                for name in ["values", "a", "b", "c", "d", "again"] {
                    assert_eq!(tc.type_to_string(binding(c, tc, name)), "list<int>");
                }
                assert_eq!(
                    tc.type_to_string(binding(c, tc, "nested")),
                    "record<items: list<int>>"
                );
                assert_eq!(tc.type_vars.len(), 4);
                for var in &tc.type_vars {
                    assert_eq!(tc.type_to_string(var.lower_bound), "list<int>");
                    assert_eq!(tc.type_to_string(var.upper_bound), "list<top>");
                }
            },
        );
    }

    #[test]
    fn failed_generic_input_does_not_leave_dangling_variables() {
        check("def f<T> [] : list<T> -> int { 1 }\n\"x\" | f", |_, tc| {
            assert_eq!(tc.errors.len(), 1);
            assert!(
                tc.errors[0]
                    .message
                    .starts_with("Pipeline input type `string` does not match")
            );
        });
        // The first field binds T before the second field rejects the candidate.
        // Then a new call reuses its variable index without aliasing the old types.
        check(
            "def f<T> [x: T] : record<a: T, b: int> -> T { $x }\n\
             {a: 1, b: \"bad\"} | f 0\n\
             let result = {a: \"ok\", b: 2} | f \"ok\"",
            |c, tc| {
                assert_eq!(tc.errors.len(), 1, "{:?}", errors(tc));
                assert!(tc.errors[0].message.starts_with("Pipeline input type"));
                assert_eq!(tc.types[binding(c, tc, "result").get()], Type::String);
            },
        );
    }

    #[test]
    fn every_matching_generic_output_gets_argument_constraints() {
        check(
            "def f<T> [x: T] : [nothing -> int, nothing -> T] { $x }\n\
             let result = f \"hello\"\nlet rejected: int = f \"hello\"",
            |c, tc| {
                let result = binding(c, tc, "result");
                assert!(tc.is_subtype(INT_TYPE, result));
                assert!(tc.is_subtype(STRING_TYPE, result));
                assert!(!tc.is_subtype(result, INT_TYPE));
                assert_eq!(tc.errors.len(), 1, "{:?}", errors(tc));
                assert!(tc.errors[0].message.starts_with("Expected int, got oneof<"));
                assert!(tc.errors[0].message.contains("string"));
            },
        );
    }

    #[test]
    fn independent_generic_calls_and_then_concrete_calls() {
        check(
            "def id<T> [x: T] : nothing -> T { $x }\n\
             def number [x: int] : nothing -> int { $x }\n\
             let a = id 1\nlet b = id \"hello\"\n\
             let c = number 2\nnumber \"bad\"",
            |c, tc| {
                assert_eq!(tc.types[binding(c, tc, "a").get()], Type::Int);
                assert_eq!(tc.types[binding(c, tc, "b").get()], Type::String);
                assert_eq!(tc.types[binding(c, tc, "c").get()], Type::Int);
                assert_eq!(errors(tc), ["Expected int, got string"]);
            },
        );
    }

    #[test]
    fn concrete_input_selection_argument_rejection_and_pipeline_flow() {
        check(
            "def choose [x: int] : [int -> string, string -> int] { $x }\n\
             def consume [] : string -> bool { true }\n\
             let a = 1 | choose 2\nlet b = \"x\" | choose 3\n\
             let mid = 1 | choose 4\nlet c = $mid | consume\n\
             1 | choose \"bad\"\ntrue | choose 5",
            |c, tc| {
                assert_eq!(tc.types[binding(c, tc, "a").get()], Type::String);
                assert_eq!(tc.types[binding(c, tc, "b").get()], Type::Int);
                assert_eq!(tc.types[binding(c, tc, "c").get()], Type::Bool);
                assert_eq!(tc.errors.len(), 2, "{:?}", errors(tc));
                assert_eq!(tc.errors[0].message, "Expected int, got string");
                assert!(
                    tc.errors[1]
                        .message
                        .starts_with("Pipeline input type `bool`")
                );
            },
        );
    }

    #[test]
    fn ambiguous_inputs_keep_all_outputs_including_dynamic_input() {
        check(
            "def choose [] : [int -> string, number -> int] { 1 }\n\
             def dynamic [] : nothing -> any { 1 }\n\
             let a = 1 | choose\nlet b = (dynamic) | choose",
            |c, tc| {
                assert!(tc.errors.is_empty(), "{:?}", errors(tc));
                for name in ["a", "b"] {
                    let ty = binding(c, tc, name);
                    assert!(tc.is_subtype(INT_TYPE, ty));
                    assert!(tc.is_subtype(STRING_TYPE, ty));
                    assert!(!tc.is_subtype(ty, INT_TYPE));
                }
            },
        );
    }

    #[test]
    fn ambiguous_generic_candidates_have_independent_bounds_and_keep_mismatches() {
        check(
            "def choose<T> [x: T] : [T -> T, list<T> -> T] { $x }\n\
             let a = [1] | choose \"x\"",
            |c, tc| {
                assert!(tc.errors.is_empty(), "{:?}", errors(tc));
                let ty = binding(c, tc, "a");
                assert!(tc.is_subtype(INT_TYPE, ty));
                assert!(tc.is_subtype(STRING_TYPE, ty));
                let list_int = tc
                    .types
                    .iter()
                    .position(|ty| *ty == Type::List(INT_TYPE))
                    .unwrap();
                assert!(tc.is_subtype(TypeId::new(list_int), ty));
            },
        );
        check(
            "def choose<T> [x: list<T>] : [nothing -> int, nothing -> T] { 1 }\n\
             choose \"bad\"",
            |_, tc| {
                // Both input-compatible candidates must diagnose the bad argument.
                assert_eq!(tc.errors.len(), 2, "{:?}", errors(tc));
                assert!(
                    errors(tc)
                        .iter()
                        .all(|e| *e == "Expected list<top>, got string")
                );
            },
        );
    }

    #[test]
    fn generic_input_selection_and_composite_results_survive_variable_reuse() {
        check(
            "def pick<T> [x: T] : [list<T> -> list<T>, string -> T] { $x }\n\
             let a = [1] | pick 2\nlet b = \"input\" | pick \"value\"\n\
             let c = [true] | pick (false)",
            |c, tc| {
                assert!(tc.errors.is_empty(), "{:?}", errors(tc));
                assert_eq!(tc.type_to_string(binding(c, tc, "a")), "list<int>");
                assert_eq!(tc.type_to_string(binding(c, tc, "b")), "string");
                assert_eq!(tc.type_to_string(binding(c, tc, "c")), "list<bool>");
            },
        );
    }

    #[test]
    fn concrete_arguments_keep_contextual_collection_checking() {
        check(
            "def take [x: list<int>] : nothing -> int { 1 }\ntake []\ntake [\"bad\"]",
            |c, tc| {
                let empty = c
                    .ast_nodes
                    .iter()
                    .enumerate()
                    .find(|(_, node)| matches!(node, AstNode::List(_)))
                    .unwrap()
                    .0;
                assert_eq!(
                    tc.type_to_string(tc.type_id_of(NodeId::new(empty))),
                    "list<int>"
                );
                assert_eq!(errors(tc), ["Expected int, got string"]);
            },
        );
    }

    #[test]
    fn nested_argument_errors_are_not_repeated_for_multiple_candidates() {
        check(
            "def need [x: int] : nothing -> int { $x }\n\
             def f<T> [x: T] : [nothing -> int, nothing -> T] { $x }\n\
             f (need \"bad\")",
            |_, tc| assert_eq!(errors(tc), ["Expected int, got string"]),
        );
    }

    #[test]
    fn union_inference_uses_unique_arms_and_does_not_drop_ambiguous_candidates() {
        check(
            "def f<T> [x: T] : [oneof<int, list<T>> -> T, string -> string] { $x }\n\
             let a = [1] | f 2",
            |c, tc| {
                assert!(tc.errors.is_empty(), "{:?}", errors(tc));
                assert_eq!(tc.type_to_string(binding(c, tc, "a")), "int");
            },
        );
        check(
            "def f<T, U> [x: T] : [oneof<list<T>, list<U>> -> T, any -> int] { $x }\n\
             let a = [1] | f 2",
            |c, tc| {
                // The ambiguous first input must not be discarded in favor of int.
                assert_eq!(tc.type_to_string(binding(c, tc, "a")), "top");
                assert_eq!(tc.errors.len(), 1, "{:?}", errors(tc));
                assert!(
                    tc.errors[0]
                        .message
                        .starts_with("Cannot infer generic call unambiguously")
                );
            },
        );
        check(
            "def f<T> [x: T] : [oneof<list<T>, int> -> T, any -> int] { $x }\n\
             let a = \"input\" | f 2",
            |c, tc| {
                // Neither union arm can ever accept string; this is not ambiguity.
                assert!(tc.errors.is_empty(), "{:?}", errors(tc));
                assert_eq!(tc.type_to_string(binding(c, tc, "a")), "int");
            },
        );
    }

    #[test]
    fn unconstrained_generics_are_conservative_not_bottom() {
        check(
            "def mystery<T> [] : [nothing -> T, nothing -> int] { 1 }\n\
             let a = mystery\nlet b: int = mystery",
            |c, tc| {
                assert_eq!(tc.types[binding(c, tc, "a").get()], Type::Top);
                assert_eq!(errors(tc), ["Expected int, got top"]);
            },
        );
    }

    #[test]
    fn generic_arguments_are_checked_once_and_all_parameter_kinds_constrain() {
        check(
            "def id<T> [x: T] : nothing -> T { $x }\n\
             def f<T> [x: T, y?: T, --value: int, ...rest: T] : nothing -> T { $x }\n\
             let a = f (id 1) 2 --value 3 4 5\n\
             let b = f \"x\"\n\
             let c = f 1 \"x\" --value 3 true",
            |c, tc| {
                assert!(tc.errors.is_empty(), "{:?}", errors(tc));
                assert_eq!(tc.types[binding(c, tc, "a").get()], Type::Int);
                assert_eq!(tc.types[binding(c, tc, "b").get()], Type::String);
                let ty = binding(c, tc, "c");
                for member in [INT_TYPE, STRING_TYPE, BOOL_TYPE] {
                    assert!(tc.is_subtype(member, ty), "{}", tc.display_state());
                }
            },
        );
    }
}
