#![allow(clippy::result_large_err)]

pub mod compiler;
pub mod completions;
pub mod const_eval;
pub mod errors;
pub mod id;
pub mod ir_generator;
pub mod keywords;
pub mod lexer;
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
pub mod runtime;
pub mod source_loading;
#[cfg(test)]
mod test;
pub mod typechecker;

pub mod modules;

pub mod overlays;
