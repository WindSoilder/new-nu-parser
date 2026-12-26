#![allow(clippy::result_large_err)]

pub mod compiler;
pub mod completions;
pub mod errors;
pub mod id;
pub mod ir_generator;
pub mod lexer;
pub mod parser;
pub mod protocol;
pub mod repl;
pub mod resolver;
pub mod runtime;
#[cfg(test)]
mod test;
pub mod typechecker;
