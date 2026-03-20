use crate::error::PluginError;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitOpsConfig {
    pub operation: String,
    pub message: Option<String>,
    pub force: Option<bool>,
    pub branch_name: Option<String>,
    pub base_branch: Option<String>,
    pub pr_title: Option<String>,
    pub pr_body: Option<String>,
    pub draft: Option<bool>,
}

impl GitOpsConfig {
    pub fn from_step_config(value: &serde_json::Value) -> Result<Self, PluginError> {
        serde_json::from_value(value.clone())
            .map_err(|e| PluginError::configuration(format!("Invalid config: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_valid_config_minimal() {
        let json = serde_json::json!({"operation": "commit"});
        let config = GitOpsConfig::from_step_config(&json).unwrap();
        assert_eq!(config.operation, "commit");
        assert!(config.message.is_none());
        assert!(config.force.is_none());
    }

    #[test]
    fn test_valid_config_all_fields() {
        let json = serde_json::json!({
            "operation": "commit",
            "message": "my commit",
            "force": true,
            "branch_name": "feature/x",
            "base_branch": "main",
            "pr_title": "My PR",
            "pr_body": "description",
            "draft": false,
        });
        let config = GitOpsConfig::from_step_config(&json).unwrap();
        assert_eq!(config.operation, "commit");
        assert_eq!(config.message, Some("my commit".to_string()));
        assert_eq!(config.force, Some(true));
        assert_eq!(config.branch_name, Some("feature/x".to_string()));
        assert_eq!(config.base_branch, Some("main".to_string()));
        assert_eq!(config.pr_title, Some("My PR".to_string()));
        assert_eq!(config.pr_body, Some("description".to_string()));
        assert_eq!(config.draft, Some(false));
    }

    #[test]
    fn test_config_deny_unknown_fields() {
        let json = serde_json::json!({
            "operation": "commit",
            "unknown_field": "value",
        });
        let result = GitOpsConfig::from_step_config(&json);
        assert!(result.is_err(), "unknown fields must be rejected");
        let err = result.unwrap_err();
        assert!(
            err.to_string().contains("Invalid config"),
            "error must mention invalid config: {err}"
        );
    }

    #[test]
    fn test_missing_required_operation() {
        let json = serde_json::json!({"message": "some message"});
        let result = GitOpsConfig::from_step_config(&json);
        assert!(result.is_err(), "missing operation must be rejected");
    }

    #[test]
    fn test_optional_fields_default_none() {
        let json = serde_json::json!({"operation": "status"});
        let config = GitOpsConfig::from_step_config(&json).unwrap();
        assert!(config.message.is_none());
        assert!(config.force.is_none());
        assert!(config.branch_name.is_none());
        assert!(config.base_branch.is_none());
        assert!(config.pr_title.is_none());
        assert!(config.pr_body.is_none());
        assert!(config.draft.is_none());
    }
}
