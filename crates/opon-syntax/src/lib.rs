//! Lexer, AST, parser, early errors and TypeScript erasure.

pub mod ast;
mod error;
pub mod late;
mod lexer;
pub mod names;
mod parser;
mod token;

pub use error::{ErrorKind, LineColumn, SyntaxError, line_column};
pub use parser::{
    DynamicFunction, EvalContext, ParseOptions, Resume, Stripped, parse, parse_function,
    parse_function_wtf8, parse_late, parse_wtf8, stack_for, strip_types, with_stack_for,
};
