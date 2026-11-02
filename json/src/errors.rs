//! `NupurJSON`'s exception classes, shaped as the json gem's: `JSONError`
//! under `StandardError`, `GeneratorError` and `ParserError` under it,
//! `NestingError` under `ParserError`. Made with the message inline
//! (`format_args!` into Nupur's `Msg`), so an error path allocates nothing.

use nupur::rb::{Builtin, Error, ExceptionClass, Message, RbConst};

pub static JSON_ERROR: RbConst<ExceptionClass> = RbConst::new();
pub static GENERATOR_ERROR: RbConst<ExceptionClass> = RbConst::new();
pub static PARSER_ERROR: RbConst<ExceptionClass> = RbConst::new();
pub static NESTING_ERROR: RbConst<ExceptionClass> = RbConst::new();

pub static PATH_ERROR: RbConst<ExceptionClass> = RbConst::new();

pub fn json_error(msg: impl Message) -> Error {
    Error::new(&JSON_ERROR, msg)
}

/// A path to edit that reaches nothing.
pub fn path_error(msg: impl Message) -> Error {
    Error::new(&PATH_ERROR, msg)
}

pub fn generator_error(msg: impl Message) -> Error {
    Error::new(&GENERATOR_ERROR, msg)
}

pub fn parser_error(msg: impl Message) -> Error {
    Error::new(&PARSER_ERROR, msg)
}

pub fn nesting_error(msg: impl Message) -> Error {
    Error::new(&NESTING_ERROR, msg)
}

/// A refusal of the tape's: out of memory is `NoMemoryError`, anything else
/// `ParserError` with its words.
pub fn tape_error(e: crate::tape::ParseError) -> Error {
    if e.0 == "out of memory" {
        no_memory()
    } else {
        parser_error(e.0)
    }
}

pub fn no_memory() -> Error {
    Error::new(Builtin::NoMemoryError, "failed to allocate memory")
}
