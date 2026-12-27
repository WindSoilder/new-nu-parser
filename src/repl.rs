//! Interactive execution host built on this crate's parser and direct IR runtime.

use crate::{
    compiler::Compiler,
    completions::{CompletionRequest, CompletionSession, complete_with_diagnostics},
    lexer::lex,
    parser::Parser,
    resolver::Resolver,
    runtime,
    typechecker::Typechecker,
};
use nu_protocol::{
    PipelineData, Span, Value, VarId,
    engine::{EngineState, Stack, StateWorkingSet},
};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmissionOutcome {
    Empty,
    Executed,
    /// The submitted command requested that the interactive shell exit.
    ///
    /// Embedders can observe the requested process exit code without this
    /// library terminating their process. The terminal REPL handles this
    /// outcome by ending its loop.
    Exit {
        code: i32,
    },
}

#[derive(Debug, Clone)]
pub struct ReplError {
    pub stage: &'static str,
    pub message: String,
}

impl std::fmt::Display for ReplError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.stage, self.message)
    }
}
impl std::error::Error for ReplError {}

/// Persistent runtime state for an interactive session.
///
/// Top-level variables are seeded into later frontend submissions. Aliases are
/// currently scoped to the submission that declares them because the runtime
/// backend does not yet expose a local alias registration API.
pub struct ReplHost {
    engine: EngineState,
    stack: Stack,
    completion: CompletionSession,
    /// Name to runtime variable ID and mutability for visible top-level vars.
    frontend_variables: BTreeMap<String, (VarId, bool)>,
    entry: usize,
}

impl ReplHost {
    pub fn new() -> Result<Self, ReplError> {
        let engine = runtime::default_context();
        let stack = Stack::new();
        Self::with_context(engine, stack)
    }

    /// Initialize plugins before capturing command and completion metadata.
    #[cfg(feature = "plugin")]
    pub fn with_plugins(options: &crate::plugins::PluginOptions) -> Result<Self, ReplError> {
        let mut engine = runtime::default_context();
        let mut stack = Stack::new();
        options
            .initialize(&mut engine, &mut stack)
            .map_err(|error| ReplError {
                stage: "plugin",
                message: error.to_string(),
            })?;
        Self::with_context(engine, stack)
    }

    /// Adopt an already configured runtime, including host-registered plugins.
    pub fn with_context(engine: EngineState, stack: Stack) -> Result<Self, ReplError> {
        let completion =
            CompletionSession::from_engine(&engine, &stack).map_err(|error| ReplError {
                stage: "session",
                message: error.to_string(),
            })?;
        Ok(Self {
            engine,
            stack,
            completion,
            frontend_variables: BTreeMap::new(),
            entry: 0,
        })
    }

    pub fn engine(&self) -> &EngineState {
        &self.engine
    }
    pub fn stack(&self) -> &Stack {
        &self.stack
    }
    pub fn completion_session(&self) -> &CompletionSession {
        &self.completion
    }

    /// Strictly compile, register, and execute one accepted editor buffer.
    pub fn submit(&mut self, source: &str) -> Result<SubmissionOutcome, ReplError> {
        self.engine.reset_signals();
        if source.trim().is_empty() {
            return Ok(SubmissionOutcome::Empty);
        }
        if let Some(outcome) = self.try_auto_cd(source)? {
            return Ok(outcome);
        }
        let started = Instant::now();

        let mut compiler = Compiler::with_engine(&self.engine);
        for (name, (runtime, mutable)) in &self.frontend_variables {
            compiler.seed_variable(name.as_bytes(), *runtime, *mutable);
        }
        let filename = format!("repl_entry #{}", self.entry);
        self.entry = self.entry.wrapping_add(1);
        let offset = compiler.span_offset();
        compiler.add_file(&filename, source.as_bytes());
        let (tokens, lexical) = lex(source.as_bytes(), offset);
        if let Err(error) = lexical {
            return Err(ReplError {
                stage: "lex",
                message: format!("{error:?}"),
            });
        }
        compiler = Parser::new(compiler, tokens).parse();
        if !compiler.errors.is_empty() {
            return Err(ReplError {
                stage: "parse",
                message: format!("{:?}", compiler.errors),
            });
        }
        let cwd = self
            .engine
            .cwd(Some(&self.stack))
            .map_err(|error| ReplError {
                stage: "import",
                message: error.to_string(),
            })?
            .into_std_path_buf();
        let directories = crate::modules::library_directories(&self.engine, &self.stack);
        compiler = crate::modules::prepare_with_engine(compiler, &directories, &cwd, &self.engine);
        if !compiler.errors.is_empty() {
            return Err(ReplError {
                stage: "import",
                message: format!("{:?}", compiler.errors),
            });
        }
        let mut working_set = StateWorkingSet::new(&self.engine);
        #[cfg(feature = "plugin")]
        crate::plugin_imports::prepare_with_stack(&mut compiler, &mut working_set, &self.stack)
            .map_err(|errors| ReplError {
                stage: "plugin",
                message: format!("{errors:?}"),
            })?;
        let mut resolver = Resolver::with_seeded_bindings(&compiler);
        resolver.resolve();
        compiler.replace_name_bindings(resolver.to_name_bindings());
        if !compiler.errors.is_empty() {
            return Err(ReplError {
                stage: "resolve",
                message: format!("{:?}", compiler.errors),
            });
        }
        let mut checker = Typechecker::new(&compiler);
        checker.typecheck();
        compiler.merge_types(checker.to_types());
        if !compiler.errors.is_empty() {
            return Err(ReplError {
                stage: "typecheck",
                message: format!("{:?}", compiler.errors),
            });
        }
        let root = compiler.root.ok_or_else(|| ReplError {
            stage: "parse",
            message: "submission has no root".into(),
        })?;
        let (block, bindings) = runtime::compile_with_bindings(&compiler, root, &mut working_set)
            .map_err(|errors| ReplError {
            stage: "codegen",
            message: format!("{errors:?}"),
        })?;
        self.engine
            .merge_delta(working_set.render())
            .map_err(|error| ReplError {
                stage: "register",
                message: error.to_string(),
            })?;
        let execution =
            runtime::evaluate_block(&self.engine, &mut self.stack, block, PipelineData::empty());
        // The working-set delta is already committed at this point. Preserve
        // completion/session metadata even when execution reports a runtime
        // error, since side effects and declarations are not transactional.
        let session_result = self
            .completion
            .record_submission(&compiler, &bindings, &self.engine, &self.stack)
            .map_err(|error| ReplError {
                stage: "session",
                message: error,
            })
            .and_then(|_| {
                self.completion
                    .refresh(&self.engine, &self.stack)
                    .map_err(|error| ReplError {
                        stage: "session",
                        message: error.to_string(),
                    })
            });
        if let Some(root_frame) = compiler.scope.iter().find(|frame| frame.node_id == root) {
            for (name, node) in &root_frame.variables {
                if let (Some(local), Some(runtime)) = (
                    compiler.var_resolution.get(node),
                    bindings.variables.get(&compiler.var_resolution[node]),
                ) {
                    self.frontend_variables.insert(
                        String::from_utf8_lossy(name).into_owned(),
                        (*runtime, compiler.variables[local.get()].is_mutable),
                    );
                }
            }
        }
        let result = match execution {
            Ok(result) => result,
            Err(nu_protocol::ShellError::Exit { code, .. }) => {
                self.set_repl_status(started.elapsed(), code);
                return Ok(SubmissionOutcome::Exit { code });
            }
            Err(error) => {
                self.set_repl_status(started.elapsed(), 1);
                return Err(ReplError {
                    stage: "runtime",
                    message: error.to_string(),
                });
            }
        };
        session_result?;
        let printed = match result.body {
            PipelineData::Value(Value::Nothing { .. }, _) => Ok(()),
            body => {
                let no_newline = matches!(&body, PipelineData::ByteStream(..));
                body.print_table(&self.engine, &mut self.stack, no_newline, false)
            }
        };
        if let Err(error) = printed {
            self.set_repl_status(started.elapsed(), 1);
            return Err(ReplError {
                stage: "output",
                message: error.to_string(),
            });
        }
        if let Err(error) = nu_protocol::process::check_exit_status_future(result.exit) {
            self.set_repl_status(started.elapsed(), 1);
            return Err(ReplError {
                stage: "runtime",
                message: error.to_string(),
            });
        }
        self.set_repl_status(started.elapsed(), 0);
        Ok(SubmissionOutcome::Executed)
    }

    fn set_repl_status(&mut self, elapsed: std::time::Duration, exit_code: i32) {
        self.stack.add_env_var(
            "CMD_DURATION_MS".into(),
            Value::string(elapsed.as_millis().to_string(), Span::unknown()),
        );
        self.stack.set_last_exit_code(exit_code, Span::unknown());
    }

    /// Handle a single path entered at the prompt as an implicit directory
    /// change. This intentionally accepts only path-shaped, whitespace-free
    /// input and leaves all other syntax to the strict parser pipeline.
    fn try_auto_cd(&mut self, source: &str) -> Result<Option<SubmissionOutcome>, ReplError> {
        let text = source.trim();
        if text.is_empty()
            || text.chars().any(char::is_whitespace)
            || text
                .chars()
                .any(|c| matches!(c, ';' | '|' | '$' | '(' | ')' | '[' | ']'))
            || !(text.contains('/') || text.contains('\\') || text.starts_with('.'))
        {
            return Ok(None);
        }
        let (_, lexical) = lex(text.as_bytes(), 0);
        if lexical.is_err() {
            return Ok(None);
        }
        let cwd = self
            .engine
            .cwd(Some(&self.stack))
            .map_err(|error| ReplError {
                stage: "cwd",
                message: error.to_string(),
            })?;
        let candidate = PathBuf::from(text);
        let target = if candidate.is_absolute() {
            candidate
        } else {
            cwd.clone().into_std_path_buf().join(candidate)
        };
        if !target.is_dir() {
            return Ok(None);
        }
        let started = Instant::now();
        self.stack.add_env_var(
            "OLDPWD".into(),
            Value::string(cwd.to_string_lossy(), Span::unknown()),
        );
        self.stack.set_cwd(&target).map_err(|error| ReplError {
            stage: "auto-cd",
            message: error.to_string(),
        })?;
        self.set_repl_status(started.elapsed(), 0);
        self.completion
            .refresh(&self.engine, &self.stack)
            .map_err(|error| ReplError {
                stage: "session",
                message: error.to_string(),
            })?;
        Ok(Some(SubmissionOutcome::Executed))
    }

    pub fn complete(
        &self,
        line: &str,
        cursor: usize,
    ) -> Vec<crate::completions::CompletionCandidate> {
        complete_with_diagnostics(CompletionRequest { line, cursor }, &self.completion).candidates
    }
}

#[cfg(feature = "plugin")]
impl Drop for ReplHost {
    fn drop(&mut self) {
        let _ = crate::plugins::stop_plugins(&self.engine);
    }
}

#[cfg(feature = "reedline")]
mod terminal {
    use super::*;
    use crate::completions::reedline::AstValidator;
    use reedline::{
        ColumnarMenu, Completer, CompletionResult, Emacs, KeyCode, KeyModifiers, MenuBuilder,
        Reedline, ReedlineEvent, ReedlineMenu, Signal, Suggestion, default_emacs_keybindings,
    };
    use std::sync::{Arc, Mutex};

    struct SharedCompleter(Arc<Mutex<CompletionSession>>);

    impl Completer for SharedCompleter {
        fn complete(&mut self, line: &str, cursor: usize) -> CompletionResult {
            let session = self.0.lock().expect("completion session lock").clone();
            let response = complete_with_diagnostics(CompletionRequest { line, cursor }, &session);
            let suggestions: Vec<Suggestion> = response
                .candidates
                .into_iter()
                .map(|candidate| Suggestion {
                    value: candidate.replacement,
                    description: candidate.description,
                    span: reedline::Span::new(candidate.range.start, candidate.range.end),
                    append_whitespace: candidate.append_whitespace
                        && candidate.range.end == line.len(),
                    ..Default::default()
                })
                .collect();
            CompletionResult::fresh(suggestions)
        }
    }

    /// Run the interactive Reedline loop using the local parser submission path.
    pub fn run() -> Result<(), ReplError> {
        run_host(ReplHost::new()?)
    }

    #[cfg(feature = "plugin")]
    pub fn run_with_plugins(options: &crate::plugins::PluginOptions) -> Result<(), ReplError> {
        run_host(ReplHost::with_plugins(options)?)
    }

    fn run_host(mut host: ReplHost) -> Result<(), ReplError> {
        #[cfg(feature = "plugin")]
        let _plugin_signals =
            crate::plugin_signals::install_ctrlc(&mut host.engine).map_err(|error| ReplError {
                stage: "signal",
                message: error.to_string(),
            })?;
        let shared = Arc::new(Mutex::new(host.completion_session().clone()));
        let mut keys = default_emacs_keybindings();
        keys.add_binding(
            KeyModifiers::NONE,
            KeyCode::Tab,
            ReedlineEvent::UntilFound(vec![
                ReedlineEvent::Menu("completion_menu".into()),
                ReedlineEvent::MenuNext,
            ]),
        );
        keys.add_binding(
            KeyModifiers::SHIFT,
            KeyCode::BackTab,
            ReedlineEvent::MenuPrevious,
        );
        let mut editor = Reedline::create()
            .with_completer(Box::new(SharedCompleter(shared.clone())))
            .with_menu(ReedlineMenu::EngineCompleter(Box::new(
                ColumnarMenu::default().with_name("completion_menu"),
            )))
            .with_edit_mode(Box::new(Emacs::new(keys)))
            .with_validator(Box::new(AstValidator));
        let prompt = reedline::DefaultPrompt::default();
        loop {
            match editor.read_line(&prompt) {
                Ok(Signal::Success(line)) => {
                    match host.submit(&line) {
                        Ok(SubmissionOutcome::Exit { .. }) => break,
                        Ok(_) => {}
                        Err(error) => eprintln!("{error}"),
                    }
                    *shared.lock().expect("completion session lock") =
                        host.completion_session().clone();
                }
                Ok(Signal::CtrlC(_)) => {
                    host.engine.reset_signals();
                    eprintln!("^C");
                }
                Ok(Signal::CtrlD) => break,
                Ok(_) => {}
                Err(error) => {
                    return Err(ReplError {
                        stage: "editor",
                        message: error.to_string(),
                    });
                }
            }
        }
        Ok(())
    }
}

#[cfg(feature = "reedline")]
pub use terminal::run as run_repl;

#[cfg(all(feature = "reedline", feature = "plugin"))]
pub use terminal::run_with_plugins as run_repl_with_plugins;
