//! Known extern metadata remains executable after importing it into another compiler.
use nu_protocol::{
    OutDest, PipelineData, ShellError, Signature, Span, Value,
    engine::{Argument, Call, Command, CommandType, EngineState, Stack},
};

#[derive(Clone)]
pub(super) struct KnownExternal {
    pub signature: Signature,
    pub span: Span,
}
impl Command for KnownExternal {
    fn name(&self) -> &str {
        &self.signature.name
    }
    fn signature(&self) -> Signature {
        self.signature.clone()
    }
    fn description(&self) -> &str {
        &self.signature.description
    }
    fn command_type(&self) -> CommandType {
        CommandType::External
    }
    fn decl_span(&self) -> Option<Span> {
        Some(self.span)
    }
    fn pipe_redirection(&self) -> (Option<OutDest>, Option<OutDest>) {
        (Some(OutDest::PipeRaw), None)
    }
    fn run(
        &self,
        engine: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let id = nu_engine::find_builtin_decl(engine, "run-external")
            .ok_or(ShellError::ExternalNotSupported { span: call.head })?;
        let args = call.arguments(stack).to_vec();
        let mut external = Call::build(id, call.head);
        for word in self.name().split_whitespace() {
            external.add_positional(stack, call.head, Value::string(word, call.head));
        }
        for arg in args {
            match arg {
                Argument::Flag {
                    data,
                    name,
                    short,
                    span,
                } => {
                    let name = option_name(&data[name], &data[short]);
                    external.add_positional(stack, span, Value::string(name, span));
                }
                Argument::Named {
                    data,
                    name,
                    short,
                    span,
                    val,
                    attached,
                } => {
                    let name = option_name(&data[name], &data[short]);
                    if attached {
                        external.add_positional(
                            stack,
                            span,
                            Value::string(format!("{name}={}", val.coerce_string()?), span),
                        );
                    } else {
                        external.add_positional(stack, span, Value::string(name, span));
                        external.add_positional(stack, span, val);
                    }
                }
                arg => {
                    external.add_argument(stack, arg);
                }
            }
        }
        nu_engine::eval_ir_call(engine, stack, external, input)
    }
}
fn option_name(long: &[u8], short: &[u8]) -> String {
    if long.is_empty() {
        format!("-{}", String::from_utf8_lossy(short))
    } else {
        format!("--{}", String::from_utf8_lossy(long))
    }
}
