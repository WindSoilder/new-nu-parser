//! Translate local module/export IDs into protocol metadata after declarations
//! and constants have stable runtime IDs. Executable bodies remain local IR.
use super::RuntimeBindings;
use crate::{compiler::Compiler, errors::SourceError, id::NodeId, ir_generator::source_error};
use nu_protocol::{Module, ModuleId, engine::StateWorkingSet, parser_path::ParserPath};
use std::collections::HashSet;

pub(super) fn register(
    c: &Compiler,
    b: &mut RuntimeBindings,
    ws: &mut StateWorkingSet<'_>,
) -> Result<(), Vec<SourceError>> {
    let mut active = HashSet::new();
    let mut roots: Vec<_> = c.modules.keys().copied().collect();
    roots.sort();
    for root in roots {
        module(c, b, ws, root, &mut active).map_err(|e| vec![e])?;
    }
    Ok(())
}
fn module(
    c: &Compiler,
    b: &mut RuntimeBindings,
    ws: &mut StateWorkingSet<'_>,
    root: NodeId,
    active: &mut HashSet<NodeId>,
) -> Result<ModuleId, SourceError> {
    if let Some(&id) = b.modules.get(&root) {
        return Ok(id);
    }
    if let Some(&id) = c.sources.native_modules.get(&root) {
        b.modules.insert(root, id);
        return Ok(id);
    }
    if !active.insert(root) {
        return Err(source_error(root, "Cyclic module export graph"));
    }
    let exports = c
        .modules
        .get(&root)
        .ok_or_else(|| source_error(root, "Module has no resolved exports"))?;
    let mut m = Module::new(exports.name.clone());
    m.span = Some(b.span(c.get_span(root)));
    for (name, node) in &exports.declarations {
        if let Some(id) = c
            .decl_resolution
            .get(node)
            .and_then(|id| b.declarations.get(id))
            .copied()
        {
            if name == b"main" {
                m.main = Some(id);
            } else {
                m.add_decl(name.clone(), id);
            }
        } else {
            // Keep unsupported persistent aliases visible as such. An engine
            // import must report the gap rather than silently omit an export.
            ws.enter_scope();
            let id = ws.add_decl(Box::new(PersistedAlias {
                name: String::from_utf8_lossy(name).into_owned(),
            }));
            ws.exit_scope();
            m.add_decl(name.clone(), id);
        }
    }
    for (name, builtin) in &exports.runtime_commands {
        if let Some(&id) = b.builtins.get(builtin) {
            if name == b"main" {
                m.main = Some(id);
            } else {
                m.add_decl(name.clone(), id);
            }
        }
    }
    for (name, node) in &exports.constants {
        if let Some(id) = c
            .var_resolution
            .get(node)
            .and_then(|id| b.variables.get(id))
            .copied()
        {
            m.add_variable(name.clone(), id);
        }
    }
    for (name, node) in &exports.types {
        if let Some(id) = c.type_resolution.get(node)
            && let crate::resolver::TypeDecl::Alias(ty) = c.type_decls[id.get()]
            && let Some(types) = &c.type_info
        {
            let shape = super::definitions::annotation_shape(c, ty, &mut HashSet::new())
                .unwrap_or_else(|| {
                    super::runtime_type(c, types, c.node_types[ty.get()]).to_shape()
                });
            ws.enter_scope();
            let id = ws.add_type_alias(nu_protocol::TypeAlias {
                name: String::from_utf8_lossy(name).into_owned(),
                shape,
                span: b.span(c.get_span(*node)),
            });
            ws.exit_scope();
            m.add_type_alias(name.clone(), id);
        }
    }
    for (name, &body) in &exports.modules {
        m.add_submodule(name.clone(), module(c, b, ws, body, active)?);
    }
    for body in &exports.env_blocks {
        if let Some(&id) = b.blocks.get(body) {
            m.add_env_block(id);
        }
    }
    if let Some(file) = c.sources.files.get(&root) {
        let local = c.get_span(root);
        if let Some(mapping) = b
            .sources
            .iter()
            .find(|s| s.local.start <= local.start && local.end <= s.local.end)
        {
            m.file = Some((ParserPath::RealPath(file.path.clone()), mapping.file));
        }
    }
    ws.enter_scope();
    let id = ws.add_module(&String::from_utf8_lossy(&exports.name), m, Vec::new());
    ws.exit_scope();
    b.modules.insert(root, id);
    active.remove(&root);
    Ok(id)
}

#[derive(Clone)]
struct PersistedAlias {
    name: String,
}
impl nu_protocol::engine::Command for PersistedAlias {
    fn name(&self) -> &str {
        &self.name
    }
    fn description(&self) -> &str {
        "Alias metadata awaiting local persistent expansion support"
    }
    fn signature(&self) -> nu_protocol::Signature {
        nu_protocol::Signature::build(&self.name).rest(
            "args",
            nu_protocol::SyntaxShape::Any,
            "Alias arguments",
        )
    }
    fn run(
        &self,
        _: &nu_protocol::engine::EngineState,
        _: &mut nu_protocol::engine::Stack,
        call: &nu_protocol::engine::Call,
        _: nu_protocol::PipelineData,
    ) -> Result<nu_protocol::PipelineData, nu_protocol::ShellError> {
        Err(nu_protocol::ShellError::NushellFailedSpanned {
            msg: "Persisted alias expansion is not implemented by this frontend".into(),
            label: self.name.clone(),
            span: call.head,
        })
    }
}

pub(super) fn is_unsupported_alias(command: &dyn nu_protocol::engine::Command) -> bool {
    (command as &dyn std::any::Any).is::<PersistedAlias>()
}
