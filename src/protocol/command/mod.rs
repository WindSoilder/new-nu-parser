mod declaration;
mod def;
mod prelude;
mod signature;
mod use_;
use crate::id::BlockId;
use nu_protocol::DeprecationEntry;
use prelude::*;

pub use def::Def;
pub use use_::Use;

/// Frontend command metadata can be shared with editor completion snapshots.
pub trait Command: CommandClone + Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str {
        ""
    }
    fn signature(&self) -> Signature;
    fn extra_description(&self) -> &str {
        ""
    }
    fn command_type(&self) -> CommandType {
        CommandType::Builtin
    }
    fn block_id(&self) -> Option<BlockId> {
        None
    }
    fn attributes(&self) -> Vec<(String, Value)> {
        vec![]
    }
    fn search_terms(&self) -> Vec<&str> {
        vec![]
    }
    fn deprecation_info(&self) -> Vec<DeprecationEntry> {
        vec![]
    }
    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError>;
    fn examples(&self) -> Vec<Example<'_>> {
        vec![]
    }
}

// Cloning implementation taken from Nushell
pub trait CommandClone {
    fn clone_box(&self) -> Box<dyn Command>;
}

impl<T> CommandClone for T
where
    T: 'static + Command + Clone,
{
    fn clone_box(&self) -> Box<dyn Command> {
        Box::new(self.clone())
    }
}

impl Clone for Box<dyn Command> {
    fn clone(&self) -> Box<dyn Command> {
        self.clone_box()
    }
}

pub use declaration::{CustomInfo, Declaration, DeclarationInfo, Flag, SwitchFlag};
pub(crate) use signature::Signature;

/// Frontend signature metadata for an existing runtime declaration.
#[derive(Clone)]
pub struct RuntimeCommand(pub nu_protocol::Signature);
impl Command for RuntimeCommand {
    fn name(&self) -> &str {
        &self.0.name
    }
    fn signature(&self) -> Signature {
        fn ty(shape: &nu_protocol::SyntaxShape) -> crate::typechecker::Type {
            use crate::typechecker::Type;
            if matches!(shape, nu_protocol::SyntaxShape::RowCondition) {
                return Type::Closure;
            }
            match shape.to_type() {
                nu_protocol::Type::Int => Type::Int,
                nu_protocol::Type::Float => Type::Float,
                nu_protocol::Type::Number => Type::Number,
                nu_protocol::Type::Bool => Type::Bool,
                nu_protocol::Type::String | nu_protocol::Type::Glob => Type::String,
                nu_protocol::Type::Closure => Type::Closure,
                nu_protocol::Type::CellPath => Type::CellPath,
                _ => Type::Any,
            }
        }
        let mut signature = Signature::new(&self.0.name);
        for arg in &self.0.required_positional {
            signature = signature.required(&arg.name, ty(&arg.shape), &arg.desc);
        }
        for arg in &self.0.optional_positional {
            signature = signature.optional(&arg.name, ty(&arg.shape), &arg.desc);
        }
        if let Some(arg) = &self.0.rest_positional {
            signature = signature.rest(&arg.name, ty(&arg.shape), &arg.desc);
        }
        // Copy flags directly: several short-only flags legitimately share an
        // empty long name, and their runtime indices must remain unchanged.
        signature.named = self
            .0
            .named
            .iter()
            .map(|flag| signature::Flag {
                long: flag.long.clone(),
                short: flag.short,
                arg: flag.arg.as_ref().map(ty),
                required: flag.required,
                desc: flag.desc.clone(),
                completion: None,
                var_id: None,
                default_value: flag.default_value.clone(),
            })
            .collect();
        signature
    }
    fn run(
        &self,
        _: &EngineState,
        _: &mut Stack,
        _: &Call,
        _: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        Err(
            nu_protocol::shell_error::generic::GenericError::new_internal(
                "Frontend command metadata cannot execute",
                "Execute registered declarations through runtime::evaluate instead",
            )
            .into(),
        )
    }
}
