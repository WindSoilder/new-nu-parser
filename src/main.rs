use ariadne::{Label, Report, ReportKind, Source};
use new_nu_parser::errors::SourceError;
use std::path::PathBuf;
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

#[derive(Default)]
struct Options {
    run: bool,
    no_print: bool,
    help: bool,
    command: Option<String>,
    files: Vec<String>,
    registry: Option<PathBuf>,
    plugins: Vec<PathBuf>,
}

impl Options {
    fn parse(args: impl IntoIterator<Item = String>) -> Result<Self, String> {
        let mut options = Self::default();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--" => {
                    options.files.extend(args);
                    break;
                }
                "--run" => options.run = true,
                "--no-print" => options.no_print = true,
                "--help" | "-h" => options.help = true,
                "--commands" | "-c" => {
                    options.command = Some(args.next().ok_or("-c requires source text")?);
                    options.run = true;
                }
                "--plugin-config" => {
                    options.registry =
                        Some(args.next().ok_or("--plugin-config requires a path")?.into());
                }
                "--plugins" => {
                    options.plugins.push(
                        args.next()
                            .ok_or("--plugins requires an executable path")?
                            .into(),
                    );
                }
                _ if arg.starts_with('-') => return Err(format!("unknown option: {arg}")),
                _ => options.files.push(arg),
            }
        }
        if options.command.is_some() && !options.files.is_empty() {
            return Err("use either -c or script files".into());
        }
        Ok(options)
    }
}

fn main() {
    let options = Options::parse(std::env::args().skip(1)).unwrap_or_else(|error| {
        eprintln!("{error}");
        exit(2);
    });
    if options.help {
        println!(
            "Usage: new-nu-parser [--run] [--no-print] [--plugin-config PATH] [--plugins EXECUTABLE] [FILE ...]\n       new-nu-parser [--plugin-config PATH] [--plugins EXECUTABLE] -c SOURCE\n\nNo source starts the interactive REPL (requires --features repl).\nPlugin options require --features plugin. Repeat --plugins to load several executables.\nUse --plugin-config to select a registry; plugin add creates it when absent."
        );
        return;
    }
    #[cfg(not(feature = "plugin"))]
    if options.registry.is_some() || !options.plugins.is_empty() {
        eprintln!("plugin options require `--features plugin`");
        exit(2);
    }
    #[cfg(feature = "plugin")]
    let plugin_options = new_nu_parser::plugins::PluginOptions {
        registry: options.registry,
        executables: options.plugins,
    };
    if options.files.is_empty() && options.command.is_none() {
        #[cfg(feature = "repl")]
        {
            #[cfg(feature = "plugin")]
            let result = new_nu_parser::repl::run_repl_with_plugins(&plugin_options);
            #[cfg(not(feature = "plugin"))]
            let result = new_nu_parser::repl::run_repl();
            if let Err(error) = result {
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
    let do_run = options.run;
    let do_print = !options.no_print && !do_run;
    let sources: Vec<_> = if let Some(command) = options.command {
        vec![("<command>".to_owned(), Some(command))]
    } else {
        options.files.into_iter().map(|name| (name, None)).collect()
    };

    for (fname, command) in sources {
        // Files are independent compilations; local arenas and name resolutions
        // must not be appended to the previous file's already-resolved IDs.
        let mut engine = runtime::default_context();
        #[cfg(feature = "plugin")]
        let _plugin_signals = new_nu_parser::plugin_signals::install_ctrlc(&mut engine)
            .unwrap_or_else(|error| {
                report_shell_error(None, &engine, &error);
                exit(1);
            });
        let mut stack = Stack::new();
        #[cfg(feature = "plugin")]
        if let Err(error) = plugin_options.initialize(&mut engine, &mut stack) {
            report_shell_error(Some(&stack), &engine, &error);
            exit(1);
        }
        let mut compiler = Compiler::with_engine(&engine);

        let contents =
            command.map_or_else(|| std::fs::read(&fname), |source| Ok(source.into_bytes()));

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

        let mut working_set = StateWorkingSet::new(&engine);
        #[cfg(feature = "plugin")]
        if let Err(errors) = new_nu_parser::plugin_imports::prepare_with_stack(
            &mut compiler,
            &mut working_set,
            &stack,
        ) {
            let contents_str = String::from_utf8_lossy(&contents);
            report_compile_errors(&fname, "plugin", &contents_str, &errors, &compiler);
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
        #[cfg(feature = "plugin")]
        if let Err(error) = new_nu_parser::plugins::stop_plugins(&engine) {
            report_shell_error(Some(&stack), &engine, &error);
            exit(1);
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
