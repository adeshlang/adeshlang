//! Functions of the program as runtime values of the JITs.
//!
//! Compiled code holds a function as a word: the address of a closure cell in
//! the Adesh JIT, the handle of a closure in `--njit`. In a container it is a
//! [`RuntimeValue::Function`] that carries the word.

use super::{CallableFunction, RuntimeValue};
use crate::parsing::ast::{UserFn, Value};
use crate::utils::collections::FastMap;

/// No function of a program can have this name.
const NAME: &str = "<closure>";
const WORD: &str = "word";

/// The value for the function that compiled code holds as `word`.
pub fn function_value(word: u64) -> RuntimeValue {
    let mut captures = FastMap::default();
    captures.insert(WORD.to_string(), RuntimeValue::U64(word));
    RuntimeValue::Function(CallableFunction {
        // Functions are compared by their names.
        name: format!("{NAME}{word:x}"),
        params: Vec::new(),
        captures,
        is_async: false,
    })
}

/// The word of a value that [`function_value`] made.
pub fn function_word(value: &RuntimeValue) -> Option<u64> {
    let RuntimeValue::Function(function) = value else {
        return None;
    };
    match function.captures.get(WORD) {
        Some(RuntimeValue::U64(word)) if function.name.starts_with(NAME) => Some(*word),
        _ => None,
    }
}

/// A value of the interpreter that looks like a function of the program. Only
/// the text is of use: it cannot run the compiled function.
pub fn shown_function() -> Value {
    Value::UserFunction(UserFn {
        name: String::new(),
        type_params: Vec::new(),
        params: Vec::new(),
        body: Default::default(),
        closure: 0,
        captured: None,
        visibility: None,
        ret_type: None,
        is_async: false,
        is_static: false,
        is_abstract: false,
        is_constructor: false,
        is_getter: false,
        is_setter: false,
        is_operator: false,
        operator_symbol: None,
        defining_class: None,
        is_unsafe: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_function_keeps_its_word() {
        let value = function_value(0x1234);
        assert_eq!(function_word(&value), Some(0x1234));
        assert_eq!(value, function_value(0x1234));
        assert_ne!(value, function_value(0x1235));
        assert_eq!(value.as_string(), "<fn>");
        assert_eq!(function_word(&RuntimeValue::U64(0x1234)), None);
    }
}
