use crate::config::GitOpsConfig;
use crate::error::PluginError;

pub fn is_protected_branch(name: &str) -> bool {
    matches!(name, "main" | "master" | "develop")
        || (name.starts_with("release/") && name.len() > "release/".len())
}

pub fn is_destructive(operation: &str, config: &GitOpsConfig) -> bool {
    match operation {
        "push" => config.force.unwrap_or(false),
        "delete-branch" => true,
        _ => false,
    }
}

pub fn validate_safety(operation: &str, config: &GitOpsConfig) -> Result<(), PluginError> {
    if operation == "delete-branch" {
        match &config.branch_name {
            None => {
                return Err(PluginError::invalid_input(
                    "branch_name required for delete-branch operation",
                ));
            }
            Some(name) => {
                if is_protected_branch(name) {
                    return Err(PluginError::execution(format!(
                        "Refusing to delete protected branch: {name}"
                    )));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(operation: &str, force: Option<bool>, branch_name: Option<&str>) -> GitOpsConfig {
        GitOpsConfig {
            operation: operation.to_string(),
            message: None,
            force,
            branch_name: branch_name.map(|s| s.to_string()),
            base_branch: None,
            pr_title: None,
            pr_body: None,
            draft: None,
        }
    }

    #[test]
    fn test_protected_branch_main() {
        assert!(is_protected_branch("main"));
    }

    #[test]
    fn test_protected_branch_master() {
        assert!(is_protected_branch("master"));
    }

    #[test]
    fn test_protected_branch_develop() {
        assert!(is_protected_branch("develop"));
    }

    #[test]
    fn test_protected_branch_release_wildcard() {
        assert!(is_protected_branch("release/v1.0"));
        assert!(is_protected_branch("release/2024-01"));
        assert!(!is_protected_branch("release/"));
    }

    #[test]
    fn test_feature_branch_not_protected() {
        assert!(!is_protected_branch("feature/auth"));
        assert!(!is_protected_branch("auto-dev/wf/task"));
        assert!(!is_protected_branch("releases"));
        assert!(!is_protected_branch("development"));
    }

    #[test]
    fn test_is_destructive_push_without_force() {
        let c = cfg("push", None, None);
        assert!(!is_destructive("push", &c));
    }

    #[test]
    fn test_is_destructive_push_force_false() {
        let c = cfg("push", Some(false), None);
        assert!(!is_destructive("push", &c));
    }

    #[test]
    fn test_is_destructive_push_force_true() {
        let c = cfg("push", Some(true), None);
        assert!(is_destructive("push", &c));
    }

    #[test]
    fn test_is_destructive_delete_branch_always() {
        let c = cfg("delete-branch", None, Some("feature/x"));
        assert!(is_destructive("delete-branch", &c));
    }

    #[test]
    fn test_is_destructive_commit_never() {
        let c = cfg("commit", Some(true), None);
        assert!(!is_destructive("commit", &c));
    }

    #[test]
    fn test_validate_safety_delete_protected_main() {
        let c = cfg("delete-branch", None, Some("main"));
        let err = validate_safety("delete-branch", &c).unwrap_err();
        assert_eq!(err.message, "Refusing to delete protected branch: main");
    }

    #[test]
    fn test_validate_safety_delete_protected_master() {
        let c = cfg("delete-branch", None, Some("master"));
        let err = validate_safety("delete-branch", &c).unwrap_err();
        assert_eq!(err.message, "Refusing to delete protected branch: master");
    }

    #[test]
    fn test_validate_safety_delete_protected_develop() {
        let c = cfg("delete-branch", None, Some("develop"));
        let err = validate_safety("delete-branch", &c).unwrap_err();
        assert_eq!(err.message, "Refusing to delete protected branch: develop");
    }

    #[test]
    fn test_validate_safety_delete_protected_release() {
        let c = cfg("delete-branch", None, Some("release/v2.0"));
        let err = validate_safety("delete-branch", &c).unwrap_err();
        assert_eq!(
            err.message,
            "Refusing to delete protected branch: release/v2.0"
        );
    }

    #[test]
    fn test_validate_safety_delete_protected_with_force_still_refused() {
        let c = cfg("delete-branch", Some(true), Some("main"));
        let err = validate_safety("delete-branch", &c).unwrap_err();
        assert_eq!(err.message, "Refusing to delete protected branch: main");
    }

    #[test]
    fn test_validate_safety_delete_unprotected_ok() {
        let c = cfg("delete-branch", None, Some("feature/old"));
        assert!(validate_safety("delete-branch", &c).is_ok());
    }

    #[test]
    fn test_validate_safety_push_force_true_ok() {
        let c = cfg("push", Some(true), None);
        assert!(validate_safety("push", &c).is_ok());
    }

    #[test]
    fn test_validate_safety_delete_branch_missing_name_returns_error() {
        let c = cfg("delete-branch", None, None);
        let err = validate_safety("delete-branch", &c).unwrap_err();
        assert_eq!(
            err.message,
            "branch_name required for delete-branch operation"
        );
    }

    #[test]
    fn test_delete_protected_branch_rejected_message_format() {
        for name in &["main", "master", "develop", "release/v1.0"] {
            let c = cfg("delete-branch", None, Some(name));
            let err = validate_safety("delete-branch", &c).unwrap_err();
            assert_eq!(
                err.message,
                format!("Refusing to delete protected branch: {name}"),
                "error message format wrong for {name}"
            );
        }
    }
}
