use super::normalize_cursor;
use crate::{
    compiler::{Compiler, Span},
    id::NodeId,
    parser::AstNode,
};
use std::ops::Range;

/// The structural role of the editing position, before semantic providers run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SiteKind {
    None,
    Command,
    Argument,
    Flag,
    Variable,
    Member,
    Redirection,
}

/// A query result over local AST nodes, with buffer-relative edit coordinates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionSite {
    pub kind: SiteKind,
    pub node: Option<NodeId>,
    pub enclosing_call: Option<NodeId>,
    /// Index in `Call::parts`, including a possible empty trailing slot.
    /// This is not yet an index into the callee's positional signature.
    pub part_index: Option<usize>,
    /// A preceding flag whose value may own this slot, pending signature lookup.
    pub preceding_flag: Option<NodeId>,
    pub member_target: Option<NodeId>,
    /// Reachable ancestors, outermost first, including lexical block nodes.
    pub contexts: Vec<NodeId>,
    pub replacement: Range<usize>,
    pub prefix: String,
    pub cursor: usize,
}

/// Resolve ownership structurally from the current root; never scan the arena
/// for an unrelated node with a convenient span.
pub fn resolve_site(
    compiler: &Compiler,
    buffer_span: Span,
    line: &str,
    cursor: usize,
) -> CompletionSite {
    let cursor = normalize_cursor(line, cursor);
    let mut query = SiteQuery {
        compiler,
        buffer_span,
        line,
        cursor: buffer_span.start + cursor,
    };
    let mut site = CompletionSite {
        kind: SiteKind::Command,
        node: None,
        enclosing_call: None,
        part_index: None,
        preceding_flag: None,
        member_target: None,
        contexts: Vec::new(),
        replacement: cursor..cursor,
        prefix: String::new(),
        cursor,
    };
    if let Some(root) = compiler.root {
        query.visit(root, &mut site, SiteKind::Command);
    }
    site
}

struct SiteQuery<'a> {
    compiler: &'a Compiler,
    buffer_span: Span,
    line: &'a str,
    cursor: usize,
}

impl SiteQuery<'_> {
    fn contains(&self, node: NodeId) -> bool {
        let span = self.compiler.get_span(node);
        span.start <= self.cursor && self.cursor <= span.end
    }

    fn touched(&self, nodes: &[NodeId]) -> Option<NodeId> {
        // At a shared boundary, the later starting sibling owns the cursor.
        // Comments are explicitly represented and suppress all other routing.
        nodes
            .iter()
            .copied()
            .filter(|&node| self.contains(node))
            .max_by_key(|&node| {
                let span = self.compiler.get_span(node);
                (
                    matches!(self.compiler.get_node(node), AstNode::Comment),
                    span.start,
                )
            })
    }

    fn set(&self, site: &mut CompletionSite, kind: SiteKind, node: Option<NodeId>, span: Span) {
        let start = span
            .start
            .saturating_sub(self.buffer_span.start)
            .min(self.line.len());
        let end = span
            .end
            .saturating_sub(self.buffer_span.start)
            .min(self.line.len())
            .max(start);
        let start = normalize_cursor(self.line, start);
        let end = normalize_cursor(self.line, end);
        let prefix_end = site.cursor.min(end).max(start);
        site.kind = kind;
        site.node = node;
        site.replacement = start..end;
        site.prefix = self
            .line
            .get(start..prefix_end)
            .unwrap_or_default()
            .to_owned();
    }

    fn point(&self, site: &mut CompletionSite, kind: SiteKind) {
        self.set(site, kind, None, Span::new(self.cursor, self.cursor));
    }

    fn word_span(&self, node: NodeId) -> Span {
        let mut span = self.compiler.get_span(node);
        if matches!(
            self.compiler.get_node(node),
            AstNode::String | AstNode::RawString
        ) {
            let source = self
                .compiler
                .source
                .get(span.start..span.end)
                .unwrap_or_default();
            if let Some(&quote @ (b'\'' | b'"' | b'`')) = source.first() {
                span.start += 1;
                if source.len() > 1 && source.last() == Some(&quote) {
                    span.end -= 1;
                }
            } else if matches!(self.compiler.get_node(node), AstNode::RawString)
                && let Some(open) = source.iter().position(|&b| b == b'\'')
            {
                span.start += open + 1;
                let suffix_len = open;
                if source.len() >= open + 1 + suffix_len
                    && source[source.len() - suffix_len] == b'\''
                {
                    span.end -= suffix_len;
                }
            }
        }
        span
    }

    fn visit(&mut self, node: NodeId, site: &mut CompletionSite, fallback: SiteKind) {
        site.contexts.push(node);
        match *self.compiler.get_node(node) {
            AstNode::Comment => self.set(
                site,
                SiteKind::None,
                Some(node),
                self.compiler.get_span(node),
            ),
            AstNode::Variable => self.set(
                site,
                SiteKind::Variable,
                Some(node),
                self.compiler.get_span(node),
            ),
            AstNode::MemberAccess { target, field } => {
                let target_span = self.compiler.get_span(target);
                if self.cursor <= target_span.end {
                    self.visit(target, site, fallback);
                } else {
                    site.member_target = Some(target);
                    self.set(site, SiteKind::Member, Some(field), self.word_span(field));
                }
            }
            AstNode::FlagLong(_) | AstNode::FlagShort(_) | AstNode::FlagShortGroup(_) => {
                self.set(
                    site,
                    SiteKind::Flag,
                    Some(node),
                    self.compiler.get_span(node),
                );
            }
            AstNode::NamedValue { name, value } => {
                if self.cursor <= self.compiler.get_span(name).end {
                    self.visit(name, site, SiteKind::Flag);
                } else {
                    site.preceding_flag = Some(name);
                    self.visit(value, site, SiteKind::Argument);
                }
            }
            AstNode::Call(call) | AstNode::PluginUse(call) => {
                let parts = &self.compiler.calls[call.get()].parts;
                site.enclosing_call = Some(node);
                site.preceding_flag = None;
                if let Some(touched) = self.touched(parts) {
                    let index = parts
                        .iter()
                        .position(|&part| part == touched)
                        .unwrap_or_default();
                    site.part_index = Some(index);
                    if index > 0 {
                        let previous = parts[index - 1];
                        if is_flag(self.compiler.get_node(previous)) {
                            site.preceding_flag = Some(previous);
                        }
                    }
                    self.visit(
                        touched,
                        site,
                        if index == 0 {
                            SiteKind::Command
                        } else {
                            SiteKind::Argument
                        },
                    );
                } else {
                    let index = parts
                        .iter()
                        .position(|&part| self.compiler.get_span(part).start >= self.cursor)
                        .unwrap_or(parts.len());
                    site.part_index = Some(index);
                    if index > 0 && is_flag(self.compiler.get_node(parts[index - 1])) {
                        site.preceding_flag = Some(parts[index - 1]);
                    }
                    self.point(
                        site,
                        if index == 0 {
                            SiteKind::Command
                        } else {
                            SiteKind::Argument
                        },
                    );
                }
            }
            AstNode::Use { head, members } | AstNode::Hide { head, members } => {
                let nodes: Vec<_> = std::iter::once(head)
                    .chain(self.compiler.calls[members.get()].parts.iter().copied())
                    .collect();
                if let Some(touched) = self.touched(&nodes) {
                    self.visit(touched, site, SiteKind::Argument);
                } else {
                    self.point(site, SiteKind::Argument);
                }
            }
            AstNode::StringInterp(interp) => {
                let interp = &self.compiler.string_interps[interp.get()];
                if let Some(part) = self.touched(&interp.parts) {
                    if interp.chunks.contains(&part) {
                        self.set(
                            site,
                            SiteKind::None,
                            Some(part),
                            self.compiler.get_span(part),
                        );
                    } else {
                        self.visit(part, site, SiteKind::Command);
                    }
                } else {
                    self.point(site, SiteKind::None);
                }
            }
            AstNode::OutRedirect { target, .. }
            | AstNode::ErrRedirect { target, .. }
            | AstNode::OutErrRedirect { target, .. } => {
                self.visit(target, site, SiteKind::Redirection)
            }
            AstNode::Block(block) => {
                if let Some(child) = self.touched(&self.compiler.blocks[block.get()].nodes) {
                    self.visit(child, site, SiteKind::Command);
                } else {
                    self.point(site, SiteKind::Command);
                }
            }
            AstNode::Garbage => self.set(site, fallback, Some(node), self.compiler.get_span(node)),
            AstNode::Name | AstNode::String | AstNode::RawString => {
                self.set(site, fallback, Some(node), self.word_span(node));
            }
            _ => {
                let children = children(self.compiler, node);
                if let Some(child) = self.touched(&children) {
                    let child_role = if matches!(
                        self.compiler.get_node(node),
                        AstNode::List(_) | AstNode::Table(_) | AstNode::Record(_)
                    ) {
                        SiteKind::Argument
                    } else {
                        fallback
                    };
                    self.visit(child, site, child_role);
                } else if matches!(
                    self.compiler.get_node(node),
                    AstNode::Pipeline(_) | AstNode::PipeElement { .. }
                ) {
                    self.point(site, SiteKind::Command);
                } else {
                    self.point(site, SiteKind::None);
                }
            }
        }
    }
}

fn is_flag(node: &AstNode) -> bool {
    matches!(
        node,
        AstNode::FlagLong(_) | AstNode::FlagShort(_) | AstNode::FlagShortGroup(_)
    )
}

/// Local structural children. Payload arenas are storage for AstNode children,
/// not a separate upstream syntax representation.
pub(crate) fn children(compiler: &Compiler, node: NodeId) -> Vec<NodeId> {
    match *compiler.get_node(node) {
        AstNode::Block(id) => compiler.blocks[id.get()].nodes.clone(),
        AstNode::Call(id) | AstNode::PluginUse(id) => compiler.calls[id.get()].parts.clone(),
        AstNode::Module { name, block } => std::iter::once(name)
            .chain(block)
            .chain(
                compiler
                    .prepared_sources
                    .get(&node)
                    .map(|source| source.root),
            )
            .collect(),
        AstNode::Use { head, members } | AstNode::Hide { head, members } => std::iter::once(head)
            .chain(compiler.calls[members.get()].parts.iter().copied())
            .chain(
                compiler
                    .prepared_sources
                    .get(&node)
                    .map(|source| source.root),
            )
            .collect(),
        AstNode::Overlay(action) => action
            .children()
            .into_iter()
            .chain(compiler.prepared_sources.get(&node).map(|s| s.root))
            .collect(),
        AstNode::Export(inner) => inner.into_iter().collect(),
        AstNode::ExportEnv { block } => vec![block],
        AstNode::Source { path, .. } => std::iter::once(path)
            .chain(
                compiler
                    .prepared_sources
                    .get(&node)
                    .map(|source| source.root),
            )
            .collect(),
        AstNode::Run { arguments, .. } => compiler.calls[arguments.get()]
            .parts
            .iter()
            .copied()
            .chain(
                compiler
                    .prepared_sources
                    .get(&node)
                    .map(|source| source.root),
            )
            .collect(),
        AstNode::Params(id) => compiler.params[id.get()].nodes.clone(),
        AstNode::InOutTypes(id) => compiler.in_out_types[id.get()].nodes.clone(),
        AstNode::TypeArgs(id) => compiler.type_args[id.get()].args.clone(),
        AstNode::StringInterp(id) => compiler.string_interps[id.get()].parts.clone(),
        AstNode::List(id) => compiler.lists[id.get()].items.clone(),
        AstNode::Table(id) => {
            let table = &compiler.tables[id.get()];
            std::iter::once(table.header)
                .chain(table.cols.iter().flatten().copied())
                .collect()
        }
        AstNode::Record(id) => compiler.records[id.get()]
            .pairs
            .iter()
            .flat_map(|&(key, val)| [key, val])
            .collect(),
        AstNode::Match(id) => {
            let m = &compiler.matches[id.get()];
            std::iter::once(m.target)
                .chain(m.match_arms.iter().flat_map(|&(key, val)| [key, val]))
                .collect()
        }
        AstNode::Pipeline(id) => compiler.pipelines[id.get()].nodes.clone(),
        AstNode::Let {
            variable_name,
            ty,
            initializer,
            ..
        }
        | AstNode::Const {
            variable_name,
            ty,
            initializer,
        } => std::iter::once(variable_name)
            .chain(ty)
            .chain([initializer])
            .collect(),
        AstNode::TypeAlias { name, ty } => vec![name, ty],
        AstNode::Collect { closure, .. } => closure.into_iter().collect(),
        AstNode::Where { predicate } | AstNode::Not(predicate) => vec![predicate],
        AstNode::RowCondition { block, .. } => vec![block],
        AstNode::While { condition, block } => vec![condition, block],
        AstNode::For {
            variable,
            range,
            block,
        } => vec![variable, range, block],
        AstNode::Loop { block } => vec![block],
        AstNode::Return(inner) | AstNode::Exit { code: inner, .. } => inner.into_iter().collect(),
        AstNode::Def {
            attributes,
            name,
            type_params,
            params,
            in_out_types,
            block,
            ..
        } => {
            let mut nodes = attributes
                .map(|id| compiler.attributes[id.get()].nodes.clone())
                .unwrap_or_default();
            nodes.extend(
                std::iter::once(name)
                    .chain(type_params)
                    .chain([params])
                    .chain(in_out_types)
                    .chain([block]),
            );
            nodes
        }
        AstNode::Extern { name, params } => vec![name, params],
        AstNode::FlagParam {
            long,
            short,
            ty,
            custom_completion,
            default,
        } => std::iter::once(long)
            .chain(short)
            .chain(ty)
            .chain(custom_completion)
            .chain(default)
            .collect(),
        AstNode::SwitchFlagParam { long, short } => std::iter::once(long).chain(short).collect(),
        AstNode::PosParam {
            name,
            ty,
            custom_completion,
            default,
            ..
        } => std::iter::once(name)
            .chain(ty)
            .chain(custom_completion)
            .chain(default)
            .collect(),
        AstNode::RestParam {
            name,
            ty,
            custom_completion,
        } => std::iter::once(name)
            .chain(ty)
            .chain(custom_completion)
            .collect(),
        AstNode::Closure { params, block } => params.into_iter().chain([block]).collect(),
        AstNode::Alias { new_name, old_name } => vec![new_name, old_name],
        AstNode::FlagLong(inner)
        | AstNode::FlagShort(inner)
        | AstNode::FlagShortGroup(inner)
        | AstNode::Spread(inner)
        | AstNode::Statement(inner) => vec![inner],
        AstNode::NamedValue { name, value } => vec![name, value],
        AstNode::BinaryOp { lhs, op, rhs } => vec![lhs, op, rhs],
        AstNode::Range { lhs, rhs } | AstNode::InOutType(lhs, rhs) => vec![lhs, rhs],
        AstNode::MemberAccess { target, field } => vec![target, field],
        AstNode::If {
            condition,
            then_block,
            else_block,
        } => std::iter::once(condition)
            .chain([then_block])
            .chain(else_block)
            .collect(),
        AstNode::Try {
            try_block,
            catch_block,
            finally_block,
        } => std::iter::once(try_block)
            .chain(catch_block)
            .chain(finally_block)
            .collect(),
        AstNode::PipeElement { expr, redirection } => {
            std::iter::once(expr).chain(redirection).collect()
        }
        AstNode::OutRedirect { target, .. }
        | AstNode::ErrRedirect { target, .. }
        | AstNode::OutErrRedirect { target, .. } => vec![target],
        AstNode::Type { name, args, .. } => std::iter::once(name).chain(args).collect(),
        AstNode::RecordType { fields, .. } | AstNode::TableType { fields, .. } => vec![fields],
        _ => Vec::new(),
    }
}
