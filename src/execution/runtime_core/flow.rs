use crate::parsing::ast::{UserFn, Value};

#[derive(Clone)]
pub enum Flow {
    Next,
    Return(Option<Value>),
    Break,
    Continue,
    Jump(f64),
    /// Tail call optimization: instead of recursing, restart with new args.
    TailCall(Vec<Value>),
}

/// Result of one user-function frame. A tail call to another function returns
/// to the trampoline instead of nesting another native call.
pub(crate) enum UserCall {
    Value(Value),
    Tail(UserFn, Vec<Value>),
}

#[derive(Clone)]
pub enum ExecFlow {
    Next,
    Return(Option<Value>),
    Break,
    Continue,
    Jump(f64),
}
