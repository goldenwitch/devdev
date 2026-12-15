//! Registry-first host resolution through the IPC dispatch layer.
//!
//! A GitHub Enterprise Server install on its own domain is only
//! recognised once it is registered; hostname look-alikes such as
//! `ghe.attacker.com` are not guessed to be GitHub.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use devdev_daemon::credentials::CredentialStore;
use devdev_daemon::dispatch::DispatchContext;
use devdev_daemon::host_registry::{RepoHostRegistry, RepoHostRegistryBuilder};
use devdev_daemon::ipc::{IpcRequest, IpcResponse};
use devdev_daemon::ledger::NdjsonLedger;
use devdev_daemon::router::{
    AgentResponse, ResponseChunk, RouterError, SessionBackend, SessionRouter,
};
use devdev_integrations::host::RepoHostId;
use devdev_integrations::{MockAdapter, RepoHostAdapter};
use devdev_tasks::approval::{ApprovalPolicy, approval_channel};
use devdev_tasks::events::EventBus;
use devdev_tasks::registry::TaskRegistry;
use serde_json::json;
use tokio::sync::{Mutex, mpsc, watch};

/// Backend for tests that never prompt the agent.
struct NoAgent;

#[async_trait]
impl SessionBackend for NoAgent {
    async fn create_session(&self, _cwd: &str) -> Result<String, RouterError> {
        Err(RouterError::Backend("no agent in this test".into()))
    }
    async fn send_prompt(&self, _s: &str, _t: &str) -> Result<AgentResponse, RouterError> {
        Err(RouterError::Backend("no agent in this test".into()))
    }
    async fn send_prompt_streaming(
        &self,
        _s: &str,
        _t: &str,
        _tx: mpsc::Sender<ResponseChunk>,
    ) -> Result<(), RouterError> {
        Err(RouterError::Backend("no agent in this test".into()))
    }
    async fn destroy_session(&self, _s: &str) -> Result<(), RouterError> {
        Ok(())
    }
}

fn corp() -> RepoHostId {
    RepoHostId::ghe("code.acme.internal")
}

fn mock(host_id: RepoHostId) -> Arc<dyn RepoHostAdapter> {
    Arc::new(MockAdapter::with_host(host_id))
}

/// Dispatch context whose registry holds github.com and the
/// explicitly registered `code.acme.internal` GHE install.
fn context(tmp: &tempfile::TempDir) -> DispatchContext {
    let github = mock(RepoHostId::github_com());
    let registry: RepoHostRegistry = RepoHostRegistryBuilder::new()
        .with(RepoHostId::github_com(), Arc::clone(&github))
        .with(corp(), mock(corp()))
        .build();
    let (gate, handle) = approval_channel(ApprovalPolicy::AutoApprove, Duration::from_secs(1));
    let (shutdown_tx, _rx) = watch::channel(false);
    DispatchContext::new(
        Arc::new(SessionRouter::new(Arc::new(NoAgent))),
        Arc::new(Mutex::new(TaskRegistry::new())),
        github,
        Arc::new(registry),
        Arc::new(Mutex::new(gate)),
        Arc::new(Mutex::new(handle)),
        EventBus::new(),
        Arc::new(NdjsonLedger::open(tmp.path().join("ledger.ndjson")).unwrap()),
        ApprovalPolicy::AutoApprove,
        Arc::new(CredentialStore::empty()),
        shutdown_tx,
        Arc::new(Mutex::new(devdev_workspace::Fs::new())),
    )
}

async fn call(ctx: &DispatchContext, method: &str, params: serde_json::Value) -> IpcResponse {
    ctx.dispatch(IpcRequest {
        id: 1,
        method: method.into(),
        params,
    })
    .await
}

#[tokio::test]
async fn repo_watch_accepts_registered_custom_ghe_host() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = context(&tmp);

    let resp = call(
        &ctx,
        "repo/watch",
        json!({ "owner": "platform", "repo": "api", "host": "code.acme.internal" }),
    )
    .await;
    assert!(
        resp.error.is_none(),
        "registered host rejected: {:?}",
        resp.error
    );

    let resp = call(
        &ctx,
        "repo/unwatch",
        json!({ "owner": "platform", "repo": "api", "host": "Code.Acme.Internal" }),
    )
    .await;
    assert!(resp.error.is_none(), "unwatch failed: {:?}", resp.error);
}

#[tokio::test]
async fn repo_watch_rejects_unregistered_lookalike_host() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = context(&tmp);

    for host in ["ghe.attacker.com", "github.attacker.com"] {
        let resp = call(
            &ctx,
            "repo/watch",
            json!({ "owner": "o", "repo": "r", "host": host }),
        )
        .await;
        assert!(resp.result.is_none(), "{host} must not be accepted");
        let err = resp.error.expect("error payload");
        assert_eq!(err.code, -32602);
        assert!(
            err.message.contains("not a recognised repo host"),
            "{}",
            err.message
        );
    }
}

#[tokio::test]
async fn task_add_resolves_registered_custom_ghe_url() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = context(&tmp);

    let resp = call(
        &ctx,
        "task/add",
        json!({ "description": "Review https://code.acme.internal/platform/api/pull/42 please" }),
    )
    .await;
    assert!(resp.error.is_none(), "task/add failed: {:?}", resp.error);
    let task_id = resp.result.unwrap()["task_id"]
        .as_str()
        .unwrap()
        .to_string();

    // The coordinator's key for this PR carries the registered host
    // id, so it finds the task instead of creating a duplicate.
    let (id, created) = ctx
        .ensure_monitor_pr_task(&corp(), "platform", "api", 42)
        .await
        .unwrap();
    assert!(!created);
    assert_eq!(id, task_id);

    let resp = call(
        &ctx,
        "task/add",
        json!({ "description": "Review https://ghe.attacker.com/platform/api/pull/42" }),
    )
    .await;
    let err = resp.error.expect("look-alike URL must be rejected");
    assert_eq!(err.code, -32602);
}
