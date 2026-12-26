//! Completion playground; submission execution belongs to the embedding host.
use new_nu_parser::{
    completions::{
        CompletionSession,
        reedline::{AstValidator, ReedlineCompleter},
    },
    runtime,
};
use nu_protocol::engine::Stack;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let engine = runtime::default_context();
    let session = CompletionSession::from_engine(&engine, &Stack::new())?;
    let mut editor = reedline::Reedline::create()
        .with_completer(Box::new(ReedlineCompleter::new(session)))
        .with_validator(Box::new(AstValidator));
    let prompt = reedline::DefaultPrompt::default();
    while let Ok(signal) = editor.read_line(&prompt) {
        match signal {
            reedline::Signal::Success(line) => println!("{line}"),
            reedline::Signal::CtrlD => break,
            _ => {}
        }
    }
    Ok(())
}
