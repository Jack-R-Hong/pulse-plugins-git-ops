//! Integration tests for the git-ops plugin via the `StepExecutorPlugin` trait.
//!
//! These tests exercise the plugin the same way pulse's dev-mode loader does:
//! calling `PluginLifecycle` and `StepExecutorPlugin` methods directly.

use plugin_git_ops::GitOpsPlugin;
use pulse_plugin_sdk::wit_traits::{PluginLifecycle, StepExecutorPlugin};
use pulse_plugin_sdk::wit_types::{StepConfig, TaskInput};
use std::path::Path;

// ── Helpers ─────────────────────────────────────────────────────────────────

/// Create a temporary git repo with an initial commit and return its path.
fn init_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    run_git(cwd, &["init"]);
    run_git(cwd, &["config", "user.email", "test@test.com"]);
    run_git(cwd, &["config", "user.name", "Test"]);
    std::fs::write(cwd.join("README.md"), "# Test repo\n").unwrap();
    run_git(cwd, &["add", "."]);
    run_git(cwd, &["commit", "-m", "initial commit"]);
    dir
}

fn run_git(cwd: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("git command failed to start");
    assert!(
        output.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn make_task(workspace: &str) -> TaskInput {
    TaskInput::new("task-1", "integration test").with_metadata(serde_json::json!({
        "workspace_path": workspace,
    }))
}

fn make_config(step_id: &str, params: serde_json::Value) -> StepConfig {
    StepConfig {
        step_id: step_id.to_string(),
        step_type: "git-ops".to_string(),
        timeout_secs: None,
        parameters: Some(params),
    }
}

fn parse_content(result: &pulse_plugin_sdk::wit_types::StepResult) -> serde_json::Value {
    serde_json::from_str(result.content.as_deref().unwrap_or("{}")).unwrap()
}

// ── PluginLifecycle ─────────────────────────────────────────────────────────

#[test]
fn lifecycle_get_info_returns_correct_metadata() {
    let plugin = GitOpsPlugin;
    let info = plugin.get_info();
    assert_eq!(info.name, "git-ops");
    assert_eq!(info.version, "0.1.0");
    assert!(info
        .description
        .as_deref()
        .unwrap_or("")
        .contains("Git operations"));
}

#[test]
fn lifecycle_health_check_passes_when_git_available() {
    let plugin = GitOpsPlugin;
    assert!(plugin.health_check(), "git should be available in test environment");
}

// ── Capability probe (dev-mode loader simulation) ───────────────────────────

#[test]
fn probe_with_empty_params_returns_ok_failed() {
    let plugin = GitOpsPlugin;
    let task = TaskInput::new("__probe__", "");
    let config = StepConfig::new("__probe__", "");
    // Dev loader sends this to discover capabilities — must return Ok, not Err.
    let result = plugin.execute(task, config);
    assert!(result.is_ok(), "probe must not return Err: {result:?}");
    let step = result.unwrap();
    assert_eq!(step.status, "failed", "probe should fail gracefully, not crash");
}

// ── git status ──────────────────────────────────────────────────────────────

#[test]
fn status_clean_repo() {
    let dir = init_repo();
    let plugin = GitOpsPlugin;

    let result = plugin
        .execute(
            make_task(dir.path().to_str().unwrap()),
            make_config("s-status", serde_json::json!({"operation": "status"})),
        )
        .unwrap();

    assert_eq!(result.status, "success");
    assert!(result.execution_time_ms < 10_000);
    let content = parse_content(&result);
    assert_eq!(content["clean"], true);
    assert_eq!(content["changed_files"], 0);
}

#[test]
fn status_dirty_repo() {
    let dir = init_repo();
    std::fs::write(dir.path().join("new_file.txt"), "dirty").unwrap();
    let plugin = GitOpsPlugin;

    let result = plugin
        .execute(
            make_task(dir.path().to_str().unwrap()),
            make_config("s-status-dirty", serde_json::json!({"operation": "status"})),
        )
        .unwrap();

    assert_eq!(result.status, "success");
    let content = parse_content(&result);
    assert_eq!(content["clean"], false);
    assert_eq!(content["changed_files"], 1);
}

// ── git diff ────────────────────────────────────────────────────────────────

#[test]
fn diff_on_modified_file() {
    let dir = init_repo();
    std::fs::write(dir.path().join("README.md"), "# Modified\n").unwrap();
    let plugin = GitOpsPlugin;

    let result = plugin
        .execute(
            make_task(dir.path().to_str().unwrap()),
            make_config("s-diff", serde_json::json!({"operation": "diff"})),
        )
        .unwrap();

    assert_eq!(result.status, "success");
    let content_str = result.content.as_deref().unwrap_or("");
    assert!(
        content_str.contains("diff") || content_str.contains("Modified"),
        "diff output should contain changes: {content_str}"
    );
}

#[test]
fn diff_on_clean_repo_returns_empty() {
    let dir = init_repo();
    let plugin = GitOpsPlugin;

    let result = plugin
        .execute(
            make_task(dir.path().to_str().unwrap()),
            make_config("s-diff-clean", serde_json::json!({"operation": "diff"})),
        )
        .unwrap();

    assert_eq!(result.status, "success");
}

// ── git commit ──────────────────────────────────────────────────────────────

#[test]
fn commit_new_file() {
    let dir = init_repo();
    std::fs::write(dir.path().join("feature.rs"), "fn main() {}").unwrap();
    let plugin = GitOpsPlugin;

    let result = plugin
        .execute(
            make_task(dir.path().to_str().unwrap()),
            make_config(
                "s-commit",
                serde_json::json!({"operation": "commit", "message": "add feature.rs"}),
            ),
        )
        .unwrap();

    assert_eq!(result.status, "success");
    let content = parse_content(&result);
    assert!(
        content.get("commit_sha").is_some(),
        "commit output should include commit_sha"
    );

    // Verify the commit actually happened
    let log = std::process::Command::new("git")
        .args(["log", "--oneline", "-1"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let log_str = String::from_utf8_lossy(&log.stdout);
    assert!(
        log_str.contains("add feature.rs"),
        "git log should show the commit message: {log_str}"
    );
}

#[test]
fn commit_includes_co_authored_by_trailer() {
    let dir = init_repo();
    std::fs::write(dir.path().join("a.txt"), "content").unwrap();
    let plugin = GitOpsPlugin;

    plugin
        .execute(
            make_task(dir.path().to_str().unwrap()),
            make_config(
                "s-commit-trailer",
                serde_json::json!({"operation": "commit", "message": "test commit"}),
            ),
        )
        .unwrap();

    let log = std::process::Command::new("git")
        .args(["log", "-1", "--format=%B"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let body = String::from_utf8_lossy(&log.stdout);
    assert!(
        body.contains("Co-authored-by: pulse-auto-dev"),
        "commit must include Co-authored-by trailer: {body}"
    );
}

// ── git branch / create-branch ──────────────────────────────────────────────

#[test]
fn create_branch_switches_to_new_branch() {
    let dir = init_repo();
    let plugin = GitOpsPlugin;

    let result = plugin
        .execute(
            make_task(dir.path().to_str().unwrap()),
            make_config(
                "s-branch",
                serde_json::json!({
                    "operation": "create-branch",
                    "branch_name": "feature/new-thing"
                }),
            ),
        )
        .unwrap();

    assert_eq!(result.status, "success");
    let content = parse_content(&result);
    assert_eq!(content["branch"], "feature/new-thing");

    // Verify HEAD is on the new branch
    let head = std::process::Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&head.stdout).trim(),
        "feature/new-thing"
    );
}

#[test]
fn branch_operation_creates_auto_dev_branch() {
    let dir = init_repo();
    let plugin = GitOpsPlugin;

    let task = TaskInput::new("task-42", "integration test").with_metadata(serde_json::json!({
        "workspace_path": dir.path().to_str().unwrap(),
        "workflow_id": "wf-100"
    }));

    let result = plugin
        .execute(
            task,
            make_config("s-branch-auto", serde_json::json!({"operation": "branch"})),
        )
        .unwrap();

    assert_eq!(result.status, "success");
    let content = parse_content(&result);
    assert_eq!(content["branch"], "auto-dev/wf-100/task-42");
}

#[test]
fn branch_operation_missing_workflow_id_fails() {
    let dir = init_repo();
    let plugin = GitOpsPlugin;

    let result = plugin
        .execute(
            make_task(dir.path().to_str().unwrap()),
            make_config("s-branch-fail", serde_json::json!({"operation": "branch"})),
        )
        .unwrap();

    assert_eq!(result.status, "failed");
    assert!(result
        .content
        .as_deref()
        .unwrap_or("")
        .contains("workflow_id"));
}

// ── auto-branch ─────────────────────────────────────────────────────────────

#[test]
fn auto_branch_generates_slug_from_description() {
    let dir = init_repo();
    let plugin = GitOpsPlugin;

    let result = plugin
        .execute(
            make_task(dir.path().to_str().unwrap()),
            make_config(
                "s-auto-branch",
                serde_json::json!({
                    "operation": "auto-branch",
                    "message": "Add user pagination",
                    "branch_name": "auto-dev/feature"
                }),
            ),
        )
        .unwrap();

    assert_eq!(result.status, "success");
    let content = parse_content(&result);
    assert_eq!(content["branch"], "auto-dev/feature/add-user-pagination");
}

// ── delete-branch ───────────────────────────────────────────────────────────

#[test]
fn delete_branch_removes_branch() {
    let dir = init_repo();
    run_git(dir.path(), &["checkout", "-b", "feature/old"]);
    run_git(dir.path(), &["checkout", "-"]);
    let plugin = GitOpsPlugin;

    let result = plugin
        .execute(
            make_task(dir.path().to_str().unwrap()),
            make_config(
                "s-delete",
                serde_json::json!({
                    "operation": "delete-branch",
                    "branch_name": "feature/old"
                }),
            ),
        )
        .unwrap();

    assert_eq!(result.status, "success");

    // Verify branch is gone
    let branches = std::process::Command::new("git")
        .args(["branch", "--list", "feature/old"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&branches.stdout).trim().is_empty(),
        "branch should be deleted"
    );
}

#[test]
fn delete_protected_branch_is_rejected() {
    let dir = init_repo();
    let plugin = GitOpsPlugin;

    for branch in &["main", "master", "develop", "release/v1.0"] {
        let result = plugin
            .execute(
                make_task(dir.path().to_str().unwrap()),
                make_config(
                    "s-del-prot",
                    serde_json::json!({
                        "operation": "delete-branch",
                        "branch_name": branch
                    }),
                ),
            )
            .unwrap();

        assert_eq!(
            result.status, "failed",
            "deleting protected branch {branch} should fail"
        );
        assert!(
            result
                .content
                .as_deref()
                .unwrap_or("")
                .contains("protected"),
            "error for {branch} should mention 'protected'"
        );
    }
}

// ── commit-push (push will fail without remote, but commit should succeed) ──

#[test]
fn commit_push_fails_gracefully_without_remote() {
    let dir = init_repo();
    std::fs::write(dir.path().join("pushed.txt"), "data").unwrap();
    let plugin = GitOpsPlugin;

    let result = plugin
        .execute(
            make_task(dir.path().to_str().unwrap()),
            make_config(
                "s-commit-push",
                serde_json::json!({
                    "operation": "commit-push",
                    "message": "commit and push"
                }),
            ),
        )
        .unwrap();

    // Push fails because there's no remote, but the result should be "failed", not a crash
    assert_eq!(result.status, "failed");
}

// ── Error handling ──────────────────────────────────────────────────────────

#[test]
fn unknown_operation_returns_failed() {
    let dir = init_repo();
    let plugin = GitOpsPlugin;

    let result = plugin
        .execute(
            make_task(dir.path().to_str().unwrap()),
            make_config("s-unknown", serde_json::json!({"operation": "rebase"})),
        )
        .unwrap();

    assert_eq!(result.status, "failed");
    assert!(result
        .content
        .as_deref()
        .unwrap_or("")
        .contains("unknown operation"));
}

#[test]
fn missing_workspace_path_returns_failed() {
    let plugin = GitOpsPlugin;
    let task = TaskInput::new("t1", "test");
    // No metadata at all → no workspace_path
    let config = make_config("s-no-ws", serde_json::json!({"operation": "status"}));

    let result = plugin.execute(task, config).unwrap();
    assert_eq!(result.status, "failed");
    assert!(result
        .content
        .as_deref()
        .unwrap_or("")
        .contains("workspace_path"));
}

#[test]
fn missing_parameters_returns_failed() {
    let plugin = GitOpsPlugin;
    let task = make_task("/tmp");
    let config = StepConfig::new("s-no-params", "git-ops");

    let result = plugin.execute(task, config).unwrap();
    assert_eq!(result.status, "failed");
    assert!(result
        .content
        .as_deref()
        .unwrap_or("")
        .contains("parameters"));
}

#[test]
fn invalid_config_field_returns_failed() {
    let dir = init_repo();
    let plugin = GitOpsPlugin;

    let result = plugin
        .execute(
            make_task(dir.path().to_str().unwrap()),
            make_config(
                "s-bad-cfg",
                serde_json::json!({"operation": "status", "unknown_field": "value"}),
            ),
        )
        .unwrap();

    assert_eq!(result.status, "failed");
}

#[test]
fn nonexistent_workspace_returns_failed() {
    let plugin = GitOpsPlugin;

    let result = plugin
        .execute(
            make_task("/tmp/nonexistent-repo-xyz-12345"),
            make_config("s-no-repo", serde_json::json!({"operation": "status"})),
        )
        .unwrap();

    assert_eq!(result.status, "failed");
}

// ── create-pr (will fail without remote, validates parameters) ──────────────

#[test]
fn create_pr_missing_title_returns_failed() {
    let dir = init_repo();
    let plugin = GitOpsPlugin;

    let result = plugin
        .execute(
            make_task(dir.path().to_str().unwrap()),
            make_config("s-pr", serde_json::json!({"operation": "create-pr"})),
        )
        .unwrap();

    assert_eq!(result.status, "failed");
    assert!(result
        .content
        .as_deref()
        .unwrap_or("")
        .contains("pr_title"));
}

// ── End-to-end workflow simulation ──────────────────────────────────────────

#[test]
fn full_workflow_status_then_commit() {
    let dir = init_repo();
    let cwd = dir.path().to_str().unwrap();
    let plugin = GitOpsPlugin;

    // Step 1: Check status (should be clean)
    let status1 = plugin
        .execute(
            make_task(cwd),
            make_config("step-1", serde_json::json!({"operation": "status"})),
        )
        .unwrap();
    assert_eq!(status1.status, "success");
    let c1 = parse_content(&status1);
    assert_eq!(c1["clean"], true);

    // Step 2: Create a file
    std::fs::write(dir.path().join("feature.rs"), "fn new_feature() {}").unwrap();

    // Step 3: Check status (should be dirty)
    let status2 = plugin
        .execute(
            make_task(cwd),
            make_config("step-2", serde_json::json!({"operation": "status"})),
        )
        .unwrap();
    assert_eq!(status2.status, "success");
    let c2 = parse_content(&status2);
    assert_eq!(c2["clean"], false);
    assert_eq!(c2["changed_files"], 1);

    // Step 4: Commit
    let commit = plugin
        .execute(
            make_task(cwd),
            make_config(
                "step-3",
                serde_json::json!({"operation": "commit", "message": "implement feature"}),
            ),
        )
        .unwrap();
    assert_eq!(commit.status, "success");
    let c3 = parse_content(&commit);
    assert!(c3["commit_sha"].is_string());

    // Step 5: Status should be clean again
    let status3 = plugin
        .execute(
            make_task(cwd),
            make_config("step-4", serde_json::json!({"operation": "status"})),
        )
        .unwrap();
    assert_eq!(status3.status, "success");
    let c4 = parse_content(&status3);
    assert_eq!(c4["clean"], true);
}

#[test]
fn full_workflow_branch_then_commit() {
    let dir = init_repo();
    let cwd = dir.path().to_str().unwrap();
    let plugin = GitOpsPlugin;

    // Step 1: Create feature branch
    let branch = plugin
        .execute(
            make_task(cwd),
            make_config(
                "step-1",
                serde_json::json!({
                    "operation": "create-branch",
                    "branch_name": "feature/login"
                }),
            ),
        )
        .unwrap();
    assert_eq!(branch.status, "success");

    // Step 2: Make changes and commit on feature branch
    std::fs::write(dir.path().join("login.rs"), "fn login() {}").unwrap();
    let commit = plugin
        .execute(
            make_task(cwd),
            make_config(
                "step-2",
                serde_json::json!({"operation": "commit", "message": "add login"}),
            ),
        )
        .unwrap();
    assert_eq!(commit.status, "success");

    // Step 3: Verify we're on the correct branch
    let status = plugin
        .execute(
            make_task(cwd),
            make_config("step-3", serde_json::json!({"operation": "status"})),
        )
        .unwrap();
    let c = parse_content(&status);
    assert_eq!(c["branch"], "feature/login");
    assert_eq!(c["clean"], true);

    // Step 4: Verify git log shows 2 commits
    let log = std::process::Command::new("git")
        .args(["log", "--oneline"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let log_str = String::from_utf8_lossy(&log.stdout).to_string();
    let lines: Vec<&str> = log_str.trim().lines().collect();
    assert_eq!(lines.len(), 2, "should have initial + feature commit");
}
