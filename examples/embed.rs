fn main() {
    use new_nu_parser::{
        compiler::Compiler, lexer::lex, parser::Parser, resolver::Resolver, runtime,
        typechecker::Typechecker,
    };
    use nu_protocol::{PipelineData, Span, engine::Stack};

    let mut engine = runtime::default_context();
    let source = b"def double [x: int] { $x * 2 }; double 21";
    let mut compiler = Compiler::with_engine(&engine);
    let offset = compiler.span_offset();
    compiler.add_file("example.nu", source);
    let (tokens, error) = lex(source, offset);
    assert!(error.is_ok());
    compiler = Parser::new(compiler, tokens).parse();
    assert!(compiler.errors.is_empty());
    let mut resolver = Resolver::new(&compiler);
    resolver.resolve();
    compiler.merge_name_bindings(resolver.to_name_bindings());
    assert!(compiler.errors.is_empty());
    let mut checker = Typechecker::new(&compiler);
    checker.typecheck();
    compiler.merge_types(checker.to_types());
    assert!(compiler.errors.is_empty());
    let output = runtime::evaluate(
        &compiler,
        compiler.root.expect("root"),
        &mut engine,
        &mut Stack::new(),
        PipelineData::empty(),
    )
    .expect("execution");
    assert_eq!(
        output
            .body
            .into_value(Span::unknown())
            .expect("value")
            .as_int(),
        Ok(42)
    );
}
