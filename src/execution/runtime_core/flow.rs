use crate::execution::runtime_core::interpreter::Binding;
use crate::parsing::ast::{UserFn, Value};

/// The arguments of a call that its callee shares with the caller: which
/// argument, and the variable that holds it.
pub(crate) type SharedArgs = Vec<(usize, Binding)>;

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
    Tail(UserFn, Vec<Value>, SharedArgs),
}

#[derive(Clone)]
pub enum ExecFlow {
    Next,
    Return(Option<Value>),
    Break,
    Continue,
    Jump(f64),
}
