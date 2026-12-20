//! Kennari execution crate: dynamic-`cwd` workspace tools and a safe background process supervisor.
//! Later phases add opt-in desktop/PC control here.

pub mod desktop;
pub mod supervisor;
pub mod tools;

pub use tools::{execute_tool, execute_tool_cancellable, ToolOutcome};
