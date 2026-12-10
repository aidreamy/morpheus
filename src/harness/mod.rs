//! Harness - agent loop runtime.
//!
//! Bridges LLM responses to tool execution through three tiers:
//! internal harness tools, local morpheus-tools, and external MCP servers.

pub mod agent_coworkers;
pub mod agent_instance;
pub mod agent_mode;
pub mod background;
pub mod checkup;
pub mod command;
pub mod context;
pub mod core;
pub mod correction_memory;
pub mod events;
pub mod guardrails;
pub mod hooks;
pub mod lsp;
pub mod queued_input;
pub mod title;
pub mod tools;
pub mod truncate;

#[cfg(test)]
mod test;

pub use agent_instance::{AgentInstance, AgentKind};
pub use checkup::{Checkup, TerminationDecision, TerminationVerdict};
pub use context::{ContextDisplayInfo, ContextManager, ContextManagerState};
pub use core::ManualCompactionOutcome;
pub use core::{Harness, Mode};
pub use events::HarnessEvent;
pub use guardrails::{PermissionAction, PermissionCheck, PermissionRequest, check_tool_permission};
pub use hooks::{AggregateResult as HookAggregateResult, HookConfig, HookDecision, HookRunner};
pub use title::generate_title;
pub use tools::{MorpheusTools, Tools};
