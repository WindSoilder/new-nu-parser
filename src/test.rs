use crate::lexer::lex;
use crate::resolver::Resolver;
use crate::runtime;
use crate::typechecker::Typechecker;
use crate::{compiler::Compiler, parser::Parser};
use nu_protocol::engine::StateWorkingSet;

use std::path::Path;

fn evaluate_example(fname: &Path) -> String {
    let engine = runtime::default_context();
    let mut compiler = Compiler::with_engine(&engine);
    let contents = std::fs::read_to_string(fname).expect("We only run tests found by glob");
    // normalize newlines
    let replaced = contents.replace("\r\n", "\n");
    let contents = replaced.as_bytes();

    let span_offset = compiler.span_offset();
    compiler.add_file(&fname.to_string_lossy(), contents);

    let (tokens, err) = lex(contents, span_offset);
    if let Err(e) = err {
        tokens.eprint(contents);
        eprintln!("Lexing error. Error: {:?}", e);
        std::process::exit(1);
    }

    let parser = Parser::new(compiler, tokens);
    compiler = parser.parse();

    let mut result = compiler.display_state();

    if !compiler.errors.is_empty() {
        return result;
    }

    let mut resolver = Resolver::new(&compiler);
    resolver.resolve();
    result.push_str(&resolver.display_state());

    compiler.merge_name_bindings(resolver.to_name_bindings());

    if !compiler.errors.is_empty() {
        return result;
    }

    let mut typechecker = Typechecker::new(&compiler);
    typechecker.typecheck();
    result.push_str(&typechecker.display_state());

    compiler.merge_types(typechecker.to_types());

    if !compiler.errors.is_empty() {
        return result;
    }

    let mut working_set = StateWorkingSet::new(&engine);
    match runtime::compile(
        &compiler,
        compiler.root.expect("parsed root"),
        &mut working_set,
    ) {
        Ok(block_id) => {
            let ir = working_set
                .get_block(block_id)
                .ir_block
                .as_ref()
                .expect("native IR");
            result.push_str(&format!(
                "==== IR ====\nregister_count: {}\nfile_count: {}\n",
                ir.register_count, ir.file_count
            ));
            for (index, instruction) in ir.instructions.iter().enumerate() {
                // Optional command contexts change runtime declaration IDs.
                // Snapshot the selected command, which is the stable semantic
                // part of a call, while execution tests verify its ID mapping.
                if let nu_protocol::ir::Instruction::Call { decl_id, src_dst } = instruction {
                    result.push_str(&format!(
                        "{index}: Call {{ command: {:?}, src_dst: {src_dst:?} }}\n",
                        working_set.get_decl(*decl_id).name()
                    ));
                } else {
                    result.push_str(&format!("{index}: {instruction:?}\n"));
                }
            }
        }
        Err(errors) => {
            result.push_str("==== IR ERRORS ====\n");
            for error in errors {
                result.push_str(&format!(
                    "{:?} (NodeId {}): {}\n",
                    error.severity,
                    error.node_id.get(),
                    error.message
                ));
            }
        }
    }

    result
}

fn evaluate_lexer(fname: &Path) -> String {
    let contents = std::fs::read_to_string(fname).expect("We only run tests found by glob");
    // normalize newlines
    let replaced = contents.replace("\r\n", "\n");
    let contents = replaced.as_bytes();

    let (tokens, err) = lex(contents, 0);
    let mut res = tokens.display(contents);

    if let Err(e) = err {
        res.push_str(&format!("Lexing error. Error: {:?}", e));
    }

    res
}

#[test]
fn test_node_output() {
    insta::glob!("../tests", "*.nu", |path| {
        insta::assert_snapshot!(evaluate_example(path));
    });
}

#[test]
fn test_lexer() {
    insta::glob!("../tests/lex", "*.nu", |path| {
        insta::assert_snapshot!(evaluate_lexer(path));
    });
}

#[test]
fn type_results_survive_compiler_merge() {
    let source = br#"
def identity [x: record<a: int>] { $x }
let record = identity {a: 1}
let table = [[a, b]; [1, "one"], [2, "two"]]
let mixed = [1, "two"]
"#;
    let mut compiler = Compiler::new();
    compiler.add_file("type-results.nu", source);
    let (tokens, error) = lex(source, 0);
    assert!(error.is_ok(), "{error:?}");
    compiler = Parser::new(compiler, tokens).parse();
    assert!(compiler.errors.is_empty(), "{:?}", compiler.errors);
    let mut resolver = Resolver::new(&compiler);
    resolver.resolve();
    compiler.merge_name_bindings(resolver.to_name_bindings());
    assert!(compiler.errors.is_empty(), "{:?}", compiler.errors);

    for _ in 0..2 {
        let mut typechecker = Typechecker::new(&compiler);
        typechecker.typecheck();
        assert!(typechecker.errors.is_empty(), "{:?}", typechecker.errors);
        compiler.merge_types(typechecker.to_types());

        let types = compiler.type_info.as_ref().expect("typechecking results");
        assert_eq!(compiler.node_types.len(), compiler.ast_nodes.len());
        assert_eq!(compiler.node_types, types.node_types);
        assert_eq!(types.variable_types.len(), compiler.variables.len());
        assert_eq!(types.decl_types.len(), compiler.decls.len());
        assert!(!types.record_types.is_empty());
        assert!(!types.table_types.is_empty());
        assert!(!types.oneof_types.is_empty());

        // Follow inferred IDs after transferring ownership to the compiler.
        // Both top-level and composite references must still address their arenas.
        for ty in &types.types {
            use crate::typechecker::Type;
            match ty {
                Type::Record(id) => assert!(id.get() < types.record_types.len()),
                Type::Table(id) => assert!(id.get() < types.table_types.len()),
                Type::OneOf(id) => assert!(id.get() < types.oneof_types.len()),
                Type::AllOf(id) => assert!(id.get() < types.allof_types.len()),
                Type::Var(id) => assert!(id.get() < types.type_vars.len()),
                _ => {}
            }
        }
    }
}
