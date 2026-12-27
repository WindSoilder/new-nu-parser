#![allow(clippy::result_large_err)]

pub mod compiler;
pub mod completions;
pub mod errors;
pub mod id;
pub mod ir_generator;
pub mod lexer;
pub mod modules;
pub mod parser;
#[cfg(feature = "plugin")]
pub mod plugin_imports;
#[cfg(feature = "plugin")]
pub mod plugin_signals;
#[cfg(feature = "plugin")]
pub mod plugins;
pub mod protocol;
pub mod repl;
pub mod resolver;
mod row_conditions;
pub mod runtime;
#[cfg(test)]
mod test;
pub mod typechecker;
