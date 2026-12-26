//! Runs configured manager commands and validates their NUL path results.

mod adapter;

pub use adapter::{
    ManagerDispatcher, ManagerError, ManagerOperation, ManagerOutcome, ManagerRequest,
};
