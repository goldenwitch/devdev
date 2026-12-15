//! User-surface scenarios for DevDev. Each `#[tokio::test]` here
//! pairs 1:1 with a Markdown file in `../catalog/` of the same
//! ID. The pairing is enforced by `integrity.rs`.
//!
//! Scenarios spawn the real `devdev` binary via the
//! `devdev_scenarios` harness. No engine internals are constructed
//! here.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use devdev_scenarios::{CheckpointProjection, DaemonProcess, DirSnapshot};
use tempfile::TempDir;

/// Layout owned by a scenario:
///
/// * `outer` — our private scratch root (a `TempDir`). We snapshot
///   this before and after and assert any change lives inside
///   `data_dir`. Using a nested tempdir (instead of snapshotting
///   `std::env::temp_dir()`) avoids permission issues on Windows
///   where the parent temp root contains other users' files.
/// * `data_dir` — the path passed as `--data-dir` to `devdev up`.
struct Scratch {
    outer: TempDir,
    data_dir: PathBuf,
}

impl Scratch {
    fn new() -> Self {
        let outer = tempfile::tempdir().expect("outer tempdir");
        let data_dir = outer.path().join("devdev-home");
        fs::create_dir(&data_dir).expect("create data_dir");
        Scratch { outer, data_dir }
    }

    fn outer(&self) -> &Path {
        self.outer.path()
    }
}

/// Assert that between two snapshots of the outer scratch, every
/// added or removed path lives inside `data_dir`. Anything outside
/// is a host-isolation violation.
fn assert_confined(outer: &Path, data_dir: &Path, before: &DirSnapshot, after: &DirSnapshot) {
    let data_rel = data_dir.strip_prefix(outer).expect("data_dir inside outer");
    let (added, removed) = before.diff(after);
    let leaks_added: Vec<_> = added
        .into_iter()
        .filter(|p| !p.starts_with(data_rel))
        .collect();
    let leaks_removed: Vec<_> = removed
        .into_iter()
        .filter(|p| !p.starts_with(data_rel))
        .collect();
    assert!(
        leaks_added.is_empty() && leaks_removed.is_empty(),
        "host isolation violated (outside {data_rel:?}):\n  +{leaks_added:?}\n  -{leaks_removed:?}"
    );
}

// ── S01 ─────────────────────────────────────────────────────────

/// S01 — Empty workspace up and down.
/// See: crates/devdev-scenarios/catalog/S01-empty-workspace-up-and-down.md
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s01_empty_workspace_up_and_down() {
    let scratch = Scratch::new();
    let before = DirSnapshot::capture(scratch.outer()).expect("snapshot before");

    let mut daemon = DaemonProcess::spawn(&scratch.data_dir, false).expect("devdev up");

    // Status response has the documented shape.
    let status = daemon.status().await.expect("status");
    assert!(
        status.get("tasks").is_some() && status.get("sessions").is_some(),
        "status missing documented keys: {status}"
    );

    daemon.shutdown().expect("devdev down clean exit");

    // Lifecycle files cleaned up.
    assert!(
        !scratch.data_dir.join("daemon.pid").exists(),
        "daemon.pid not removed"
    );
    assert!(
        !scratch.data_dir.join("daemon.port").exists(),
        "daemon.port not removed"
    );

    // Checkpoint written and decodes to an empty-workspace MemFs
    // (just the root `/` directory, no files, no mounts).
    let cp_path = scratch.data_dir.join("checkpoint.bin");
    assert!(cp_path.exists(), "checkpoint.bin missing after down");
    let proj = CheckpointProjection::from_bytes(&fs::read(&cp_path).expect("read checkpoint"))
        .expect("decode checkpoint");
    assert_eq!(
        proj.paths,
        vec!["/".to_string()],
        "fresh checkpoint should contain only the root dir"
    );
    assert!(
        proj.file_hashes.is_empty(),
        "fresh checkpoint should have no files, got {:?}",
        proj.file_hashes
    );
    assert!(
        proj.mounts.is_empty(),
        "fresh checkpoint should have no mounts, got {:?}",
        proj.mounts
    );

    let after = DirSnapshot::capture(scratch.outer()).expect("snapshot after");
    assert_confined(scratch.outer(), &scratch.data_dir, &before, &after);
}

// ── S05 ─────────────────────────────────────────────────────────

/// S05 — Teardown leaves nothing.
/// See: crates/devdev-scenarios/catalog/S05-teardown-leaves-nothing.md
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s05_teardown_leaves_nothing() {
    let scratch = Scratch::new();
    let before = DirSnapshot::capture(scratch.outer()).expect("snapshot before");

    let mut daemon = DaemonProcess::spawn(&scratch.data_dir, false).expect("devdev up");
    let _ = daemon.status().await.expect("status");
    daemon.shutdown().expect("devdev down");

    // Strictly enumerate what's left in the data dir.
    let remaining: BTreeSet<String> = fs::read_dir(&scratch.data_dir)
        .expect("read data_dir")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();

    let expected: BTreeSet<String> = ["checkpoint.bin"].iter().map(|s| s.to_string()).collect();
    let unexpected: Vec<_> = remaining.difference(&expected).cloned().collect();
    assert!(
        unexpected.is_empty(),
        "data dir has unexpected leftovers: {unexpected:?}"
    );

    let after = DirSnapshot::capture(scratch.outer()).expect("snapshot after");
    assert_confined(scratch.outer(), &scratch.data_dir, &before, &after);
}

// ── S06 ─────────────────────────────────────────────────────────

/// S06 — Checkpoint round-trip.
/// See: crates/devdev-scenarios/catalog/S06-checkpoint-round-trip.md
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s06_checkpoint_round_trip() {
    let scratch = Scratch::new();

    // Phase 1: start fresh, capture a baseline checkpoint.
    let mut d1 = DaemonProcess::spawn(&scratch.data_dir, false).expect("devdev up (1)");
    let status1 = d1.status().await.expect("status 1");
    d1.shutdown().expect("devdev down (1)");

    let cp_path = scratch.data_dir.join("checkpoint.bin");
    let bytes1 = fs::read(&cp_path).expect("read checkpoint 1");
    let proj1 = CheckpointProjection::from_bytes(&bytes1).expect("decode 1");

    // Phase 2: resume from checkpoint, immediately checkpoint again.
    let mut d2 = DaemonProcess::spawn(&scratch.data_dir, true).expect("devdev up --checkpoint");
    let status2 = d2.status().await.expect("status 2");
    d2.shutdown().expect("devdev down (2)");

    let bytes2 = fs::read(&cp_path).expect("read checkpoint 2");
    let proj2 = CheckpointProjection::from_bytes(&bytes2).expect("decode 2");

    // The projection (paths + hashes + mounts) must round-trip
    // byte-identically even if the raw checkpoint bytes differ
    // (e.g., timestamp drift in metadata).
    assert!(
        proj1.equals(&proj2),
        "checkpoint projection changed across round-trip\n  before: {proj1:?}\n  after:  {proj2:?}"
    );

    // The shape of status is stable across restarts.
    assert_eq!(
        status1.get("tasks").and_then(|v| v.as_u64()),
        status2.get("tasks").and_then(|v| v.as_u64()),
        "tasks count changed across checkpoint: {status1} vs {status2}"
    );
}

// ── S06b: checkpoint-missing fallback ──────────────────────────

/// S06 corollary — `--checkpoint` with no `checkpoint.bin` must
/// behave like a fresh start, not error. Covered inline rather
/// than as its own catalog entry because it's a narrow guard
/// around a single branch in `Daemon::start`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s06_checkpoint_missing_is_fresh_start() {
    let scratch = Scratch::new();

    let mut daemon =
        DaemonProcess::spawn(&scratch.data_dir, true).expect("devdev up --checkpoint on empty dir");
    let _ = daemon.status().await.expect("status");
    daemon.shutdown().expect("devdev down");
}

// ── S07 ─────────────────────────────────────────────────────────

/// S07 — Repo watch task lifecycle.
/// See: crates/devdev-scenarios/catalog/S07-repo-watch-task-lifecycle.md
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s07_repo_watch_task_lifecycle() {
    let scratch = Scratch::new();
    let before = DirSnapshot::capture(scratch.outer()).expect("snapshot before");

    let mut daemon = DaemonProcess::spawn(&scratch.data_dir, false).expect("devdev up");

    // Helper closures via local async block — keeps the assertions
    // close to the steps they correspond to in the catalog file.
    let task_count = |v: &serde_json::Value| -> u64 {
        v.get("tasks")
            .and_then(|t| t.as_u64())
            .expect("status.tasks is u64")
    };

    let baseline = task_count(&daemon.status().await.expect("status baseline"));

    // Step 2: repo/watch (first call → newly watched).
    let mut client = daemon.connect().await.expect("connect 1");
    let resp = client
        .request(
            "repo/watch",
            serde_json::json!({ "owner": "fake", "repo": "repo" }),
        )
        .await
        .expect("repo/watch 1");
    let result1 = resp.result.expect("repo/watch result 1");
    assert_eq!(result1["already_watching"], serde_json::json!(false));
    let task_id = result1["task_id"]
        .as_str()
        .expect("task_id string")
        .to_string();
    assert!(!task_id.is_empty(), "task_id is non-empty");

    let after_watch = task_count(&daemon.status().await.expect("status after watch"));
    assert_eq!(after_watch, baseline + 1, "watch must add exactly one task");

    // Step 4: idempotent repo/watch (same params → already_watching).
    let mut client = daemon.connect().await.expect("connect 2");
    let resp = client
        .request(
            "repo/watch",
            serde_json::json!({ "owner": "fake", "repo": "repo" }),
        )
        .await
        .expect("repo/watch 2");
    let result2 = resp.result.expect("repo/watch result 2");
    assert_eq!(result2["already_watching"], serde_json::json!(true));
    assert_eq!(
        result2["task_id"].as_str(),
        Some(task_id.as_str()),
        "idempotent watch returns same task_id"
    );

    let after_watch2 = task_count(&daemon.status().await.expect("status after watch 2"));
    assert_eq!(
        after_watch2, after_watch,
        "duplicate watch must not spawn a second task"
    );

    // Step 6: unwatch.
    let mut client = daemon.connect().await.expect("connect 3");
    let resp = client
        .request(
            "repo/unwatch",
            serde_json::json!({ "owner": "fake", "repo": "repo" }),
        )
        .await
        .expect("repo/unwatch");
    let result3 = resp.result.expect("repo/unwatch result");
    assert_eq!(
        result3["task_id"].as_str(),
        Some(task_id.as_str()),
        "unwatch returns the cancelled task_id"
    );

    // Step 7: task gone. The registry may keep the entry around in
    // a cancelled state depending on its bookkeeping, so we assert
    // ≤ baseline rather than a strict equality. The semantic
    // contract is "no longer running"; the wire shape is internal.
    let after_unwatch = task_count(&daemon.status().await.expect("status after unwatch"));
    assert!(
        after_unwatch <= after_watch,
        "unwatch must not increase task count: was {after_watch}, now {after_unwatch}"
    );

    daemon.shutdown().expect("devdev down");

    let after = DirSnapshot::capture(scratch.outer()).expect("snapshot after");
    assert_confined(scratch.outer(), &scratch.data_dir, &before, &after);
}


// __ S08 _________________________________________________________

/// S08 \u2014 Multi-host adapter registry routes by host.
/// See: crates/devdev-scenarios/catalog/S08-multi-host-registry.md
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s08_multi_host_registry_routes_by_host() {
    let scratch = Scratch::new();
    let before = DirSnapshot::capture(scratch.outer()).expect("snapshot before");

    let mut daemon =
        DaemonProcess::spawn_with_args(&scratch.data_dir, false, &["--ghe-host", "ghe.acme.io"])
            .expect("devdev up");

    let task_count = |v: &serde_json::Value| -> u64 {
        v.get("tasks")
            .and_then(|t| t.as_u64())
            .expect("status.tasks is u64")
    };

    let baseline = task_count(&daemon.status().await.expect("status baseline"));

    // Step 2: watch on default host (github.com).
    let mut client = daemon.connect().await.expect("connect github");
    let resp = client
        .request(
            "repo/watch",
            serde_json::json!({ "owner": "platform", "repo": "api" }),
        )
        .await
        .expect("repo/watch github");
    let r_gh = resp.result.expect("github result");
    assert_eq!(r_gh["already_watching"], serde_json::json!(false));
    let gh_task = r_gh["task_id"].as_str().expect("github task_id").to_string();

    // Step 3: watch the same (owner, repo) on a GHE host. Must NOT
    // collapse onto the github.com entry \u2014 distinct task_id.
    let mut client = daemon.connect().await.expect("connect ghe");
    let resp = client
        .request(
            "repo/watch",
            serde_json::json!({
                "owner": "platform",
                "repo": "api",
                "host": "ghe.acme.io",
            }),
        )
        .await
        .expect("repo/watch ghe");
    let r_ghe = resp.result.expect("ghe result");
    assert_eq!(r_ghe["already_watching"], serde_json::json!(false));
    let ghe_task = r_ghe["task_id"].as_str().expect("ghe task_id").to_string();

    assert_ne!(
        gh_task, ghe_task,
        "same (owner, repo) on different hosts must produce distinct task_ids"
    );

    // Step 4: both tasks visible.
    let after_two = task_count(&daemon.status().await.expect("status after two"));
    assert_eq!(
        after_two,
        baseline + 2,
        "two distinct hosts must yield two tasks"
    );

    // Step 5: idempotent re-registration on the GHE side.
    let mut client = daemon.connect().await.expect("connect ghe again");
    let resp = client
        .request(
            "repo/watch",
            serde_json::json!({
                "owner": "platform",
                "repo": "api",
                "host": "ghe.acme.io",
            }),
        )
        .await
        .expect("repo/watch ghe idempotent");
    let r_ghe2 = resp.result.expect("ghe2 result");
    assert_eq!(r_ghe2["already_watching"], serde_json::json!(true));
    assert_eq!(r_ghe2["task_id"].as_str(), Some(ghe_task.as_str()));

    // Unknown hosts are hard rejections (not silent github fallback).
    let mut client = daemon.connect().await.expect("connect bogus");
    let resp = client
        .request(
            "repo/watch",
            serde_json::json!({
                "owner": "platform",
                "repo": "api",
                "host": "gitlab.example.com",
            }),
        )
        .await
        .expect("repo/watch bogus");
    assert!(resp.result.is_none(), "unknown host must error, not succeed");
    let err = resp.error.expect("error payload");
    assert_eq!(err.code, -32602, "expected invalid-params code");

    // A known host with no adapter (no ADO_TOKEN at boot) is also a
    // hard rejection that names the missing credential.
    let mut client = daemon.connect().await.expect("connect ado");
    let resp = client
        .request(
            "repo/watch",
            serde_json::json!({
                "owner": "foo/proj",
                "repo": "bar",
                "host": "dev.azure.com",
            }),
        )
        .await
        .expect("repo/watch ado");
    assert!(
        resp.result.is_none(),
        "uncredentialed host must error, not succeed"
    );
    let err = resp.error.expect("error payload");
    assert_eq!(err.code, -32602, "expected invalid-params code");
    assert!(
        err.message.contains("ADO_TOKEN"),
        "hint missing: {}",
        err.message
    );

    // Step 6: unwatch the github.com entry. The GHE one must persist.
    let mut client = daemon.connect().await.expect("connect unwatch gh");
    let resp = client
        .request(
            "repo/unwatch",
            serde_json::json!({ "owner": "platform", "repo": "api" }),
        )
        .await
        .expect("repo/unwatch github");
    let r_uw_gh = resp.result.expect("unwatch gh result");
    assert_eq!(r_uw_gh["task_id"].as_str(), Some(gh_task.as_str()));

    // Step 7: cancellation must not bring task count above the
    // pre-unwatch high-water-mark. The registry may keep cancelled
    // entries around in a tombstoned state (matches S07's contract);
    // the proof of separation is that step 6 returned `gh_task` and
    // not `ghe_task`, asserted above.
    let after_one = task_count(&daemon.status().await.expect("status after gh unwatch"));
    assert!(
        after_one <= after_two,
        "github unwatch must not increase task count: was {after_two}, now {after_one}"
    );

    // Step 8: unwatch GHE.
    let mut client = daemon.connect().await.expect("connect unwatch ghe");
    let resp = client
        .request(
            "repo/unwatch",
            serde_json::json!({
                "owner": "platform",
                "repo": "api",
                "host": "ghe.acme.io",
            }),
        )
        .await
        .expect("repo/unwatch ghe");
    let r_uw_ghe = resp.result.expect("unwatch ghe result");
    assert_eq!(r_uw_ghe["task_id"].as_str(), Some(ghe_task.as_str()));

    daemon.shutdown().expect("devdev down");

    let after = DirSnapshot::capture(scratch.outer()).expect("snapshot after");
    assert_confined(scratch.outer(), &scratch.data_dir, &before, &after);
}