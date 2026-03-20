use crate::config::GitOpsConfig;
use crate::error::{PluginError, PluginResult};
use crate::operations::{self, GitOperationResult};
use crate::output;
use crate::process::ProcessManager;
use crate::safety;
use std::path::Path;
use std::time::Duration;
use tracing::{debug, info, warn};

const DEFAULT_TIMEOUT_SECS: u64 = 30;

pub struct GitOpsExecutor {
    process_mgr: ProcessManager,
}

impl GitOpsExecutor {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self {
            process_mgr: ProcessManager::new(Duration::from_secs(DEFAULT_TIMEOUT_SECS)),
        }
    }

    pub fn with_process_manager(pm: ProcessManager) -> Self {
        Self { process_mgr: pm }
    }

    pub async fn execute(
        &self,
        task_id: &str,
        step_id: &str,
        workspace: &str,
        parameters: &serde_json::Value,
        task_metadata: Option<&serde_json::Value>,
    ) -> PluginResult<ExecutorOutput> {
        let git_config = GitOpsConfig::from_step_config(parameters)?;
        let workspace_path = Path::new(workspace);

        self.process_mgr.check_tool_health(workspace_path).await?;
        safety::validate_safety(&git_config.operation, &git_config)?;

        info!(
            plugin = "git-ops",
            task_id = %task_id,
            step_id = %step_id,
            operation = %git_config.operation,
            workspace = %workspace,
            "executing git-ops step"
        );

        let elapsed_start = std::time::Instant::now();

        let result = match git_config.operation.as_str() {
            "commit" => {
                let msg = git_config.message.as_deref().unwrap_or("auto-commit");
                let op_result =
                    operations::git_commit(&self.process_mgr, workspace_path, msg, Some(step_id))
                        .await?;
                let elapsed_ms = elapsed_start.elapsed().as_millis() as u64;
                debug!(plugin = "git-ops", step_id, elapsed_ms, "git-ops commit completed");
                Ok(ExecutorOutput::from_op_result(&op_result, elapsed_ms))
            }

            "diff" => {
                let op_result =
                    operations::git_diff(&self.process_mgr, workspace_path, Some(step_id)).await?;
                let elapsed_ms = elapsed_start.elapsed().as_millis() as u64;
                debug!(plugin = "git-ops", step_id, elapsed_ms, "git-ops diff completed");
                Ok(ExecutorOutput::from_op_result(&op_result, elapsed_ms))
            }

            "status" => {
                let op_result =
                    operations::git_status(&self.process_mgr, workspace_path, Some(step_id))
                        .await?;
                let elapsed_ms = elapsed_start.elapsed().as_millis() as u64;
                debug!(plugin = "git-ops", step_id, elapsed_ms, "git-ops status completed");
                Ok(ExecutorOutput::from_op_result(&op_result, elapsed_ms))
            }

            "branch" => {
                let workflow_id = task_metadata
                    .and_then(|m| m.get("workflow_id"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| {
                        PluginError::invalid_input("workflow_id required in task metadata")
                    })?;
                let op_result = operations::git_branch(
                    &self.process_mgr,
                    workspace_path,
                    workflow_id,
                    task_id,
                    Some(step_id),
                )
                .await?;
                let elapsed_ms = elapsed_start.elapsed().as_millis() as u64;
                debug!(
                    plugin = "git-ops",
                    step_id,
                    branch = op_result.branch.as_deref().unwrap_or(""),
                    elapsed_ms,
                    "git-ops branch completed"
                );
                Ok(ExecutorOutput::from_op_result(&op_result, elapsed_ms))
            }

            "push" => {
                let force = git_config.force.unwrap_or(false);
                let op_result = operations::git_push(
                    &self.process_mgr,
                    workspace_path,
                    git_config.branch_name.as_deref(),
                    force,
                    Some(step_id),
                )
                .await?;
                if force {
                    warn!(
                        plugin = "git-ops",
                        step_id,
                        branch = op_result.branch.as_deref().unwrap_or(""),
                        "force push executed"
                    );
                }
                let elapsed_ms = elapsed_start.elapsed().as_millis() as u64;
                debug!(plugin = "git-ops", step_id, elapsed_ms, "git-ops push completed");
                Ok(ExecutorOutput::from_op_result(&op_result, elapsed_ms))
            }

            "commit-push" => {
                let msg = git_config.message.as_deref().unwrap_or("auto-commit");
                let commit_result =
                    operations::git_commit(&self.process_mgr, workspace_path, msg, Some(step_id))
                        .await?;
                let push_result = operations::git_push(
                    &self.process_mgr,
                    workspace_path,
                    None,
                    false,
                    Some(step_id),
                )
                .await?;
                let elapsed_ms = elapsed_start.elapsed().as_millis() as u64;
                let op_result = GitOperationResult {
                    operation: "commit-push".to_string(),
                    content: commit_result.content,
                    commit_sha: commit_result.commit_sha,
                    files_changed: commit_result.files_changed,
                    branch: push_result.branch,
                    pushed: push_result.pushed,
                };
                debug!(plugin = "git-ops", step_id, elapsed_ms, "git-ops commit-push completed");
                Ok(ExecutorOutput::from_op_result(&op_result, elapsed_ms))
            }

            "create-branch" => {
                let name = git_config
                    .branch_name
                    .as_deref()
                    .ok_or_else(|| PluginError::invalid_input("branch_name required"))?;
                let result =
                    operations::create_branch(workspace, name, git_config.base_branch.as_deref())
                        .await
                        .map_err(PluginError::from)?;
                let elapsed_ms = elapsed_start.elapsed().as_millis() as u64;
                let content = serde_json::to_string(&result).unwrap_or_default();
                Ok(ExecutorOutput {
                    content,
                    elapsed_ms,
                })
            }

            "delete-branch" => {
                let name = git_config
                    .branch_name
                    .as_deref()
                    .ok_or_else(|| PluginError::invalid_input("branch_name required"))?;
                let force = git_config.force.unwrap_or(false);
                let op_result = operations::git_delete_branch(
                    &self.process_mgr,
                    workspace_path,
                    name,
                    force,
                    Some(step_id),
                )
                .await?;
                let elapsed_ms = elapsed_start.elapsed().as_millis() as u64;
                debug!(plugin = "git-ops", step_id, branch = name, elapsed_ms, "git-ops delete-branch completed");
                Ok(ExecutorOutput::from_op_result(&op_result, elapsed_ms))
            }

            "create-pr" | "create-mr" => {
                let title = git_config.pr_title.as_deref().ok_or_else(|| {
                    PluginError::invalid_input("pr_title required for create-pr operation")
                })?;
                let draft = git_config.draft.unwrap_or(false);
                let result = operations::git_create_pr(
                    &self.process_mgr,
                    workspace_path,
                    title,
                    git_config.pr_body.as_deref(),
                    git_config.base_branch.as_deref(),
                    draft,
                    Some(step_id),
                )
                .await?;
                let elapsed_ms = elapsed_start.elapsed().as_millis() as u64;
                let content = serde_json::to_string(&result).unwrap_or_default();
                Ok(ExecutorOutput {
                    content,
                    elapsed_ms,
                })
            }

            "auto-branch" => {
                let desc = git_config.message.as_deref().ok_or_else(|| {
                    PluginError::invalid_input("message required for auto-branch operation")
                })?;
                let prefix = git_config
                    .branch_name
                    .as_deref()
                    .unwrap_or("auto-dev/feature");
                let name = operations::auto_branch_name(prefix, desc);
                let result =
                    operations::create_branch(workspace, &name, git_config.base_branch.as_deref())
                        .await
                        .map_err(PluginError::from)?;
                let elapsed_ms = elapsed_start.elapsed().as_millis() as u64;
                let content = serde_json::to_string(&result).unwrap_or_default();
                Ok(ExecutorOutput {
                    content,
                    elapsed_ms,
                })
            }

            other => {
                warn!(plugin = "git-ops", step_id, operation = other, "unknown operation");
                Err(PluginError::invalid_input(format!(
                    "unknown operation: {other}. Valid: branch, commit, push, commit-push, create-branch, delete-branch, diff, status, create-pr, create-mr, auto-branch"
                )))
            }
        }?;

        Ok(result)
    }
}

/// Simplified output from the executor (no plugin-api StepOutput dependency).
#[derive(Debug)]
pub struct ExecutorOutput {
    pub content: String,
    pub elapsed_ms: u64,
}

impl ExecutorOutput {
    fn from_op_result(result: &GitOperationResult, elapsed_ms: u64) -> Self {
        Self {
            content: output::build_success_content(result),
            elapsed_ms,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operations;
    use crate::process::{CommandRunner, ProcessManager, ProcessOutput};
    use async_trait::async_trait;
    use std::sync::Mutex;
    use std::time::Duration;

    struct MockRunner {
        responses: Mutex<Vec<(i32, String, String)>>,
    }

    impl MockRunner {
        fn new(responses: Vec<(i32, String, String)>) -> Self {
            Self {
                responses: Mutex::new(responses),
            }
        }
    }

    #[async_trait]
    impl CommandRunner for MockRunner {
        async fn run(
            &self,
            _command: &str,
            _args: &[&str],
            _working_dir: &Path,
            _env: &[(String, String)],
            _stdin_bytes: &[u8],
            _timeout: Duration,
            _grace_period: Duration,
            _step_id: Option<&str>,
        ) -> Result<ProcessOutput, PluginError> {
            let (exit_code, stdout, stderr) = {
                let mut guard = self.responses.lock().expect("poisoned");
                if guard.is_empty() {
                    (0, String::new(), String::new())
                } else {
                    guard.remove(0)
                }
            };
            Ok(ProcessOutput {
                stdout,
                stderr,
                exit_code,
                duration_ms: 0,
            })
        }
    }

    #[test]
    fn executor_name() {
        // Just verify construction works
        let _ = GitOpsExecutor::new();
    }

    #[tokio::test]
    async fn missing_workspace_path_returns_error() {
        let executor = GitOpsExecutor::new();
        // With empty workspace, tool health check will fail
        let result = executor
            .execute("t1", "s1", "", &serde_json::json!({"operation": "status"}), None)
            .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn unknown_operation_returns_error() {
        let runner = MockRunner::new(vec![
            (0, "git version 2.39.2\n".to_string(), String::new()),
        ]);
        let pm = ProcessManager::with_runner(Duration::from_secs(10), Box::new(runner));
        let executor = GitOpsExecutor::with_process_manager(pm);

        let result = executor
            .execute(
                "t1",
                "s1",
                "/tmp",
                &serde_json::json!({"operation": "rebase"}),
                None,
            )
            .await;
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(err.message.contains("unknown operation"));
    }

    #[tokio::test]
    async fn status_on_real_repo() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();
        operations::run_git_ok(&["init"], cwd).await.unwrap();
        operations::run_git_ok(&["config", "user.email", "t@t.com"], cwd)
            .await
            .unwrap();
        operations::run_git_ok(&["config", "user.name", "T"], cwd)
            .await
            .unwrap();
        std::fs::write(dir.path().join("f.txt"), "x").unwrap();
        operations::run_git_ok(&["add", "."], cwd).await.unwrap();
        operations::run_git_ok(&["commit", "-m", "init"], cwd)
            .await
            .unwrap();

        let executor = GitOpsExecutor::new();
        let result = executor
            .execute("t1", "s1", cwd, &serde_json::json!({"operation": "status"}), None)
            .await
            .unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&result.content).unwrap();
        assert_eq!(parsed["clean"], true);
    }

    #[tokio::test]
    async fn commit_with_mock_runner() {
        let runner = MockRunner::new(vec![
            (0, "git version 2.39.2\n".to_string(), String::new()),
            (0, String::new(), String::new()),
            (0, "M  file.txt\n".to_string(), String::new()),
            (0, "[main abc123] test\n".to_string(), String::new()),
        ]);
        let pm = ProcessManager::with_runner(Duration::from_secs(10), Box::new(runner));
        let executor = GitOpsExecutor::with_process_manager(pm);

        let result = executor
            .execute(
                "t1",
                "s1",
                "/tmp",
                &serde_json::json!({"operation": "commit", "message": "test commit"}),
                None,
            )
            .await
            .unwrap();
        assert!(!result.content.is_empty());
    }

    #[tokio::test]
    async fn auto_branch_on_real_repo() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();
        operations::run_git_ok(&["init"], cwd).await.unwrap();
        operations::run_git_ok(&["config", "user.email", "t@t.com"], cwd)
            .await
            .unwrap();
        operations::run_git_ok(&["config", "user.name", "T"], cwd)
            .await
            .unwrap();
        std::fs::write(dir.path().join("f.txt"), "x").unwrap();
        operations::run_git_ok(&["add", "."], cwd).await.unwrap();
        operations::run_git_ok(&["commit", "-m", "init"], cwd)
            .await
            .unwrap();

        let executor = GitOpsExecutor::new();
        let result = executor
            .execute(
                "t1",
                "s1",
                cwd,
                &serde_json::json!({
                    "operation": "auto-branch",
                    "message": "add user pagination",
                    "branch_name": "auto-dev/feature"
                }),
                None,
            )
            .await
            .unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&result.content).unwrap();
        assert_eq!(parsed["operation"], "create-branch");
        assert_eq!(parsed["branch"], "auto-dev/feature/add-user-pagination");
    }

    #[tokio::test]
    async fn test_delete_protected_branch_rejected() {
        for branch in &["main", "master", "develop", "release/v1.0"] {
            let executor = GitOpsExecutor::new();
            let result = executor
                .execute(
                    "t1",
                    "s1",
                    "/tmp",
                    &serde_json::json!({
                        "operation": "delete-branch",
                        "branch_name": branch
                    }),
                    None,
                )
                .await;
            assert!(result.is_err(), "should reject protected branch {branch}");
            let err = result.unwrap_err();
            assert_eq!(
                err.message,
                format!("Refusing to delete protected branch: {branch}"),
                "wrong message for {branch}"
            );
        }
    }

    #[test]
    fn unknown_config_field_rejected() {
        let json = serde_json::json!({
            "operation": "status",
            "bad_field": "value"
        });
        let result = crate::config::GitOpsConfig::from_step_config(&json);
        assert!(result.is_err(), "unknown fields must be rejected");
    }
}
