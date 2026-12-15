use crate::frontend::lexer::token::{context_marks, expansion_info, Span};
use crate::middle_end::interpreter::value::Value;
use std::fmt;

#[derive(Debug, Clone)]
pub struct InterpreterError {
    pub message: String,
    pub span: Option<Span>,
    pub kind: InterpreterErrorKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterpreterErrorKind {
    Runtime,
    UnsupportedFeature,
}

impl InterpreterError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), span: None, kind: InterpreterErrorKind::Runtime }
    }

    pub fn at(message: impl Into<String>, span: Span) -> Self {
        Self { message: message.into(), span: Some(span), kind: InterpreterErrorKind::Runtime }
    }

    pub fn unsupported(message: impl Into<String>) -> Self {
        Self { message: message.into(), span: None, kind: InterpreterErrorKind::UnsupportedFeature }
    }

    pub fn is_unsupported(&self) -> bool {
        self.kind == InterpreterErrorKind::UnsupportedFeature
    }

    pub fn with_expansion(mut self) -> Self {
        if let Some(span) = self.span {
            for mark in context_marks(span.ctxt).into_iter().rev() {
                if let Some(info) = expansion_info(mark)
                    && info.call_site != Span::DUMMY
                    && info.def_site != Span::DUMMY
                {
                    self.message = format!(
                        "{} at {:?} (expanded from macro defined at {:?})",
                        self.message, info.call_site, info.def_site
                    );
                    break;
                }
            }
        }
        self
    }
}

impl fmt::Display for InterpreterError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for InterpreterError {}

#[derive(Debug, Clone, PartialEq)]
pub enum ControlFlow {
    Normal(Value),
    Break,
    Continue,
    Return(Value),
    Throw(Value),
}
