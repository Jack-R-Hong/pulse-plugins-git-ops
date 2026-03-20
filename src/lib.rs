#![forbid(unsafe_code)]

pub mod config;
pub mod error;
pub mod executor;
pub mod operations;
pub mod output;
pub mod process;
pub mod safety;

pub use executor::GitOpsExecutor;

use pulse_plugin_sdk::error::WitPluginError;
use pulse_plugin_sdk::wit_traits::{PluginLifecycle, StepExecutorPlugin};
use pulse_plugin_sdk::wit_types::{PluginInfo, StepConfig, StepResult, TaskInput};

/// Git-ops plugin that implements StepExecutorPlugin for the pulse runtime.
#[derive(Default)]
pub struct GitOpsPlugin;

impl PluginLifecycle for GitOpsPlugin {
    fn get_info(&self) -> PluginInfo {
        PluginInfo::new("git-ops", env!("CARGO_PKG_VERSION"))
            .with_description("Git operations: commit, push, branch, diff, status, PR creation")
    }

    fn health_check(&self) -> bool {
        operations::check_git_available()
    }
}

impl StepExecutorPlugin for GitOpsPlugin {
    fn execute(&self, task: TaskInput, config: StepConfig) -> Result<StepResult, WitPluginError> {
        // Validate parameters — return Ok(failed) instead of Err so that
        // the dev-mode capability probe (which sends empty params) still
        // recognises this plugin as a step executor.
        let parameters = match config.parameters.as_ref() {
            Some(p) => p,
            None => {
                return Ok(StepResult::failed(&config.step_id, 0)
                    .with_content("parameters required for git-ops"));
            }
        };

        let workspace = match task
            .metadata
            .as_ref()
            .and_then(|m| m.get("workspace_path"))
            .and_then(|v| v.as_str())
        {
            Some(ws) => ws.to_string(),
            None => {
                return Ok(StepResult::failed(&config.step_id, 0)
                    .with_content("workspace_path required in task metadata"));
            }
        };

        let executor = GitOpsExecutor::new();

        // Use a tokio runtime to run async operations synchronously.
        // The native dev-mode adapter runs each plugin as a separate process,
        // so blocking here is fine.
        let rt = tokio::runtime::Runtime::new().map_err(|e| {
            WitPluginError::internal(format!("failed to create tokio runtime: {e}"))
        })?;

        let result = rt.block_on(executor.execute(
            &task.task_id,
            &config.step_id,
            &workspace,
            parameters,
            task.metadata.as_ref(),
        ));

        match result {
            Ok(output) => Ok(StepResult::success(&config.step_id, output.elapsed_ms)
                .with_content(output.content)),
            Err(e) => Ok(StepResult::failed(&config.step_id, 0)
                .with_content(format!("[{}] {}", e.code, e.message))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_info() {
        let plugin = GitOpsPlugin;
        let info = plugin.get_info();
        assert_eq!(info.name, "git-ops");
        assert!(info.description.is_some());
    }

    #[test]
    fn health_check_reports_git_available() {
        let plugin = GitOpsPlugin;
        // git should be available in CI/dev environments
        assert!(plugin.health_check());
    }

    #[test]
    fn execute_missing_parameters_returns_error() {
        let plugin = GitOpsPlugin;
        let task = TaskInput::new("t1", "test").with_metadata(serde_json::json!({
            "workspace_path": "/tmp"
        }));
        let config = StepConfig::new("s1", "git-ops");
        let result = plugin.execute(task, config);
        assert!(result.is_err() || result.unwrap().status == "failed");
    }

    #[test]
    fn execute_missing_workspace_returns_failed() {
        let plugin = GitOpsPlugin;
        let task = TaskInput::new("t1", "test");
        let config = StepConfig::new("s1", "git-ops");
        let result = plugin.execute(task, config);
        assert!(result.is_err() || result.unwrap().status == "failed");
    }
}
