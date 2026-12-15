//! Acceptance tests for `MonitorPrTask` — event-driven shepherd.

use std::sync::Arc;

use async_trait::async_trait;
use devdev_integrations::{
    Comment, MockAdapter, PrState, PrStatus, PullRequest, RepoHostAdapter, RepoHostError,
    RepoHostId, Review,
};
use devdev_tasks::agent::AgentRunner;
use devdev_tasks::events::{DaemonEvent, EventBus};
use devdev_tasks::monitor_pr::MonitorPrTask;
use devdev_tasks::pr_ref::PrRef;
use devdev_tasks::review::parse_review;
use devdev_tasks::task::{Task, TaskStatus};

fn mock_pr(number: u64, sha: &str) -> PullRequest {
    PullRequest {
        number,
        title: "Fix config validation".into(),
        author: "alice".into(),
        state: PrState::Open,
        head_sha: sha.into(),
        base_sha: "base000".into(),
        head_ref: "fix/config".into(),
        base_ref: "main".into(),
        body: Some("Fixes validation in parse_config.".into()),
        created_at: "2026-01-01T00:00:00Z".into(),
        updated_at: "2026-01-02T00:00:00Z".into(),
    }
}

fn mock_github(sha: &str) -> MockAdapter {
    MockAdapter::new()
        .with_pr("org", "repo", mock_pr(247, sha))
        .with_diff(
            "org",
            "repo",
            247,
            "diff --git a/src/config.rs\n+fn parse()",
        )
        .with_status(
            "org",
            "repo",
            247,
            PrStatus {
                mergeable: Some(true),
                checks: vec![],
            },
        )
}

/// Canned agent that records prompts and replies "looks good".
#[derive(Default)]
struct FakeRunner {
    seen: tokio::sync::Mutex<Vec<String>>,
}

#[async_trait]
impl AgentRunner for FakeRunner {
    async fn run_prompt(&self, prompt: String) -> Result<String, String> {
        self.seen.lock().await.push(prompt);
        Ok("Overall looks good.".to_string())
    }
}

// ── PR ref parsing ─────────────────────────────────────────────

#[test]
fn parse_pr_ref_from_shorthand() {
    let pr = PrRef::parse("org/repo#247").unwrap();
    assert_eq!(pr.owner, "org");
    assert_eq!(pr.repo, "repo");
    assert_eq!(pr.number, 247);
}

#[test]
fn parse_pr_ref_from_url() {
    let pr = PrRef::parse("https://github.com/org/repo/pull/247").unwrap();
    assert_eq!(pr.owner, "org");
    assert_eq!(pr.repo, "repo");
    assert_eq!(pr.number, 247);
}

#[test]
fn parse_pr_ref_invalid_errors() {
    assert!(PrRef::parse("not_a_ref").is_err());
    assert!(PrRef::parse("").is_err());
    assert!(PrRef::parse("org/repo").is_err());
    assert!(PrRef::parse("#123").is_err());
}

// ── Review parsing ─────────────────────────────────────────────

#[test]
fn parse_structured_review() {
    let text = "[src/config.rs:42] bad validation\n[src/lib.rs:10] unused import";
    let review = parse_review(text);
    assert_eq!(review.comments.len(), 2);
    assert_eq!(review.comments[0].path, "src/config.rs");
    assert_eq!(review.comments[0].line, 42);
}

// ── MonitorPrTask lifecycle (event-driven) ─────────────────────

#[tokio::test]
async fn idle_with_no_events_is_quiet() {
    let gh: Arc<dyn devdev_integrations::RepoHostAdapter> = Arc::new(mock_github("abc123"));
    let bus = EventBus::new();
    let runner: Arc<dyn AgentRunner> = Arc::new(FakeRunner::default());
    let mut task = MonitorPrTask::new("t-1".into(), "org/repo#247", gh, runner, &bus).unwrap();

    let msgs = task.poll().await.unwrap();
    assert!(msgs.is_empty());
}

#[tokio::test]
async fn pr_opened_event_triggers_agent_prompt() {
    let gh: Arc<dyn devdev_integrations::RepoHostAdapter> = Arc::new(mock_github("abc123"));
    let bus = EventBus::new();
    let runner = Arc::new(FakeRunner::default());
    let runner_dyn: Arc<dyn AgentRunner> = runner.clone();
    let mut task = MonitorPrTask::new("t-1".into(), "org/repo#247", gh, runner_dyn, &bus).unwrap();

    bus.publish(DaemonEvent::PrOpened {
        host_id: devdev_integrations::host::RepoHostId::github_com(),
        owner: "org".into(),
        repo: "repo".into(),
        number: 247,
        head_sha: "abc123".into(),
    });

    let msgs = task.poll().await.unwrap();
    assert!(!msgs.is_empty());
    let seen = runner.seen.lock().await;
    assert_eq!(seen.len(), 1);
    assert!(seen[0].contains("opened"));
    assert!(seen[0].contains("abc123"));
}

#[tokio::test]
async fn pr_updated_event_triggers_agent_prompt() {
    let gh: Arc<dyn devdev_integrations::RepoHostAdapter> = Arc::new(mock_github("abc123"));
    let bus = EventBus::new();
    let runner = Arc::new(FakeRunner::default());
    let runner_dyn: Arc<dyn AgentRunner> = runner.clone();
    let mut task = MonitorPrTask::new("t-1".into(), "org/repo#247", gh, runner_dyn, &bus).unwrap();

    bus.publish(DaemonEvent::PrUpdated {
        host_id: devdev_integrations::host::RepoHostId::github_com(),
        owner: "org".into(),
        repo: "repo".into(),
        number: 247,
        head_sha: "def456".into(),
    });

    task.poll().await.unwrap();
    let seen = runner.seen.lock().await;
    assert_eq!(seen.len(), 1);
    assert!(seen[0].contains("updated"));
}

#[tokio::test]
async fn pr_closed_event_completes_task() {
    let gh: Arc<dyn devdev_integrations::RepoHostAdapter> = Arc::new(mock_github("abc123"));
    let bus = EventBus::new();
    let runner: Arc<dyn AgentRunner> = Arc::new(FakeRunner::default());
    let mut task = MonitorPrTask::new("t-1".into(), "org/repo#247", gh, runner, &bus).unwrap();

    bus.publish(DaemonEvent::PrClosed {
        host_id: devdev_integrations::host::RepoHostId::github_com(),
        owner: "org".into(),
        repo: "repo".into(),
        number: 247,
        merged: true,
    });

    let msgs = task.poll().await.unwrap();
    assert!(!msgs.is_empty());
    assert_eq!(task.status(), &TaskStatus::Completed);
}

#[tokio::test]
async fn non_matching_event_is_ignored() {
    let gh: Arc<dyn devdev_integrations::RepoHostAdapter> = Arc::new(mock_github("abc123"));
    let bus = EventBus::new();
    let runner = Arc::new(FakeRunner::default());
    let runner_dyn: Arc<dyn AgentRunner> = runner.clone();
    let mut task = MonitorPrTask::new("t-1".into(), "org/repo#247", gh, runner_dyn, &bus).unwrap();

    // Different PR number.
    bus.publish(DaemonEvent::PrOpened {
        host_id: devdev_integrations::host::RepoHostId::github_com(),
        owner: "org".into(),
        repo: "repo".into(),
        number: 999,
        head_sha: "x".into(),
    });

    let msgs = task.poll().await.unwrap();
    assert!(msgs.is_empty());
    assert!(runner.seen.lock().await.is_empty());
}

#[tokio::test]
async fn observations_accumulate_across_events() {
    let gh: Arc<dyn devdev_integrations::RepoHostAdapter> = Arc::new(mock_github("abc123"));
    let bus = EventBus::new();
    let runner: Arc<dyn AgentRunner> = Arc::new(FakeRunner::default());
    let mut task = MonitorPrTask::new("t-1".into(), "org/repo#247", gh, runner, &bus).unwrap();

    bus.publish(DaemonEvent::PrOpened {
        host_id: devdev_integrations::host::RepoHostId::github_com(),
        owner: "org".into(),
        repo: "repo".into(),
        number: 247,
        head_sha: "abc123".into(),
    });
    task.poll().await.unwrap();

    bus.publish(DaemonEvent::PrUpdated {
        host_id: devdev_integrations::host::RepoHostId::github_com(),
        owner: "org".into(),
        repo: "repo".into(),
        number: 247,
        head_sha: "def456".into(),
    });
    task.poll().await.unwrap();

    assert_eq!(task.observations().len(), 2);
}

#[tokio::test]
async fn merged_pr_short_circuits_to_completed() {
    let mut pr = mock_pr(247, "abc123");
    pr.state = PrState::Merged;
    let gh: Arc<dyn devdev_integrations::RepoHostAdapter> = Arc::new(
        MockAdapter::new()
            .with_pr("org", "repo", pr)
            .with_diff("org", "repo", 247, ""),
    );
    let bus = EventBus::new();
    let runner: Arc<dyn AgentRunner> = Arc::new(FakeRunner::default());
    let mut task = MonitorPrTask::new("t-1".into(), "org/repo#247", gh, runner, &bus).unwrap();

    bus.publish(DaemonEvent::PrUpdated {
        host_id: devdev_integrations::host::RepoHostId::github_com(),
        owner: "org".into(),
        repo: "repo".into(),
        number: 247,
        head_sha: "abc123".into(),
    });
    task.poll().await.unwrap();
    assert_eq!(task.status(), &TaskStatus::Completed);
}

#[tokio::test]
async fn serialize_includes_pr_state() {
    let gh: Arc<dyn devdev_integrations::RepoHostAdapter> = Arc::new(mock_github("abc123"));
    let bus = EventBus::new();
    let runner: Arc<dyn AgentRunner> = Arc::new(FakeRunner::default());
    let task = MonitorPrTask::new("t-1".into(), "org/repo#247", gh, runner, &bus).unwrap();

    let data = task.serialize().unwrap();
    assert_eq!(data["id"], "t-1");
    assert_eq!(data["owner"], "org");
    assert_eq!(data["repo"], "repo");
    assert_eq!(data["number"], 247);
}

// ── Hosts without a unified-diff endpoint (Azure DevOps) ────────

/// Delegates to a [`MockAdapter`] but answers `get_pr_diff` with a
/// fixed error, the way `AzureDevOpsAdapter` answers `Unsupported`.
struct DiffErrorAdapter {
    inner: MockAdapter,
    diff_error: fn() -> RepoHostError,
}

#[async_trait]
impl RepoHostAdapter for DiffErrorAdapter {
    fn host_id(&self) -> &RepoHostId {
        self.inner.host_id()
    }
    async fn get_pr(&self, o: &str, r: &str, n: u64) -> Result<PullRequest, RepoHostError> {
        self.inner.get_pr(o, r, n).await
    }
    async fn get_pr_diff(&self, _o: &str, _r: &str, _n: u64) -> Result<String, RepoHostError> {
        Err((self.diff_error)())
    }
    async fn list_pr_comments(
        &self,
        o: &str,
        r: &str,
        n: u64,
    ) -> Result<Vec<Comment>, RepoHostError> {
        self.inner.list_pr_comments(o, r, n).await
    }
    async fn post_review(
        &self,
        o: &str,
        r: &str,
        n: u64,
        review: Review,
    ) -> Result<(), RepoHostError> {
        self.inner.post_review(o, r, n, review).await
    }
    async fn post_comment(
        &self,
        o: &str,
        r: &str,
        n: u64,
        body: &str,
    ) -> Result<(), RepoHostError> {
        self.inner.post_comment(o, r, n, body).await
    }
    async fn get_pr_status(&self, o: &str, r: &str, n: u64) -> Result<PrStatus, RepoHostError> {
        self.inner.get_pr_status(o, r, n).await
    }
    async fn get_pr_head_sha(&self, o: &str, r: &str, n: u64) -> Result<String, RepoHostError> {
        self.inner.get_pr_head_sha(o, r, n).await
    }
    async fn list_open_prs(&self, o: &str, r: &str) -> Result<Vec<PullRequest>, RepoHostError> {
        self.inner.list_open_prs(o, r).await
    }
}

const ADO_PR_URL: &str = "https://dev.azure.com/contoso/widgets/_git/api/pullrequest/247";

fn ado_adapter(diff_error: fn() -> RepoHostError) -> Arc<dyn RepoHostAdapter> {
    let inner = MockAdapter::with_host(RepoHostId::azure_devops()).with_pr(
        "contoso/widgets",
        "api",
        mock_pr(247, "abc123"),
    );
    Arc::new(DiffErrorAdapter { inner, diff_error })
}

fn ado_opened() -> DaemonEvent {
    DaemonEvent::PrOpened {
        host_id: RepoHostId::azure_devops(),
        owner: "contoso/widgets".into(),
        repo: "api".into(),
        number: 247,
        head_sha: "abc123".into(),
    }
}

#[tokio::test]
async fn unsupported_diff_still_prompts_agent_without_diff() {
    let adapter = ado_adapter(|| RepoHostError::Unsupported("no unified diff".into()));
    let bus = EventBus::new();
    let runner = Arc::new(FakeRunner::default());
    let runner_dyn: Arc<dyn AgentRunner> = runner.clone();
    let mut task = MonitorPrTask::new("t-1".into(), ADO_PR_URL, adapter, runner_dyn, &bus).unwrap();

    bus.publish(ado_opened());

    let msgs = task
        .poll()
        .await
        .expect("unsupported diff must not fail the poll");
    assert_eq!(msgs.len(), 1, "expected one agent reply, got {msgs:?}");
    assert_eq!(task.status(), &TaskStatus::Idle);

    let seen = runner.seen.lock().await;
    assert_eq!(seen.len(), 1, "agent should be prompted exactly once");
    let prompt = &seen[0];
    assert!(
        prompt.contains("Fix config validation"),
        "title missing: {prompt}"
    );
    assert!(
        prompt.contains("not available"),
        "missing-diff note absent: {prompt}"
    );
    assert!(
        prompt.contains("git diff base000...abc123"),
        "prompt should tell the agent how to get the diff: {prompt}"
    );
    assert!(!prompt.contains("```"), "no diff block expected: {prompt}");
}

#[tokio::test]
async fn other_diff_errors_still_fail_the_poll() {
    let adapter = ado_adapter(|| RepoHostError::Unauthorized);
    let bus = EventBus::new();
    let runner = Arc::new(FakeRunner::default());
    let runner_dyn: Arc<dyn AgentRunner> = runner.clone();
    let mut task = MonitorPrTask::new("t-1".into(), ADO_PR_URL, adapter, runner_dyn, &bus).unwrap();

    bus.publish(ado_opened());

    let err = task.poll().await.expect_err("auth failure must surface");
    assert!(err.to_string().contains("get_pr_diff"), "got: {err}");
    assert!(
        runner.seen.lock().await.is_empty(),
        "agent must not be prompted"
    );
}

#[tokio::test]
async fn supported_diff_is_inlined_in_prompt() {
    let gh: Arc<dyn RepoHostAdapter> = Arc::new(mock_github("abc123"));
    let bus = EventBus::new();
    let runner = Arc::new(FakeRunner::default());
    let runner_dyn: Arc<dyn AgentRunner> = runner.clone();
    let mut task = MonitorPrTask::new("t-1".into(), "org/repo#247", gh, runner_dyn, &bus).unwrap();

    bus.publish(DaemonEvent::PrOpened {
        host_id: RepoHostId::github_com(),
        owner: "org".into(),
        repo: "repo".into(),
        number: 247,
        head_sha: "abc123".into(),
    });

    task.poll().await.unwrap();
    let seen = runner.seen.lock().await;
    assert!(seen[0].contains("Diff:\n```\ndiff --git a/src/config.rs"));
    assert!(!seen[0].contains("not available"));
}
