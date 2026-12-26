//! Execute once, then offer completion from accepted frontend/runtime metadata.
use new_nu_parser::{
    compiler::Compiler,
    completions::{CompletionRequest, CompletionSession, complete},
    lexer::lex,
    parser::Parser,
    resolver::Resolver,
    runtime,
    typechecker::Typechecker,
};
use nu_protocol::{
    PipelineData, Span,
    engine::{Stack, StateWorkingSet},
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut engine = runtime::default_context();
    let mut stack = Stack::new();
    let mut session = CompletionSession::from_engine(&engine, &stack)?;
    let source = b"let record = {name: 'Ada', nested: {age: 42}}; def saved [] { $record }; alias listing = ls --all";
    let mut compiler = Compiler::with_engine(&engine);
    let offset = compiler.span_offset();
    compiler.add_file("submission.nu", source);
    let (tokens, error) = lex(source, offset);
    if let Err(error) = error {
        return Err(format!("{error:?}").into());
    }
    compiler = Parser::new(compiler, tokens).parse();
    if !compiler.errors.is_empty() {
        return Err(format!("{:?}", compiler.errors).into());
    }
    let mut resolver = Resolver::new(&compiler);
    resolver.resolve();
    compiler.merge_name_bindings(resolver.to_name_bindings());
    if !compiler.errors.is_empty() {
        return Err(format!("{:?}", compiler.errors).into());
    }
    let mut checker = Typechecker::new(&compiler);
    checker.typecheck();
    compiler.merge_types(checker.to_types());
    let root = compiler.root.ok_or("no root")?;
    let mut working_set = StateWorkingSet::new(&engine);
    let (block, bindings) = runtime::compile_with_bindings(&compiler, root, &mut working_set)
        .map_err(|errors| format!("{errors:?}"))?;
    engine.merge_delta(working_set.render())?;
    runtime::evaluate_block(&engine, &mut stack, block, PipelineData::empty())?
        .body
        .into_value(Span::unknown())?;
    session.record_submission(&compiler, &bindings, &engine, &stack)?;
    for line in ["$record.", "listing --", "sav"] {
        let candidates = complete(
            CompletionRequest {
                line,
                cursor: line.len(),
            },
            &session,
        );
        println!(
            "{line}: {}",
            candidates
                .into_iter()
                .map(|candidate| candidate.replacement)
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    Ok(())
}
