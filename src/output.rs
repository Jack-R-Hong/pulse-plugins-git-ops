use crate::operations::GitOperationResult;

const PLUGIN_NAME: &str = "git-ops";
const PLUGIN_VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn build_metadata(result: &GitOperationResult) -> serde_json::Value {
    let mut meta = serde_json::json!({
        "plugin_name": PLUGIN_NAME,
        "plugin_version": PLUGIN_VERSION,
        "operation": result.operation,
    });
    if let Some(sha) = &result.commit_sha {
        meta["commit_sha"] = serde_json::json!(sha);
    }
    if let Some(count) = result.files_changed {
        meta["files_changed"] = serde_json::json!(count);
    }
    if let Some(branch) = &result.branch {
        meta["branch"] = serde_json::json!(branch);
    }
    if let Some(pushed) = result.pushed {
        meta["pushed"] = serde_json::json!(pushed);
    }
    meta
}

pub fn add_plugin_metadata(mut value: serde_json::Value) -> serde_json::Value {
    if let serde_json::Value::Object(ref mut map) = value {
        map.entry("plugin_name")
            .or_insert_with(|| serde_json::json!(PLUGIN_NAME));
        map.entry("plugin_version")
            .or_insert_with(|| serde_json::json!(PLUGIN_VERSION));
    }
    value
}

/// Build a JSON content string from a GitOperationResult.
pub fn build_success_content(result: &GitOperationResult) -> String {
    let mut obj = serde_json::json!({
        "operation": result.operation,
    });
    if let Some(sha) = &result.commit_sha {
        obj["commit_sha"] = serde_json::json!(sha);
    }
    if let Some(count) = result.files_changed {
        obj["files_changed"] = serde_json::json!(count);
    }
    if let Some(branch) = &result.branch {
        obj["branch"] = serde_json::json!(branch);
    }
    if let Some(pushed) = result.pushed {
        obj["pushed"] = serde_json::json!(pushed);
    }
    // Use the content from the operation result if available
    if !result.content.is_empty() {
        // If content is already JSON, embed it
        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&result.content) {
            return serde_json::to_string(&parsed).unwrap_or(result.content.clone());
        }
        obj["content"] = serde_json::json!(result.content);
    }
    serde_json::to_string(&obj).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operations::GitOperationResult;

    fn make_result(op: &str) -> GitOperationResult {
        GitOperationResult {
            operation: op.to_string(),
            content: "{}".to_string(),
            commit_sha: None,
            files_changed: None,
            branch: None,
            pushed: None,
        }
    }

    #[test]
    fn test_metadata_always_has_plugin_fields() {
        let result = make_result("status");
        let meta = build_metadata(&result);
        assert_eq!(meta["plugin_name"], "git-ops");
        assert_eq!(meta["plugin_version"].as_str().unwrap(), PLUGIN_VERSION);
        assert_eq!(meta["operation"], "status");
    }

    #[test]
    fn test_metadata_commit_sha_present() {
        let mut result = make_result("commit");
        result.commit_sha = Some("abc1234".to_string());
        let meta = build_metadata(&result);
        assert_eq!(meta["commit_sha"], "abc1234");
    }

    #[test]
    fn test_metadata_files_changed_present() {
        let mut result = make_result("diff");
        result.files_changed = Some(3);
        let meta = build_metadata(&result);
        assert_eq!(meta["files_changed"], 3);
    }

    #[test]
    fn test_metadata_branch_present() {
        let mut result = make_result("status");
        result.branch = Some("main".to_string());
        let meta = build_metadata(&result);
        assert_eq!(meta["branch"], "main");
    }

    #[test]
    fn test_metadata_optional_fields_absent() {
        let result = make_result("diff");
        let meta = build_metadata(&result);
        assert!(meta.get("commit_sha").is_none());
        assert!(meta.get("files_changed").is_none());
        assert!(meta.get("branch").is_none());
    }

    #[test]
    fn test_metadata_keys_are_snake_case() {
        let mut result = make_result("commit");
        result.commit_sha = Some("abc".to_string());
        result.files_changed = Some(2);
        result.branch = Some("main".to_string());
        let meta = build_metadata(&result);
        if let serde_json::Value::Object(map) = &meta {
            for key in map.keys() {
                assert!(
                    !key.chars().any(|c| c.is_uppercase()),
                    "metadata key '{key}' must be snake_case"
                );
            }
        }
    }

    #[test]
    fn test_metadata_pushed_present() {
        let mut result = make_result("push");
        result.pushed = Some(true);
        result.branch = Some("feature/x".to_string());
        let meta = build_metadata(&result);
        assert_eq!(meta["pushed"], true);
        assert_eq!(meta["branch"], "feature/x");
        assert_eq!(meta["operation"], "push");
    }

    #[test]
    fn test_metadata_pushed_absent_when_none() {
        let result = make_result("commit");
        let meta = build_metadata(&result);
        assert!(meta.get("pushed").is_none());
    }

    #[test]
    fn test_add_plugin_metadata_injects_fields() {
        let value = serde_json::json!({"operation": "push", "branch": "main"});
        let result = add_plugin_metadata(value);
        assert_eq!(result["plugin_name"], "git-ops");
        assert!(result["plugin_version"].is_string());
        assert_eq!(result["operation"], "push");
    }

    #[test]
    fn test_add_plugin_metadata_does_not_overwrite_existing() {
        let value = serde_json::json!({
            "plugin_name": "custom",
            "plugin_version": "9.9.9",
        });
        let result = add_plugin_metadata(value);
        assert_eq!(result["plugin_name"], "custom");
        assert_eq!(result["plugin_version"], "9.9.9");
    }
}
