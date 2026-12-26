use ariadne::{Label, Report, ReportKind, Source};
use new_nu_parser::errors::SourceError;
use std::process::exit;

use new_nu_parser::compiler::{Compiler, Spanned};
use new_nu_parser::lexer::{LexError, lex};
use new_nu_parser::parser::Parser;
use new_nu_parser::resolver::Resolver;
use new_nu_parser::runtime;
use new_nu_parser::typechecker::Typechecker;
use nu_protocol::{
    PipelineData, Value,
    engine::{Stack, StateWorkingSet},
    report_shell_error,
};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        #[cfg(feature = "repl")]
        {
            if let Err(error) = new_nu_parser::repl::run_repl() {
                eprintln!("{error}");
                exit(1);
            }
            return;
        }
        #[cfg(not(feature = "repl"))]
        {
            eprintln!("interactive REPL requires `--features repl`");
            return;
        }
    }
    let mut do_print = true;
    let mut do_run = false;

    for arg in &args {
        if arg == "--no-print" {
            do_print = false;
        } else if arg == "--run" {
            do_run = true;
        }
    }
    do_print &= !do_run;

    for fname in &args {
        if fname == "--no-print" || fname == "--run" {
            continue;
        }
        // Files are independent compilations; local arenas and name resolutions
        // must not be appended to the previous file's already-resolved IDs.
        let mut engine = runtime::default_context();
        let mut compiler = Compiler::with_engine(&engine);

        let contents = std::fs::read(&fname);

        let Ok(contents) = contents else {
            eprintln!("can't find {}", fname);
            exit(1);
        };

        let span_offset = compiler.span_offset();
        compiler.add_file(&fname, &contents);

        let (tokens, err) = lex(&contents, span_offset);
        if let Err(e) = err {
            let contents_str = String::from_utf8_lossy(&contents);
            report_lex_error(&fname, e, &contents_str);
            exit(1);
        }

        if do_print {
            tokens.print(&compiler.source);
        }

        let parser = Parser::new(compiler, tokens);

        compiler = parser.parse();

        if do_print {
            compiler.print();
        }

        if !compiler.errors.is_empty() {
            let contents_str = String::from_utf8_lossy(&contents);
            report_compile_errors(&fname, "parse", &contents_str, &compiler.errors, &compiler);
            exit(1);
        }

        let mut resolver = Resolver::new(&compiler);
        resolver.resolve();

        if do_print {
            resolver.print();
        }

        compiler.merge_name_bindings(resolver.to_name_bindings());

        if !compiler.errors.is_empty() {
            let contents_str = String::from_utf8_lossy(&contents);
            report_compile_errors(
                &fname,
                "resolve",
                &contents_str,
                &compiler.errors,
                &compiler,
            );
            exit(1);
        }

        let mut typechecker = Typechecker::new(&compiler);
        typechecker.typecheck();

        if do_print {
            typechecker.print();
        }
        if !typechecker.errors.is_empty() {
            let contents_str = String::from_utf8_lossy(&contents);
            report_compile_errors(
                &fname,
                "typecheck",
                &contents_str,
                &typechecker.errors,
                &compiler,
            );
            exit(1);
        }

        compiler.merge_types(typechecker.to_types());

        if !do_run && let Some(root) = compiler.root {
            let mut working_set = StateWorkingSet::new(&engine);
            match runtime::compile(&compiler, root, &mut working_set) {
                Ok(block_id) if do_print => {
                    println!("{:#?}", working_set.get_block(block_id).ir_block)
                }
                Ok(_) => (),
                Err(errors) => {
                    let contents_str = String::from_utf8_lossy(&contents);
                    report_compile_errors(&fname, "codegen", &contents_str, &errors, &compiler);
                    exit(1);
                }
            }
        }
        if do_run {
            let Some(root) = compiler.root else {
                continue;
            };
            let mut stack = Stack::new();
            let mut working_set = StateWorkingSet::new(&engine);
            let block_id = match runtime::compile(&compiler, root, &mut working_set) {
                Ok(id) => id,
                Err(errors) => {
                    let contents_str = String::from_utf8_lossy(&contents);
                    report_compile_errors(&fname, "codegen", &contents_str, &errors, &compiler);
                    exit(1);
                }
            };
            if do_print {
                println!("{:#?}", working_set.get_block(block_id).ir_block);
            }
            if let Err(error) = engine.merge_delta(working_set.render()) {
                report_shell_error(Some(&stack), &engine, &error);
                exit(1);
            }
            match runtime::evaluate_block(&engine, &mut stack, block_id, PipelineData::empty()) {
                Ok(result) => {
                    let printed = match result.body {
                        PipelineData::Value(Value::Nothing { .. }, _) => Ok(()),
                        body => body.print_raw(&engine, false, false),
                    };
                    if let Err(error) = printed {
                        report_shell_error(Some(&stack), &engine, &error);
                        exit(1);
                    }
                    if let Err(error) = nu_protocol::process::check_exit_status_future(result.exit)
                    {
                        report_shell_error(Some(&stack), &engine, &error);
                        exit(1);
                    }
                }
                Err(error) => {
                    report_shell_error(Some(&stack), &engine, &error);
                    exit(1);
                }
            }
        }
    }
}

fn report_lex_error(fname: &str, error: Spanned<LexError>, source_code: &str) {
    let error_span = error.span;
    let message = error.item;

    Report::build(
        ReportKind::Error,
        (fname, (error_span.start..error_span.start)),
    )
    .with_message(format!("Lexing error: {message:?}"))
    .with_label(
        Label::new((fname, error_span.start..error_span.end))
            .with_message(format!("Compiler err: {message:?}")),
    )
    .finish()
    .eprint((fname, Source::from(source_code)))
    .expect("Output error should be successful");
}

fn report_compile_errors(
    fname: &str,
    context: &str,
    source_code: &str,
    errors: &[SourceError],
    compiler: &Compiler,
) {
    let error_span = compiler.spans[errors[0].node_id.get()];
    let mut builder = Report::build(
        ReportKind::Error,
        (fname, (error_span.start..error_span.start)),
    )
    .with_message(format!("{context} error"));

    for e in errors {
        let error_span = compiler.spans[e.node_id.get()];
        builder = builder.with_label(
            Label::new((fname, error_span.start..error_span.end))
                .with_message(format!("Compiler err: {}", e.message)),
        );
    }
    builder
        .finish()
        .eprint((fname, Source::from(source_code)))
        .expect("Output error should be successful");
}
