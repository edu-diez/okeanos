//! Harness core (ReAct loop, context, ...).

pub mod checks;
pub mod error;
pub mod exec_policy;
pub mod gate;
pub mod hooks;
pub mod policy;
pub mod react;
pub mod retry;
pub mod rules;
pub mod steering;
pub mod subagent;

pub use crate::snapshot::undo_redo::{UndoRedo, UndoRedoError};
pub use crate::snapshot::{SnapshotError, SnapshotStore};
pub use error::HarnessError;
pub use hooks::{HookConfig, HookDecision, HookEvent, Hooks, PreToolOutcome};
pub use policy::{ModeHandle, PermissionMode, Policy, PolicyDecision};
pub use react::{LoopDecision, ReactConfig, ReactError, ReactLoop};
pub use retry::{RetryDecision, RetryPolicy};
pub use rules::{Rule, Rules};
pub use steering::{SteerError, SteerInbox};
pub use subagent::{
    ModelResolver, SpawnConfig, SpawnConfig as SubAgentSpawnConfig, SpawnRequest, SubAgentError,
    SubAgentError as SubAgentErrorType, SubAgentHandle, SubAgentHandle as SubAgentHandleType,
    SubAgentResult, SubAgentResult as SubAgentResultType, WorkspaceHandle,
    WorkspaceHandle as WorkspaceHandleType, spawn_subagent,
};
