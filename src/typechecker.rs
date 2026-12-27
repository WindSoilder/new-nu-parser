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
#[derive(Debug, Clone)]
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
    Duration,
    Filesize,
    Datetime,
    Glob,
    Closure,
    List(TypeId),
    /// A numeric range, distinct from a materialized list.
    Range(TypeId),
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

/// Complete, self-contained results of a typechecking pass.
///
/// Composite types contain IDs into the accompanying arenas, so these must stay
/// together when the compiler passes the results to later stages.
#[derive(Debug, Clone)]
pub struct Types {
    pub types: Vec<Type>,
    pub node_types: Vec<TypeId>,
    pub record_types: Vec<Vec<(NodeId, TypeId)>>,
    pub open_records: HashSet<RecordTypeId>,
    pub table_types: Vec<Vec<(NodeId, TypeId)>>,
    pub oneof_types: Vec<HashSet<TypeId>>,
    pub allof_types: Vec<HashSet<TypeId>>,
    pub type_vars: Vec<TypeVar>,
    pub variable_types: Vec<TypeId>,
    pub decl_types: Vec<Vec<InOutType>>,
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
pub const DURATION_TYPE: TypeId = TypeId::new(18);
pub const FILESIZE_TYPE: TypeId = TypeId::new(19);
pub const DATETIME_TYPE: TypeId = TypeId::new(20);
pub const GLOB_TYPE: TypeId = TypeId::new(21);

pub struct Typechecker<'a> {
    open_records: HashSet<RecordTypeId>,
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
    /// Type of each Variable in compiler.variables, indexed by VarId
    pub variable_types: Vec<TypeId>,
    /// Input/output type pairs of each declaration in compiler.decls, indexed by DeclId
    pub decl_types: Vec<Vec<InOutType>>,
    /// Errors encountered during type checking
    pub errors: Vec<SourceError>,
    loop_depth: usize,
    return_types: Vec<TypeId>,
    unit_candidates: Vec<bool>,
    checked_modules: HashSet<NodeId>,
    variable_definitions: Vec<Option<NodeId>>,
    pipeline_input: TypeId,
    input_dependencies: std::sync::Arc<[bool]>,
}

impl<'a> Typechecker<'a> {
    pub fn new(compiler: &'a Compiler) -> Self {
        let mut variable_definitions: Vec<Option<NodeId>> = vec![None; compiler.variables.len()];
        for (&node, &var) in &compiler.var_resolution {
            let definition = &mut variable_definitions[var.get()];
            if definition.is_none_or(|old| node < old) {
                *definition = Some(node);
            }
        }
        // AST children precede their parents. Pure scalar syntax can never
        // acquire a unit through inference; do not rescan those expression
        // trees at every binary operator.
        let mut unit_candidates = vec![false; compiler.ast_nodes.len()];
        for (index, node) in compiler.ast_nodes.iter().enumerate() {
            unit_candidates[index] = match *node {
                AstNode::Duration
                | AstNode::Filesize
                | AstNode::Datetime
                | AstNode::Variable
                | AstNode::Call(_) => true,
                AstNode::BinaryOp { lhs, rhs, .. } => {
                    unit_candidates[lhs.get()] || unit_candidates[rhs.get()]
                }
                AstNode::MemberAccess { target, .. } => unit_candidates[target.get()],
                AstNode::PipeElement { expr, .. } => unit_candidates[expr.get()],
                AstNode::Block(id) => compiler.blocks[id.get()]
                    .nodes
                    .last()
                    .is_some_and(|node| unit_candidates[node.get()]),
                AstNode::Record(id) => compiler.records[id.get()]
                    .pairs
                    .iter()
                    .any(|(_, node)| unit_candidates[node.get()]),
                _ => false,
            };
        }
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
                Type::Duration,
                Type::Filesize,
                Type::Datetime,
                Type::Glob,
            ],
            node_types: vec![UNKNOWN_TYPE; compiler.ast_nodes.len()],
            record_types: Vec::new(),
            open_records: HashSet::new(),
            table_types: Vec::new(),
            oneof_types: Vec::new(),
            allof_types: Vec::new(),
            type_vars: Vec::new(),
            variable_types: vec![UNKNOWN_TYPE; compiler.variables.len()],
            decl_types: vec![
                vec![InOutType {
                    in_type: ANY_TYPE,
                    out_type: ANY_TYPE,
                }];
                compiler.decls.len()
            ],
            errors: vec![],
            loop_depth: 0,
            return_types: vec![],
            unit_candidates,
            checked_modules: HashSet::new(),
            variable_definitions,
            pipeline_input: NOTHING_TYPE,
            input_dependencies: crate::ir_generator::IrGenerator::input_dependencies(compiler),
        }
    }

    pub fn to_types(self) -> Types {
        Types {
            types: self.types,
            node_types: self.node_types,
            record_types: self.record_types,
            open_records: self.open_records,
            table_types: self.table_types,
            oneof_types: self.oneof_types,
            allof_types: self.allof_types,
            type_vars: self.type_vars,
            variable_types: self.variable_types,
            decl_types: self.decl_types,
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

    /// Typecheck the explicit submission root; dependency files can follow it
    /// in the arenas without becoming the executable submission.
    pub fn typecheck(&mut self) {
        for (node, value) in &self.compiler.sources.native_constants {
            if let Some(&var) = self.compiler.var_resolution.get(node) {
                self.variable_types[var.get()] = self.import_runtime_type(&value.get_type());
            }
        }
        if let Some(root) = self.compiler.root {
            self.typecheck_node(root);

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
            AstNode::PosParam {
                name, ty, default, ..
            } => {
                self.typecheck_parameter(node_id, name, ty, default, false);
            }
            AstNode::FlagParam {
                long, ty, default, ..
            } => {
                let AstNode::FlagLong(name) = self.compiler.ast_nodes[long.get()] else {
                    unreachable!()
                };
                self.typecheck_parameter(node_id, name, ty, default, false);
            }
            AstNode::SwitchFlagParam { long, .. } => {
                let AstNode::FlagLong(name) = self.compiler.ast_nodes[long.get()] else {
                    unreachable!()
                };
                self.variable_types[self.compiler.var_resolution[&name].get()] = BOOL_TYPE;
                self.set_node_type_id(node_id, BOOL_TYPE);
            }
            AstNode::RestParam { name, ty, .. } => {
                self.typecheck_parameter(node_id, name, ty, None, true);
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
        let input = std::mem::replace(&mut self.pipeline_input, NOTHING_TYPE);
        // Header pass makes parameter and explicit output types available to forward calls.
        for &statement in &block.nodes {
            let inner = crate::modules::unwrap_export(self.compiler, statement);
            if let AstNode::Def {
                name,
                params,
                in_out_types,
                ..
            } = self.compiler.get_node(inner)
            {
                self.typecheck_node(*params);
                if let Some(io) = in_out_types {
                    let mut pairs = vec![];
                    for &pair in &self.compiler.get_in_out_types(*io).nodes {
                        let AstNode::InOutType(input, output) = self.compiler.get_node(pair) else {
                            unreachable!()
                        };
                        pairs.push(InOutType {
                            in_type: self.typecheck_type(*input),
                            out_type: self.typecheck_type(*output),
                        });
                    }
                    self.decl_types[self.compiler.decl_resolution[name].get()] = pairs;
                }
            } else if let AstNode::Extern { params, .. } = self.compiler.get_node(inner) {
                self.typecheck_node(*params);
            }
        }
        let mut terminated = false;
        for (i, inner_node_id) in block.nodes.iter().enumerate() {
            if i == block.nodes.len() - 1 && self.is_expr(*inner_node_id) {
                self.typecheck_with_input(
                    *inner_node_id,
                    if terminated { TOP_TYPE } else { expected },
                    if i == 0 { input } else { NOTHING_TYPE },
                );
            } else {
                self.typecheck_stmt(*inner_node_id);
            }
            terminated |= self.type_id_of(*inner_node_id) == BOTTOM_TYPE;
        }

        // Block type is the type of the last statement, since blocks
        // by themselves aren't supposed to be typed
        let block_type = if terminated {
            BOTTOM_TYPE
        } else {
            block
                .nodes
                .last()
                .map_or(NONE_TYPE, |node_id| self.type_id_of(*node_id))
        };
        self.set_node_type_id(node_id, block_type);
        block_type
    }

    fn typecheck_module(&mut self, root: NodeId) {
        if self.checked_modules.insert(root) {
            self.typecheck_node(root);
        }
    }

    fn typecheck_stmt(&mut self, node_id: NodeId) {
        match self.compiler.ast_nodes[node_id.get()] {
            AstNode::Statement(inner) => {
                self.typecheck_expr(inner, TOP_TYPE);
                self.set_node_type_id(
                    node_id,
                    if self.type_id_of(inner) == BOTTOM_TYPE {
                        BOTTOM_TYPE
                    } else {
                        NONE_TYPE
                    },
                );
            }
            AstNode::Return(value) => {
                let ty = value.map_or(NOTHING_TYPE, |value| self.typecheck_expr(value, TOP_TYPE));
                self.return_types.push(ty);
                self.set_node_type_id(node_id, BOTTOM_TYPE);
            }
            AstNode::Let {
                variable_name,
                ty,
                initializer,
                is_mutable: _,
            } => self.typecheck_let(variable_name, ty, initializer, node_id),
            AstNode::Const {
                variable_name,
                ty,
                initializer,
            } => self.typecheck_let(variable_name, ty, initializer, node_id),
            AstNode::Def {
                name,
                params,
                in_out_types,
                block,
                ..
            } => self.typecheck_def(name, params, in_out_types, block, node_id),
            AstNode::Extern { params, .. } => {
                self.typecheck_node(params);
                self.set_node_type_id(node_id, NONE_TYPE);
            }
            AstNode::Alias { new_name, old_name } => {
                self.typecheck_alias(new_name, old_name, node_id)
            }
            AstNode::TypeAlias { ty, .. } => {
                self.typecheck_type(ty);
                self.set_node_type_id(node_id, NONE_TYPE);
            }
            AstNode::Module { block, .. } => {
                self.typecheck_module(block);
                self.set_node_type_id(node_id, NONE_TYPE);
            }
            AstNode::Use { module, .. } => {
                if let Some(import) = self.compiler.imports.get(&node_id) {
                    self.typecheck_module(import.module);
                    for &body in import.modules.values() {
                        self.typecheck_module(body);
                    }
                }
                if let Some(&var) = self.compiler.var_resolution.get(&module)
                    && let Some(values) = self.compiler.namespace_constants.get(&var)
                {
                    let mut fields: Vec<_> = values
                        .iter()
                        .filter_map(|(_, var)| {
                            self.variable_definitions[var.get()]
                                .map(|node| (node, self.variable_types[var.get()]))
                        })
                        .collect();
                    fields.sort_by_cached_key(|(name, _)| self.compiler.get_span_contents(*name));
                    let record = RecordTypeId::new(self.record_types.len());
                    self.record_types.push(fields);
                    self.variable_types[var.get()] = self.push_type(Type::Record(record));
                }
                self.set_node_type_id(node_id, NONE_TYPE);
            }
            AstNode::Export { inner } => {
                self.typecheck_stmt(inner);
                self.set_node_type_id(node_id, NONE_TYPE);
            }
            AstNode::Hide { names } => {
                self.typecheck_node(names);
                self.set_node_type_id(node_id, NONE_TYPE);
            }
            AstNode::OverlayNew { .. } => self.set_node_type_id(node_id, NONE_TYPE),
            AstNode::OverlayUse { module, members } => {
                self.typecheck_expr(module, TOP_TYPE);
                if let Some(members) = members {
                    self.typecheck_expr(members, TOP_TYPE);
                }
                self.set_node_type_id(node_id, NONE_TYPE);
            }
            AstNode::OverlayHide { .. } => self.set_node_type_id(node_id, NONE_TYPE),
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
                if let Type::List(type_id) | Type::Range(type_id) = self.type_of(range) {
                    self.variable_types[var_id.get()] = type_id;
                    self.set_node_type_id(variable, type_id);
                } else {
                    self.variable_types[var_id.get()] = ANY_TYPE;
                    if matches!(
                        self.type_of(range),
                        Type::Any | Type::Unknown | Type::Var(_)
                    ) {
                        self.set_node_type_id(variable, ANY_TYPE);
                    } else {
                        self.set_node_type_id(variable, ERROR_TYPE);
                        self.error("For loop range is not a list", range);
                    }
                }

                self.loop_depth += 1;
                self.typecheck_node(block);
                self.loop_depth -= 1;

                if self.type_id_of(node_id) != ERROR_TYPE {
                    self.set_node_type_id(node_id, NONE_TYPE);
                }
            }
            AstNode::While { condition, block } => {
                self.loop_depth += 1;
                self.typecheck_expr(condition, BOOL_TYPE);
                self.typecheck_node(block);
                self.loop_depth -= 1;
                self.set_node_type_id(node_id, NONE_TYPE);
            }
            AstNode::Loop { block } => {
                self.loop_depth += 1;
                self.typecheck_node(block);
                self.loop_depth -= 1;
                self.set_node_type_id(node_id, NONE_TYPE);
            }
            AstNode::Break | AstNode::Continue => {
                if self.loop_depth == 0 {
                    self.error("Loop jump used outside a loop", node_id);
                }
                self.set_node_type_id(node_id, BOTTOM_TYPE);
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

    fn typecheck_with_input(&mut self, node: NodeId, expected: TypeId, input: TypeId) -> TypeId {
        let outer = std::mem::replace(&mut self.pipeline_input, input);
        let result = self.typecheck_expr(node, expected);
        self.pipeline_input = outer;
        result
    }

    fn typecheck_block_with_input(
        &mut self,
        node: NodeId,
        expected: TypeId,
        input: TypeId,
    ) -> TypeId {
        let outer = std::mem::replace(&mut self.pipeline_input, input);
        let result = self.typecheck_block(node, expected);
        self.pipeline_input = outer;
        result
    }

    fn typecheck_expr(&mut self, node_id: NodeId, expected: TypeId) -> TypeId {
        let error_count = self.errors.len();
        let input = std::mem::replace(&mut self.pipeline_input, NOTHING_TYPE);
        let ty_id = match self.compiler.ast_nodes[node_id.get()] {
            AstNode::Block(_) => self.typecheck_block_with_input(node_id, expected, input),
            AstNode::Null => NOTHING_TYPE,
            AstNode::Int => INT_TYPE,
            AstNode::Float => FLOAT_TYPE,
            AstNode::Duration => DURATION_TYPE,
            AstNode::Filesize => FILESIZE_TYPE,
            AstNode::Datetime => DATETIME_TYPE,
            AstNode::Binary => BINARY_TYPE,
            AstNode::CellPath => CELLPATH_TYPE,
            AstNode::True | AstNode::False => BOOL_TYPE,
            AstNode::String | AstNode::RawString => STRING_TYPE,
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
                let expected_elem = self.extract_elem_type(expected).unwrap_or(TOP_TYPE);
                let items = &self.compiler.get_list(node_id).items;
                let mut item_types = HashSet::new();
                for &item in items {
                    let ty = if let AstNode::Spread(value) = self.compiler.get_node(item) {
                        let ty = self.typecheck_expr(*value, TOP_TYPE);
                        let elem = match self.types[ty.get()] {
                            Type::List(elem) | Type::Range(elem) => elem,
                            Type::Table(id) => {
                                self.record_types.push(self.table_types[id.get()].clone());
                                self.push_type(Type::Record(RecordTypeId::new(
                                    self.record_types.len() - 1,
                                )))
                            }
                            Type::Any | Type::Unknown => ANY_TYPE,
                            _ => {
                                self.error("List spread requires a list, table or range", item);
                                ERROR_TYPE
                            }
                        };
                        if !self.constrain_subtype(elem, expected_elem) {
                            self.error(
                                "Spread elements do not satisfy the expected list element type",
                                item,
                            );
                        }
                        self.set_node_type_id(item, elem);
                        elem
                    } else {
                        self.typecheck_expr(item, expected_elem)
                    };
                    item_types.insert(ty);
                }
                if item_types.is_empty() {
                    if matches!(self.types[expected.get()], Type::List(_)) {
                        expected
                    } else {
                        LIST_ANY_TYPE
                    }
                } else {
                    let elem = if item_types.len() == 1 {
                        *item_types.iter().next().expect("nonempty types")
                    } else if item_types
                        .iter()
                        .all(|ty| self.is_subtype(*ty, NUMBER_TYPE))
                    {
                        NUMBER_TYPE
                    } else if item_types
                        .iter()
                        .all(|ty| matches!(self.types[ty.get()], Type::Record(_)))
                    {
                        self.join_record_types(item_types)
                    } else {
                        self.create_oneof(item_types)
                    };
                    self.push_type(Type::List(elem))
                }
            }
            AstNode::Not(operand) => {
                self.typecheck_expr(operand, BOOL_TYPE);
                BOOL_TYPE
            }
            AstNode::RangeBounds {
                start, next, end, ..
            } => {
                let mut elem = INT_TYPE;
                for bound in [start, next, end].into_iter().flatten() {
                    let ty = self.typecheck_expr(bound, NUMBER_TYPE);
                    elem = self.numeric_op_type(elem, ty);
                }
                self.push_type(Type::Range(elem))
            }
            AstNode::Range { lhs, rhs } => {
                let mut bounds = vec![lhs];
                let mut end = rhs;
                if let AstNode::Range { lhs, rhs } = self.compiler.get_node(rhs) {
                    bounds.push(*lhs);
                    end = *rhs;
                }
                bounds.push(end);
                let mut elem = INT_TYPE;
                for bound in bounds {
                    let bound_ty = self.typecheck_expr(bound, NUMBER_TYPE);
                    elem = self.numeric_op_type(elem, bound_ty);
                }
                self.push_type(Type::Range(elem))
            }
            AstNode::MemberAccess { target, field } => {
                let target_ty = self.typecheck_expr(target, TOP_TYPE);
                let optional = self.compiler.optional_fields.contains(&field);
                let propagated =
                    self.types[target_ty.get()] == Type::Nothing && self.optional_path(target);
                self.member_type(target_ty, field, optional || propagated)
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
                let mut current = input;
                for inner in expressions {
                    current = self.typecheck_with_input(*inner, TOP_TYPE, current);
                }

                // pipeline type is the type of the last expression, since blocks
                // by themselves aren't supposed to be typed
                expressions
                    .last()
                    .map_or(NONE_TYPE, |node_id| self.type_id_of(*node_id))
            }
            AstNode::PipeElement { expr, redirection } => {
                if let Some(redirection) = redirection {
                    match self.compiler.get_node(redirection) {
                        AstNode::OutRedirect { target, .. }
                        | AstNode::ErrRedirect { target, .. }
                        | AstNode::OutErrRedirect { target, .. } => {
                            self.typecheck_expr(*target, STRING_TYPE);
                        }
                        _ => self.error("Invalid redirection", redirection),
                    }
                }
                self.typecheck_with_input(expr, expected, input)
            }
            AstNode::Try {
                try_block,
                catch_block,
                finally_block,
            } => {
                let body = self.typecheck_block_with_input(try_block, expected, input);
                let caught = catch_block.map(|catch| {
                    if let AstNode::Closure { params, block } = *self.compiler.get_node(catch) {
                        if let Some(params) = params {
                            self.typecheck_node(params);
                        }
                        self.set_node_type_id(catch, CLOSURE_TYPE);
                        self.typecheck_block_with_input(block, expected, ANY_TYPE)
                    } else {
                        self.typecheck_block_with_input(catch, expected, ANY_TYPE)
                    }
                });
                let final_type = finally_block.map(|block| self.typecheck_block(block, TOP_TYPE));
                if final_type == Some(BOTTOM_TYPE) {
                    BOTTOM_TYPE
                } else if let Some(caught) = caught {
                    self.create_oneof(HashSet::from([body, caught]))
                } else if finally_block.is_none() {
                    self.create_oneof(HashSet::from([body, NOTHING_TYPE]))
                } else {
                    body
                }
            }
            AstNode::Closure { params, block } => {
                // TODO: input/output types
                if let Some(params_node_id) = params {
                    self.typecheck_node(params_node_id);
                }

                let loop_depth = std::mem::replace(&mut self.loop_depth, 0);
                let returns = std::mem::take(&mut self.return_types);
                self.typecheck_block_with_input(block, TOP_TYPE, ANY_TYPE);
                self.return_types = returns;
                self.loop_depth = loop_depth;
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
            AstNode::Variable
                if matches!(
                    self.compiler.get_span_contents(node_id),
                    b"$in" | b"$env" | b"$nu"
                ) =>
            {
                ANY_TYPE
            }
            AstNode::Spread(inner) => {
                self.typecheck_expr(inner, LIST_ANY_TYPE);
                LIST_ANY_TYPE
            }
            AstNode::Variable => {
                if let Some(ty) = self
                    .compiler
                    .var_resolution
                    .get(&node_id)
                    .and_then(|var| self.variable_types.get(var.get()))
                    .copied()
                {
                    ty
                } else {
                    self.error("Unresolved variable", node_id);
                    ERROR_TYPE
                }
            }
            AstNode::If {
                condition,
                then_block,
                else_block,
            } => {
                self.typecheck_expr(condition, BOOL_TYPE);

                let then_type_id = self.typecheck_block_with_input(then_block, expected, input);
                let known_condition = match self.compiler.get_node(condition) {
                    AstNode::True => Some(true),
                    AstNode::False => Some(false),
                    _ => None,
                };

                if let Some(else_blk) = else_block {
                    let else_type_id =
                        if let AstNode::Block(_) = self.compiler.ast_nodes[else_blk.get()] {
                            self.typecheck_block_with_input(else_blk, expected, input)
                        } else {
                            self.typecheck_with_input(else_blk, expected, input)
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
                    if known_condition == Some(true) {
                        then_type_id
                    } else {
                        self.create_oneof(types)
                    }
                } else {
                    NONE_TYPE
                }
            }
            AstNode::Call(_) => {
                let parts = self.compiler.get_call(node_id).parts.clone();
                self.typecheck_call(&parts, node_id, input)
            }
            AstNode::Where { call } => self.typecheck_expr(call, expected),
            AstNode::Run { call } => self.typecheck_expr(call, expected),
            AstNode::Source { .. } | AstNode::SourceEnv { .. } => {
                if self.compiler.sources.noops.contains(&node_id) {
                    NONE_TYPE
                } else {
                    match self.compiler.sources.sourced.get(&node_id) {
                        Some(&root) => self.typecheck_block(root, expected),
                        None => {
                            self.error("Source file was not prepared", node_id);
                            ERROR_TYPE
                        }
                    }
                }
            }
            AstNode::ExportEnv { block } => {
                self.typecheck_node(block);
                NONE_TYPE
            }
            AstNode::OverlayNew { .. } => NONE_TYPE,
            AstNode::Match(_) => {
                let match_node = self.compiler.get_match(node_id);
                // Check all the output types of match
                let output_types = self.typecheck_match(
                    &match_node.target,
                    &match_node.match_arms,
                    &match_node.guards,
                    expected,
                );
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
                | AstNode::Duration
                | AstNode::Filesize
                | AstNode::Datetime
                | AstNode::Binary
                | AstNode::CellPath
                | AstNode::True
                | AstNode::False
                | AstNode::String
                | AstNode::RawString
                | AstNode::Variable
                | AstNode::List(_)
                | AstNode::Record(_)
                | AstNode::Table(_)
                | AstNode::Pipeline(_)
                | AstNode::Block(_)
                | AstNode::Closure { .. }
                | AstNode::Not(_)
                | AstNode::RangeBounds { .. }
                | AstNode::BinaryOp { .. }
                | AstNode::If { .. }
                | AstNode::Try { .. }
                | AstNode::PipeElement { .. }
                | AstNode::Call(_)
                | AstNode::Where { .. }
                | AstNode::Run { .. }
                | AstNode::Source { .. }
                | AstNode::SourceEnv { .. }
                | AstNode::ExportEnv { .. }
                | AstNode::Match(_)
                | AstNode::StringInterp(_)
                | AstNode::Range { .. }
                | AstNode::MemberAccess { .. }
        )
    }

    fn typecheck_match(
        &mut self,
        target: &NodeId,
        arms: &[(NodeId, NodeId)],
        guards: &[Option<NodeId>],
        expected: TypeId,
    ) -> HashSet<TypeId> {
        let target_type = self.typecheck_expr(*target, TOP_TYPE);
        let mut outputs = HashSet::new();
        for (index, &(pattern, result)) in arms.iter().enumerate() {
            self.typecheck_pattern(pattern, target_type);
            if let Some(guard) = guards[index] {
                self.typecheck_expr(guard, BOOL_TYPE);
            }
            let output = self.typecheck_expr(result, expected);
            self.add_resolved_types(&mut outputs, &output);
        }
        outputs
    }

    fn typecheck_pattern(&mut self, node: NodeId, target: TypeId) {
        let ty = match self.compiler.get_node(node) {
            AstNode::Variable => {
                if let Some(var) = self.compiler.var_resolution.get(&node) {
                    self.variable_types[var.get()] = target;
                }
                target
            }
            AstNode::RestPattern(variable) => {
                if let Some(variable) = variable {
                    self.typecheck_pattern(*variable, target);
                }
                target
            }
            AstNode::Name | AstNode::String if self.compiler.get_span_contents(node) == b"_" => {
                ANY_TYPE
            }
            AstNode::Name => STRING_TYPE,
            AstNode::List(id) => {
                let elem = if let Type::List(elem) = self.types[target.get()] {
                    elem
                } else {
                    ANY_TYPE
                };
                let list_type = self.push_type(Type::List(elem));
                for &item in &self.compiler.lists[id.get()].items {
                    let target = if matches!(self.compiler.get_node(item), AstNode::RestPattern(_))
                    {
                        list_type
                    } else {
                        elem
                    };
                    self.typecheck_pattern(item, target);
                }
                list_type
            }
            AstNode::Record(id) => {
                let mut fields = vec![];
                for &(key, value) in &self.compiler.records[id.get()].pairs {
                    let field_type = if let Type::Record(record) = self.types[target.get()] {
                        self.record_types[record.get()]
                            .iter()
                            .find(|(name, _)| {
                                crate::runtime::field_name(self.compiler, *name)
                                    == crate::runtime::field_name(self.compiler, key)
                            })
                            .map_or(ANY_TYPE, |(_, ty)| *ty)
                    } else {
                        ANY_TYPE
                    };
                    self.typecheck_pattern(value, field_type);
                    fields.push((key, self.type_id_of(value)));
                }
                fields.sort_by_cached_key(|(key, _)| self.compiler.get_span_contents(*key));
                self.record_types.push(fields);
                self.push_type(Type::Record(RecordTypeId::new(self.record_types.len() - 1)))
            }
            AstNode::RangeBounds {
                start, next, end, ..
            } => {
                for bound in [*start, *next, *end].into_iter().flatten() {
                    self.typecheck_expr(bound, NUMBER_TYPE);
                }
                NUMBER_TYPE
            }
            AstNode::Range { lhs, rhs } => {
                self.typecheck_expr(*lhs, NUMBER_TYPE);
                self.typecheck_expr(*rhs, NUMBER_TYPE);
                NUMBER_TYPE
            }
            _ => self.typecheck_expr(node, TOP_TYPE),
        };
        self.set_node_type_id(node, ty);
        if !self.is_subtype(target, ty)
            && !self.is_subtype(ty, target)
            && !self.is_type_compatible(self.types[target.get()], self.types[ty.get()])
        {
            self.error("The types do not match", node);
        }
    }

    fn typecheck_membership(&mut self, lhs: NodeId, op: NodeId, rhs: NodeId) -> TypeId {
        let rhs_type = self.typecheck_expr(rhs, TOP_TYPE);
        match self.types[rhs_type.get()] {
            Type::String | Type::Record(_) => {
                self.typecheck_expr(lhs, STRING_TYPE);
                BOOL_TYPE
            }
            Type::List(elem_ty) | Type::Range(elem_ty) => {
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

    fn typecheck_binary_op(&mut self, lhs: NodeId, op: NodeId, rhs: NodeId) -> TypeId {
        self.set_node_type_id(op, FORBIDDEN_TYPE);

        if self.has_unit_operand(lhs) || self.has_unit_operand(rhs) {
            let operator = *self.compiler.get_node(op);
            if matches!(
                operator,
                AstNode::Plus
                    | AstNode::Minus
                    | AstNode::Multiply
                    | AstNode::Divide
                    | AstNode::FloorDiv
                    | AstNode::Modulo
                    | AstNode::LessThan
                    | AstNode::GreaterThan
                    | AstNode::LessThanOrEqual
                    | AstNode::GreaterThanOrEqual
            ) {
                let left = self.typecheck_expr(lhs, TOP_TYPE);
                let right = self.typecheck_expr(rhs, TOP_TYPE);
                if self.type_contains_unit(left) || self.type_contains_unit(right) {
                    return self.unit_binary_type(left, operator, right, lhs, op, rhs);
                }
            }
        }

        // TODO: better error messages for type mismatches, the previous messages were better
        match self.compiler.ast_nodes[op.get()] {
            AstNode::Equal | AstNode::NotEqual => {
                // Nu equality is defined across value kinds (unlike arithmetic).
                self.typecheck_expr(lhs, TOP_TYPE);
                self.typecheck_expr(rhs, TOP_TYPE);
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
            AstNode::Divide => {
                self.typecheck_expr(lhs, NUMBER_TYPE);
                self.typecheck_expr(rhs, NUMBER_TYPE);
                FLOAT_TYPE
            }
            AstNode::Minus
            | AstNode::Multiply
            | AstNode::FloorDiv
            | AstNode::Modulo
            | AstNode::Pow => {
                let lhs_ty = self.typecheck_expr(lhs, NUMBER_TYPE);
                let rhs_ty = self.typecheck_expr(rhs, NUMBER_TYPE);

                self.numeric_op_type(lhs_ty, rhs_ty)
            }
            AstNode::RegexMatch | AstNode::NotRegexMatch => {
                self.typecheck_expr(lhs, STRING_TYPE);
                self.typecheck_expr(rhs, STRING_TYPE);
                BOOL_TYPE
            }
            AstNode::Has | AstNode::NotHas => self.typecheck_membership(rhs, op, lhs),
            AstNode::In | AstNode::NotIn => self.typecheck_membership(lhs, op, rhs),
            AstNode::StartsWith
            | AstNode::NotStartsWith
            | AstNode::EndsWith
            | AstNode::NotEndsWith => {
                self.typecheck_expr(lhs, STRING_TYPE);
                self.typecheck_expr(rhs, STRING_TYPE);
                BOOL_TYPE
            }
            AstNode::OlderThan | AstNode::NewerThan => {
                self.typecheck_expr(lhs, DATETIME_TYPE);
                let expected =
                    self.create_oneof([DATETIME_TYPE, DURATION_TYPE].into_iter().collect());
                self.typecheck_expr(rhs, expected);
                BOOL_TYPE
            }
            AstNode::And | AstNode::Xor | AstNode::Or => {
                self.typecheck_expr(lhs, BOOL_TYPE);
                self.typecheck_expr(rhs, BOOL_TYPE);
                BOOL_TYPE
            }
            AstNode::Plus => {
                let left = self.typecheck_expr(lhs, TOP_TYPE);
                let right = self.typecheck_expr(rhs, TOP_TYPE);
                self.plus_type(left, right).unwrap_or_else(|| {
                    self.binary_op_err("addition", lhs, op, rhs);
                    ERROR_TYPE
                })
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
                self.typecheck_assignment(lhs, op, rhs);
                NONE_TYPE
            }
            _ => panic!("internal error: unsupported node passed as binary op: {op:?}"),
        }
    }

    fn plus_type(&mut self, left: TypeId, right: TypeId) -> Option<TypeId> {
        if matches!(
            self.types[left.get()],
            Type::Any | Type::Unknown | Type::Var(_)
        ) || matches!(
            self.types[right.get()],
            Type::Any | Type::Unknown | Type::Var(_)
        ) {
            return Some(ANY_TYPE);
        }
        if let Type::OneOf(id) = self.types[left.get()] {
            let members = self.oneof_types[id.get()].clone();
            let outputs = members
                .into_iter()
                .filter_map(|left| self.plus_type(left, right))
                .collect();
            let result = self.create_oneof(outputs);
            return (result != BOTTOM_TYPE).then_some(result);
        }
        if let Type::OneOf(id) = self.types[right.get()] {
            let members = self.oneof_types[id.get()].clone();
            let outputs = members
                .into_iter()
                .filter_map(|right| self.plus_type(left, right))
                .collect();
            let result = self.create_oneof(outputs);
            return (result != BOTTOM_TYPE).then_some(result);
        }
        if self.is_subtype(left, NUMBER_TYPE) && self.is_subtype(right, NUMBER_TYPE) {
            Some(self.numeric_op_type(left, right))
        } else if self.types[left.get()] == Type::String && self.types[right.get()] == Type::String
        {
            Some(STRING_TYPE)
        } else {
            None
        }
    }

    fn optional_path(&self, mut node: NodeId) -> bool {
        while let AstNode::MemberAccess { target, field } = *self.compiler.get_node(node) {
            if self.compiler.optional_fields.contains(&field) {
                return true;
            }
            node = target;
        }
        false
    }

    fn type_contains_unit(&self, ty: TypeId) -> bool {
        let mut pending = vec![ty];
        let mut visited = HashSet::new();
        while let Some(ty) = pending.pop() {
            if !visited.insert(ty) {
                continue;
            }
            match self.types[ty.get()] {
                Type::Duration | Type::Filesize | Type::Datetime => return true,
                Type::Var(id) => pending.push(self.type_vars[id.get()].lower_bound),
                Type::OneOf(id) => pending.extend(self.oneof_types[id.get()].iter().copied()),
                Type::AllOf(id) => pending.extend(self.allof_types[id.get()].iter().copied()),
                Type::Record(id) => {
                    pending.extend(self.record_types[id.get()].iter().map(|(_, ty)| *ty))
                }
                Type::Ref(id) => {
                    if let TypeDecl::Alias(node) = self.compiler.type_decls[id.get()] {
                        pending.push(self.type_id_of(node));
                    }
                }
                _ => (),
            }
        }
        false
    }

    fn has_unit_operand(&self, node: NodeId) -> bool {
        let mut pending = vec![node];
        while let Some(node) = pending.pop() {
            if !self.unit_candidates[node.get()] {
                continue;
            }
            if self.type_contains_unit(self.type_id_of(node)) {
                return true;
            }
            match *self.compiler.get_node(node) {
                AstNode::Duration | AstNode::Filesize | AstNode::Datetime => return true,
                AstNode::Variable => {
                    if self
                        .compiler
                        .var_resolution
                        .get(&node)
                        .is_some_and(|var| self.type_contains_unit(self.variable_types[var.get()]))
                    {
                        return true;
                    }
                }
                AstNode::PipeElement { expr, .. } => pending.push(expr),
                AstNode::Block(id) => {
                    pending.extend(self.compiler.blocks[id.get()].nodes.last().copied())
                }
                AstNode::BinaryOp { lhs, rhs, .. } => pending.extend([lhs, rhs]),
                AstNode::MemberAccess { target, .. } => pending.push(target),
                AstNode::Record(id) => pending.extend(
                    self.compiler.records[id.get()]
                        .pairs
                        .iter()
                        .map(|(_, value)| *value),
                ),
                AstNode::Call(_) => {
                    if let Some(resolution) = self.compiler.call_resolution.get(&node) {
                        match resolution.decl_id {
                            Decl::Custom(id) => {
                                if self.decl_types[id.get()]
                                    .iter()
                                    .any(|io| self.type_contains_unit(io.out_type))
                                {
                                    return true;
                                }
                            }
                            Decl::Builtin(id) => {
                                if self.compiler.builtin_signatures.get(&id).is_some_and(
                                    |signature| {
                                        signature.input_output_types.iter().any(|(_, output)| {
                                            matches!(
                                                output,
                                                nu_protocol::Type::Date
                                                    | nu_protocol::Type::Duration
                                                    | nu_protocol::Type::Filesize
                                            )
                                        })
                                    },
                                ) {
                                    return true;
                                }
                            }
                        }
                    }
                }
                _ => (),
            }
        }
        false
    }

    fn unit_binary_type(
        &mut self,
        left: TypeId,
        operator: AstNode,
        right: TypeId,
        lhs: NodeId,
        op: NodeId,
        rhs: NodeId,
    ) -> TypeId {
        use AstNode::{
            AddAssignment, Divide, DivideAssignment, FloorDiv, GreaterThan, GreaterThanOrEqual,
            LessThan, LessThanOrEqual, Minus, Modulo, Multiply, MultiplyAssignment, Plus,
            SubtractAssignment,
        };
        let (a, b) = (self.types[left.get()], self.types[right.get()]);
        let numeric = |ty| matches!(ty, Type::Int | Type::Float | Type::Number);
        let unit = |ty| matches!(ty, Type::Duration | Type::Filesize);
        let dynamic = |ty| matches!(ty, Type::Any | Type::Unknown | Type::Bottom | Type::Var(_));
        let comparison = matches!(
            operator,
            LessThan | GreaterThan | LessThanOrEqual | GreaterThanOrEqual
        );
        if dynamic(a) || dynamic(b) {
            return if comparison { BOOL_TYPE } else { ANY_TYPE };
        }
        let result = if comparison && (a == b || numeric(a) && numeric(b)) {
            Some(BOOL_TYPE)
        } else {
            match operator {
                Plus | AddAssignment if unit(a) && a == b => Some(left),
                Plus | AddAssignment
                    if matches!(
                        (a, b),
                        (Type::Datetime, Type::Duration) | (Type::Duration, Type::Datetime)
                    ) =>
                {
                    Some(DATETIME_TYPE)
                }
                Minus | SubtractAssignment if a == Type::Datetime && b == Type::Datetime => {
                    Some(DURATION_TYPE)
                }
                Minus | SubtractAssignment if a == Type::Datetime && b == Type::Duration => {
                    Some(DATETIME_TYPE)
                }
                Minus | SubtractAssignment if unit(a) && a == b => Some(left),
                Multiply | MultiplyAssignment if unit(a) && numeric(b) => Some(left),
                Multiply | MultiplyAssignment if numeric(a) && unit(b) => Some(right),
                Divide | DivideAssignment if unit(a) && a == b => Some(FLOAT_TYPE),
                FloorDiv if unit(a) && a == b => Some(INT_TYPE),
                Divide | DivideAssignment | FloorDiv | Modulo if unit(a) && numeric(b) => {
                    Some(left)
                }
                Modulo if unit(a) && a == b => Some(left),
                _ => None,
            }
        };
        result.unwrap_or_else(|| {
            self.binary_op_err("incompatible scalar operation", lhs, op, rhs);
            ERROR_TYPE
        })
    }

    fn member_type(&mut self, target: TypeId, field: NodeId, allow_missing: bool) -> TypeId {
        let numeric = matches!(self.compiler.get_node(field), AstNode::Int);
        let name = crate::runtime::field_name(self.compiler, field);
        self.set_node_type_id(field, if numeric { INT_TYPE } else { STRING_TYPE });
        match self.types[target.get()] {
            Type::Any | Type::Unknown => ANY_TYPE,
            Type::Nothing if allow_missing => NOTHING_TYPE,
            Type::Record(id) if !numeric => {
                if self.open_records.contains(&id) {
                    return ANY_TYPE;
                }
                let found = self.record_types[id.get()]
                    .iter()
                    .find(|(node, _)| crate::runtime::field_name(self.compiler, *node) == name)
                    .map(|(_, ty)| *ty);
                found.unwrap_or_else(|| {
                    if allow_missing {
                        if self.compiler.optional_fields.contains(&field) {
                            NOTHING_TYPE
                        } else {
                            ANY_TYPE
                        }
                    } else {
                        self.error(format!("Record has no field `{name}`"), field);
                        ERROR_TYPE
                    }
                })
            }
            Type::List(elem) if numeric => elem,
            Type::List(elem) => {
                let field_ty = self.member_type(elem, field, allow_missing);
                self.push_type(Type::List(field_ty))
            }
            Type::Table(id) if numeric => {
                self.record_types.push(self.table_types[id.get()].clone());
                self.push_type(Type::Record(RecordTypeId::new(self.record_types.len() - 1)))
            }
            Type::Table(id) => {
                let found = self.table_types[id.get()]
                    .iter()
                    .find(|(node, _)| crate::runtime::field_name(self.compiler, *node) == name)
                    .map(|(_, ty)| *ty);
                let elem = found.unwrap_or_else(|| {
                    if allow_missing {
                        ANY_TYPE
                    } else {
                        self.error(format!("Table has no column `{name}`"), field);
                        ERROR_TYPE
                    }
                });
                self.push_type(Type::List(elem))
            }
            Type::OneOf(id) => {
                let options = self.oneof_types[id.get()].clone();
                let fields = options
                    .into_iter()
                    .map(|ty| self.member_type(ty, field, allow_missing))
                    .collect();
                self.create_oneof(fields)
            }
            _ => {
                self.error("Cell path does not apply to this value", field);
                ERROR_TYPE
            }
        }
    }

    fn typecheck_assignment(&mut self, lhs: NodeId, op: NodeId, rhs: NodeId) {
        let mut head = lhs;
        while let AstNode::MemberAccess { target, .. } = self.compiler.get_node(head) {
            head = *target;
        }
        if !matches!(self.compiler.get_node(head), AstNode::Variable) {
            self.error(
                "Assignment target must be a variable or variable cell path",
                lhs,
            );
            self.typecheck_expr(rhs, TOP_TYPE);
            return;
        }
        if self.compiler.get_span_contents(head) == b"$env" {
            self.typecheck_expr(lhs, TOP_TYPE);
            self.typecheck_expr(rhs, TOP_TYPE);
            return;
        }
        let Some(var) = self.compiler.var_resolution.get(&head) else {
            self.error("Unresolved assignment target", head);
            return;
        };
        if !self.compiler.variables[var.get()].is_mutable {
            self.error("Cannot assign to an immutable variable", lhs);
        }
        let assignment = *self.compiler.get_node(op);
        let lhs_ty = if let AstNode::MemberAccess { target, field } = self.compiler.get_node(lhs)
            && assignment == AstNode::Assignment
        {
            let target_ty = self.typecheck_expr(*target, TOP_TYPE);
            let ty = self.member_type(target_ty, *field, true);
            self.set_node_type_id(lhs, ty);
            ty
        } else {
            self.typecheck_expr(lhs, TOP_TYPE)
        };
        let result = match assignment {
            AstNode::Assignment | AstNode::AppendAssignment => {
                self.typecheck_expr(rhs, lhs_ty);
                if assignment == AstNode::AppendAssignment
                    && !self.is_subtype(lhs_ty, LIST_ANY_TYPE)
                {
                    self.error("Append assignment requires lists", op);
                }
                lhs_ty
            }
            AstNode::AddAssignment if self.types[lhs_ty.get()] == Type::String => {
                self.typecheck_expr(rhs, STRING_TYPE);
                STRING_TYPE
            }
            _ if matches!(
                self.types[lhs_ty.get()],
                Type::Duration | Type::Filesize | Type::Datetime
            ) =>
            {
                let right = self.typecheck_expr(rhs, TOP_TYPE);
                self.unit_binary_type(lhs_ty, assignment, right, lhs, op, rhs)
            }
            _ => {
                if !self.constrain_subtype(lhs_ty, NUMBER_TYPE) {
                    self.error("Compound arithmetic assignment requires numbers", lhs);
                }
                let right_ty = self.typecheck_expr(rhs, NUMBER_TYPE);
                if assignment == AstNode::DivideAssignment {
                    FLOAT_TYPE
                } else {
                    self.numeric_op_type(lhs_ty, right_ty)
                }
            }
        };
        if assignment == AstNode::Assignment
            && let AstNode::MemberAccess { target, field } = self.compiler.get_node(lhs)
            && *target == head
            && let Type::Record(id) = self.types[self.variable_types[var.get()].get()]
            && !matches!(self.compiler.get_node(*field), AstNode::Int)
            && !self.record_types[id.get()].iter().any(|(name, _)| {
                crate::runtime::field_name(self.compiler, *name)
                    == crate::runtime::field_name(self.compiler, *field)
            })
        {
            let mut fields = self.record_types[id.get()].clone();
            fields.push((*field, self.type_id_of(rhs)));
            fields.sort_by_cached_key(|(name, _)| crate::runtime::field_name(self.compiler, *name));
            self.record_types.push(fields);
            let ty = self.push_type(Type::Record(RecordTypeId::new(self.record_types.len() - 1)));
            self.variable_types[var.get()] = ty;
        }
        if !self.constrain_subtype(result, lhs_ty) {
            self.error(
                format!(
                    "Assignment result {} cannot be stored in {}",
                    self.type_to_string(result),
                    self.type_to_string(lhs_ty)
                ),
                op,
            );
        }
    }

    fn numeric_op_type(&self, lhs: TypeId, rhs: TypeId) -> TypeId {
        if matches!(
            self.types[lhs.get()],
            Type::Any | Type::Unknown | Type::Var(_)
        ) || matches!(
            self.types[rhs.get()],
            Type::Any | Type::Unknown | Type::Var(_)
        ) {
            return ANY_TYPE;
        }
        match (self.types[lhs.get()], self.types[rhs.get()]) {
            (Type::Int, Type::Int) => INT_TYPE,
            (Type::Int, Type::Float) => FLOAT_TYPE,
            (Type::Float, Type::Int) => FLOAT_TYPE,
            (Type::Float, Type::Float) => FLOAT_TYPE,
            _ => NUMBER_TYPE,
        }
    }

    fn typecheck_parameter(
        &mut self,
        node: NodeId,
        name: NodeId,
        ty: Option<NodeId>,
        default: Option<NodeId>,
        rest: bool,
    ) {
        let annotation = ty.map(|ty| self.typecheck_type(ty));
        let inferred =
            default.map(|value| self.typecheck_expr(value, annotation.unwrap_or(TOP_TYPE)));
        let element = annotation.or(inferred).unwrap_or(ANY_TYPE);
        let variable = if rest {
            self.push_type(Type::List(element))
        } else {
            element
        };
        self.variable_types[self.compiler.var_resolution[&name].get()] = variable;
        self.set_node_type_id(node, element);
    }

    fn typecheck_def(
        &mut self,
        name: NodeId,
        params: NodeId,
        in_out_types: Option<NodeId>,
        block: NodeId,
        node_id: NodeId,
    ) {
        let in_out_types = if in_out_types.is_some() {
            self.decl_types[self.compiler.decl_resolution[&name].get()].clone()
        } else {
            vec![]
        };
        if self.type_id_of(params) == UNKNOWN_TYPE {
            self.typecheck_node(params);
        }
        let loop_depth = std::mem::replace(&mut self.loop_depth, 0);
        let outer_returns = std::mem::take(&mut self.return_types);
        let input = if in_out_types.is_empty() {
            ANY_TYPE
        } else {
            self.create_oneof(in_out_types.iter().map(|io| io.in_type).collect())
        };
        self.typecheck_block_with_input(block, TOP_TYPE, input);
        let mut return_types: HashSet<_> = std::mem::replace(&mut self.return_types, outer_returns)
            .into_iter()
            .collect();
        self.loop_depth = loop_depth;
        return_types.insert(self.type_id_of(block));
        let block_out_type = self.create_oneof(return_types);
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
                out_type: block_out_type,
            }];
        } else {
            let mut in_out_type_matched = false;
            for io in &in_out_types {
                if self.constrain_subtype(block_out_type, io.out_type) {
                    in_out_type_matched = true;
                    break;
                }
            }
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
        // Runtime CellPath conversion accepts a dynamic string or nonnegative
        // integer as one member. Literal arguments are shaped by the resolver.
        if self.types[expected.get()] == Type::CellPath {
            let actual = self.typecheck_expr(arg, TOP_TYPE);
            if matches!(
                self.types[actual.get()],
                Type::String
                    | Type::Int
                    | Type::Number
                    | Type::CellPath
                    | Type::Any
                    | Type::Unknown
                    | Type::Var(_)
            ) {
                return;
            }
        }
        if matches!(
            self.compiler.ast_nodes[arg.get()],
            AstNode::Name
                | AstNode::FlagLong(_)
                | AstNode::FlagShort(_)
                | AstNode::FlagShortGroup(_)
        ) {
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
                    // Runtime signatures are checked in typecheck_call.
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
                    // Runtime signatures are checked in typecheck_call.
                }
            },
            ResolvedArg::RestParam { param, values } => match param {
                ResolvedParam::Custom(param) => {
                    let expected = self.type_id_of(*param);
                    let expected = self.subst(expected, type_substs);
                    for value in values {
                        if let AstNode::Spread(inner) = self.compiler.get_node(*value) {
                            self.typecheck_expr(*inner, LIST_ANY_TYPE);
                        } else {
                            self.check_arg_type(*value, expected);
                        }
                    }
                }
                ResolvedParam::Builtin(_param) => {
                    // Runtime signatures are checked in typecheck_call.
                }
            },
            ResolvedArg::SwitchFlagParam { .. } => {}
        }
    }
    /// Runtime types without source-backed field names stay conservative.
    fn import_runtime_type(&mut self, ty: &nu_protocol::Type) -> TypeId {
        match ty {
            nu_protocol::Type::Nothing => NOTHING_TYPE,
            nu_protocol::Type::Int => INT_TYPE,
            nu_protocol::Type::Float => FLOAT_TYPE,
            nu_protocol::Type::Number => NUMBER_TYPE,
            nu_protocol::Type::Bool => BOOL_TYPE,
            nu_protocol::Type::String => STRING_TYPE,
            nu_protocol::Type::Glob => GLOB_TYPE,
            nu_protocol::Type::Date => DATETIME_TYPE,
            nu_protocol::Type::Duration => DURATION_TYPE,
            nu_protocol::Type::Filesize => FILESIZE_TYPE,
            nu_protocol::Type::Binary => BINARY_TYPE,
            nu_protocol::Type::Closure => CLOSURE_TYPE,
            nu_protocol::Type::CellPath => CELLPATH_TYPE,
            nu_protocol::Type::List(elem) => {
                let elem = self.import_runtime_type(elem);
                self.push_type(Type::List(elem))
            }
            _ => ANY_TYPE,
        }
    }

    fn runtime_input_type(&self, ty: TypeId, depth: usize) -> nu_protocol::Type {
        use nu_protocol::Type as N;
        if depth > self.types.len() {
            return N::Any;
        }
        let nested = |ty| self.runtime_input_type(ty, depth + 1);
        match self.types[ty.get()] {
            Type::None | Type::Nothing => N::Nothing,
            Type::Int => N::Int,
            Type::Float => N::Float,
            Type::Number => N::Number,
            Type::String => N::String,
            Type::Bool => N::Bool,
            Type::Binary => N::Binary,
            Type::Duration => N::Duration,
            Type::Filesize => N::Filesize,
            Type::Datetime => N::Date,
            Type::Glob => N::Glob,
            Type::Closure => N::Closure,
            Type::CellPath => N::CellPath,
            Type::Range(_) => N::Range,
            Type::List(elem) => N::list(nested(elem)),
            Type::OneOf(id) => N::one_of(self.oneof_types[id.get()].iter().copied().map(nested)),
            Type::Record(id) => N::Record(
                self.record_types[id.get()]
                    .iter()
                    .map(|(node, ty)| {
                        (
                            crate::runtime::field_name(self.compiler, *node),
                            nested(*ty),
                        )
                    })
                    .collect(),
            ),
            Type::Table(id) => N::Table(
                self.table_types[id.get()]
                    .iter()
                    .map(|(node, ty)| {
                        (
                            crate::runtime::field_name(self.compiler, *node),
                            nested(*ty),
                        )
                    })
                    .collect(),
            ),
            Type::Var(id) => nested(self.type_vars[id.get()].lower_bound),
            _ => N::Any,
        }
    }

    fn typecheck_call(&mut self, parts: &[NodeId], node_id: NodeId, input: TypeId) -> TypeId {
        // Arguments reading $in consume the pipeline through a value capture;
        // they do not require the called command to accept that pipeline type.
        let input = if self.input_dependencies[node_id.get()] {
            NOTHING_TYPE
        } else {
            input
        };
        if self.compiler.prepared_plugin_imports.contains_key(&node_id) {
            return NOTHING_TYPE;
        }
        if self.compiler.plugin_use_help.contains_key(&node_id) {
            return STRING_TYPE;
        }
        if let Some(call_resolution) = self.compiler.call_resolution.get(&node_id) {
            if call_resolution.external && !matches!(call_resolution.decl_id, Decl::Custom(_)) {
                for part in call_resolution
                    .expanded_parts
                    .as_deref()
                    .unwrap_or(parts)
                    .iter()
                    .skip(1)
                {
                    if !matches!(
                        self.compiler.get_node(*part),
                        AstNode::FlagLong(_) | AstNode::FlagShort(_) | AstNode::FlagShortGroup(_)
                    ) {
                        self.typecheck_expr(*part, TOP_TYPE);
                    }
                }
                return BYTE_STREAM_TYPE;
            }
            let Decl::Custom(decl_id) = call_resolution.decl_id else {
                let Decl::Builtin(id) = call_resolution.decl_id else {
                    unreachable!()
                };
                let signature = self.compiler.builtins[id.get()].signature();
                for arg in &call_resolution.resolved {
                    let (values, expected): (Vec<NodeId>, Type) = match arg {
                        ResolvedArg::RequiedPosParam {
                            param: ResolvedParam::Builtin(p),
                            value,
                        } => (vec![*value], signature.required_positional[*p].shape),
                        ResolvedArg::OptionalPosParam {
                            param: ResolvedParam::Builtin(p),
                            value,
                        } => (
                            value.iter().copied().collect(),
                            signature.optional_positional[*p].shape,
                        ),
                        ResolvedArg::FlagParam {
                            param: ResolvedParam::Builtin(p),
                            value,
                        } => (
                            value.iter().copied().collect(),
                            signature.named[*p].arg.unwrap_or(Type::Bool),
                        ),
                        ResolvedArg::RestParam { values, .. } => (
                            values.clone(),
                            signature
                                .rest_positional
                                .as_ref()
                                .map_or(Type::Any, |p| p.shape),
                        ),
                        _ => continue,
                    };
                    let expected = self.push_type(expected);
                    for value in values {
                        if let AstNode::Spread(inner) = self.compiler.get_node(value) {
                            self.typecheck_expr(*inner, LIST_ANY_TYPE);
                        } else {
                            self.check_arg_type(value, expected);
                        }
                    }
                }
                let input_type = self.runtime_input_type(input, 0);
                let output = self
                    .compiler
                    .builtin_signatures
                    .get(&id)
                    .and_then(|signature| signature.get_output_type(Some(&input_type)));
                if let Some(output) = output {
                    return self.import_runtime_type(&output);
                }
                if input != NOTHING_TYPE && input != NONE_TYPE {
                    self.error(
                        format!(
                            "Command does not support {} input",
                            self.type_to_string(input)
                        ),
                        node_id,
                    );
                }
                return ANY_TYPE;
            };
            let decl_info = call_resolution.get_custom_decl_info(self.compiler);

            let type_substs = if let Some(type_params) = &decl_info.type_params {
                let mut type_substs = HashMap::new();
                for type_param in &self.compiler.get_params(*type_params).nodes {
                    let type_decl_id = self.compiler.type_resolution[type_param];
                    let var = self.new_typevar(BOTTOM_TYPE, TOP_TYPE);
                    type_substs.insert(type_decl_id, var);
                }
                type_substs
            } else {
                HashMap::new()
            };

            for resolved_arg in call_resolution.resolved.iter() {
                self.typecheck_arg(resolved_arg, &type_substs);
            }

            let pairs = self.decl_types[decl_id.get()].clone();
            let selected: Vec<_> = pairs
                .iter()
                .filter(|io| self.is_subtype(input, io.in_type))
                .map(|io| io.out_type)
                .collect();
            if selected.is_empty() {
                self.error(
                    format!(
                        "Command does not support {} input",
                        self.type_to_string(input)
                    ),
                    node_id,
                );
                return ERROR_TYPE;
            }
            let out_types = selected
                .into_iter()
                .map(|out| self.subst(out, &type_substs))
                .collect();
            self.create_oneof(out_types)
        } else {
            // external call
            for part in &parts[1..] {
                if matches!(self.compiler.ast_nodes[part.get()], AstNode::Name) {
                    self.set_node_type_id(*part, STRING_TYPE);
                } else if !matches!(
                    self.compiler.get_node(*part),
                    AstNode::FlagLong(_) | AstNode::FlagShort(_) | AstNode::FlagShortGroup(_)
                ) {
                    self.typecheck_expr(*part, TOP_TYPE);
                }
            }

            BYTE_STREAM_TYPE
        }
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
                    let id = RecordTypeId::new(self.record_types.len() - 1);
                    if field_nodes.nodes.is_empty() {
                        self.open_records.insert(id);
                    }
                    self.push_type(Type::Record(id))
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
            b"binary" => BINARY_TYPE,
            b"duration" => DURATION_TYPE,
            b"filesize" => FILESIZE_TYPE,
            b"datetime" => DATETIME_TYPE,
            b"glob" => GLOB_TYPE,
            b"path" | b"directory" => STRING_TYPE,
            b"cell-path" => CELLPATH_TYPE,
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
            b"range" => self.push_type(Type::Range(NUMBER_TYPE)),
            // _ if bytes.starts_with(b"table") => {
            //     parse_collection_shape(working_set, bytes, span, use_loc)
            // }
            _ => {
                // if bytes.contains(&b'@') {
                //     // type with completion
                // } else {
                if let Some(type_decl) = self.compiler.type_resolution.get(&name_id) {
                    match self.compiler.type_decls[type_decl.get()] {
                        TypeDecl::Param(_) => self.push_type(Type::Ref(*type_decl)),
                        TypeDecl::Alias(ty) => self.typecheck_type(ty),
                    }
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
            Type::Duration => DURATION_TYPE,
            Type::Filesize => FILESIZE_TYPE,
            Type::Datetime => DATETIME_TYPE,
            Type::Glob => GLOB_TYPE,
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
            | Type::Duration
            | Type::Filesize
            | Type::Datetime
            | Type::Glob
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
            Type::Range(elem_ty) => {
                let new_elem = self.subst(elem_ty, substs);
                if elem_ty == new_elem {
                    ty_id
                } else {
                    self.push_type(Type::Range(new_elem))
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
            (Type::Range(inner_sub), Type::Range(inner_supe))
            | (Type::List(inner_sub), Type::List(inner_supe)) => {
                self.constrain_subtype(inner_sub, inner_supe)
            }
            (Type::List(inner), Type::Table(table)) => match self.types[inner.get()] {
                Type::Any | Type::Unknown | Type::Bottom => true,
                Type::Record(record) => {
                    let fields = self.record_types[record.get()].clone();
                    let columns = self.table_types[table.get()].clone();
                    columns.iter().all(|&(name, expected)| {
                        fields
                            .iter()
                            .find(|&&(field, _)| {
                                self.compiler.get_span_contents(field)
                                    == self.compiler.get_span_contents(name)
                            })
                            .is_some_and(|&(_, actual)| self.constrain_subtype(actual, expected))
                    })
                }
                _ => false,
            },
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
                // TODO: actually add constraints?
                self.oneof_types[id.get()]
                    .clone()
                    .iter()
                    .any(|ty| self.is_subtype(sub_id, *ty))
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
            (Type::Range(inner_sub), Type::Range(inner_supe))
            | (Type::List(inner_sub), Type::List(inner_supe)) => {
                self.is_subtype(inner_sub, inner_supe)
            }
            (Type::List(inner), Type::Table(table)) => match self.types[inner.get()] {
                Type::Any | Type::Unknown | Type::Bottom => true,
                Type::Record(record) => {
                    let fields = &self.record_types[record.get()];
                    self.table_types[table.get()]
                        .iter()
                        .all(|&(name, expected)| {
                            fields
                                .iter()
                                .find(|&&(field, _)| {
                                    self.compiler.get_span_contents(field)
                                        == self.compiler.get_span_contents(name)
                                })
                                .is_some_and(|&(_, actual)| self.is_subtype(actual, expected))
                        })
                }
                _ => false,
            },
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
            | Type::Duration
            | Type::Filesize
            | Type::Datetime
            | Type::Glob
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
            Type::Range(inner_ty) => {
                let new_inner = self.eliminate_type_vars(inner_ty, max_var, use_lower);
                if inner_ty == new_inner {
                    ty_id
                } else {
                    self.push_type(Type::Range(new_inner))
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
            Type::Duration => "duration".to_string(),
            Type::Filesize => "filesize".to_string(),
            Type::Datetime => "datetime".to_string(),
            Type::Glob => "glob".to_string(),
            Type::String => "string".to_string(),
            Type::Closure => "closure".to_string(),
            Type::CellPath => "cell-path".to_string(),
            Type::List(subtype_id) => {
                format!("list<{}>", self.type_to_string(*subtype_id))
            }
            Type::Range(subtype_id) => format!("range<{}>", self.type_to_string(*subtype_id)),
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
                TypeDecl::Alias(ty) => self.type_to_string(self.type_id_of(ty)),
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
