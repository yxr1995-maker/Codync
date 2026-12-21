//! Durable retry decisions and notification persistence for task work.

use super::Failure;
use crate::chat::work::tasks::Task;

/// Automatic retries are bounded across the task's lifetime, including restart/lost recovery.
pub(super) const MAX_AUTO_RETRIES: u8 = 2;

/// Pure retry policy over persisted failure classification and task metadata.
pub(super) fn should_retry(task: &Task, failure: Failure, permanent: bool) -> bool {
    task.source.own()
        && !permanent
        && task.auto_retries < MAX_AUTO_RETRIES
        && !matches!(failure, Failure::Background | Failure::Start)
}

pub(crate) fn suppress_agent_retry(error: &anyhow::Error) -> bool {
    use codync_agent::acp::{AUTH_REQUIRED, Failure as AgentFailure, FailureKind, RpcError};
    error.chain().any(|cause| {
        if let Some(io) = cause.downcast_ref::<std::io::Error>() {
            return io.kind() == std::io::ErrorKind::PermissionDenied;
        }
        if let Some(failure) = cause.downcast_ref::<AgentFailure>() {
            return matches!(failure.kind, FailureKind::NotSetUp | FailureKind::ModeMissing | FailureKind::NoModel);
        }
        cause.downcast_ref::<RpcError>().is_some_and(|rpc| {
            rpc.code == AUTH_REQUIRED
                || rpc.code == -32602
                || rpc.kind.as_deref().is_some_and(|kind| {
                    matches!(
                        kind,
                        "auth" | "authentication_failed" | "unauthorized" | "invalid_params" | "invalid_argument"
                    )
                })
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::work::tasks::Source;
    use serde_json::json;

    fn task(retries: u8, source: &Source) -> Task {
        serde_json::from_value(json!({
            "id": "task-1", "title": "test", "brief": "x", "status": "working", "order": 0,
            "createdAt": 0, "autoRetries": retries, "source": source,
        }))
        .expect("task")
    }

    #[test]
    fn retry_policy_is_bounded_and_excludes_explicit_stop_and_external_sources() {
        assert!(should_retry(&task(0, &Source::Bot), Failure::Agent, false));
        assert!(should_retry(&task(1, &Source::Bot), Failure::TimedOut, false));
        assert!(!should_retry(&task(2, &Source::Bot), Failure::Agent, false));
        assert!(!should_retry(&task(0, &Source::Bot), Failure::Agent, true));
        assert!(!should_retry(&task(0, &Source::Bot), Failure::Background, false));
        assert!(!should_retry(&task(0, &Source::Bot), Failure::Start, false));
        assert!(!should_retry(&task(0, &Source::Bot), Failure::EndedEarly, true));
        assert!(!should_retry(&task(0, &Source::Routine { id: "r".into(), run: "run".into() }), Failure::Agent, false));
    }

    #[test]
    fn typed_auth_and_invalid_parameter_errors_are_terminal() {
        use codync_agent::acp::RpcError;
        let auth: anyhow::Error = RpcError { code: -32000, message: "x".into(), kind: Some("auth".into()) }.into();
        let params: anyhow::Error = RpcError { code: -32602, message: "x".into(), kind: None }.into();
        let transient: anyhow::Error =
            RpcError { code: -32603, message: "x".into(), kind: Some("overloaded".into()) }.into();
        assert!(suppress_agent_retry(&auth));
        assert!(suppress_agent_retry(&params));
        assert!(!suppress_agent_retry(&transient));
    }

    #[test]
    fn permission_denied_is_terminal() {
        let denied: anyhow::Error = std::io::Error::from(std::io::ErrorKind::PermissionDenied).into();
        assert!(suppress_agent_retry(&denied));
    }
}
