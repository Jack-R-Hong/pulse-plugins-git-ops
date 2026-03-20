use crate::error::{GitOpsError, PluginError};
use crate::process::{ProcessManager, ProcessOutput};
use std::path::Path;
use std::process::Stdio;
use tokio::process::Command;
use tracing::{debug, info};

pub struct GitOperationResult {
    pub operation: String,
    pub content: String,
    pub commit_sha: Option<String>,
    pub files_changed: Option<usize>,
    pub branch: Option<String>,
    pub pushed: Option<bool>,
}

pub async fn git_commit(
    pm: &ProcessManager,
    working_dir: &Path,
    message: &str,
    step_id: Option<&str>,
) -> Result<GitOperationResult, PluginError> {
    info!(
        plugin = "git-ops",
        step_id = step_id.unwrap_or(""),
        message = message,
        "executing git commit"
    );

    let add_out = pm
        .spawn_and_wait("git", &["add", "-A"], working_dir, &[], step_id)
        .await?;
    if add_out.exit_code != 0 {
        return Err(PluginError::execution(format!(
            "git add -A failed (exit {}): {}",
            add_out.exit_code, add_out.stderr
        )));
    }

    let status_out = pm
        .spawn_and_wait("git", &["status", "--porcelain"], working_dir, &[], step_id)
        .await?;
    let files_changed = count_porcelain_files(&status_out.stdout);

    let full_message = format!("{message}\n\nCo-authored-by: pulse-auto-dev");
    let commit_out = pm
        .spawn_and_wait(
            "git",
            &["commit", "-m", &full_message],
            working_dir,
            &[],
            step_id,
        )
        .await?;
    if commit_out.exit_code != 0 {
        return Err(PluginError::execution(format!(
            "git commit failed (exit {}): {}",
            commit_out.exit_code, commit_out.stderr
        )));
    }

    let commit_sha = parse_commit_sha_from_output(&commit_out.stdout);

    debug!(
        plugin = "git-ops",
        step_id = step_id.unwrap_or(""),
        commit_sha = commit_sha.as_deref().unwrap_or(""),
        files_changed,
        "git commit completed"
    );

    Ok(GitOperationResult {
        operation: "commit".to_string(),
        content: message.to_string(),
        commit_sha,
        files_changed: Some(files_changed),
        branch: None,
        pushed: None,
    })
}

pub async fn git_diff(
    pm: &ProcessManager,
    working_dir: &Path,
    step_id: Option<&str>,
) -> Result<GitOperationResult, PluginError> {
    info!(
        plugin = "git-ops",
        step_id = step_id.unwrap_or(""),
        "executing git diff"
    );

    let diff_out = pm
        .spawn_and_wait("git", &["diff"], working_dir, &[], step_id)
        .await?;
    if diff_out.exit_code != 0 {
        return Err(PluginError::execution(format!(
            "git diff failed (exit {}): {}",
            diff_out.exit_code, diff_out.stderr
        )));
    }

    let status_out = pm
        .spawn_and_wait("git", &["status", "--porcelain"], working_dir, &[], step_id)
        .await?;
    let files_changed = count_porcelain_files(&status_out.stdout);

    let diff_text = truncate_diff(diff_out.stdout);

    debug!(
        plugin = "git-ops",
        step_id = step_id.unwrap_or(""),
        files_changed,
        "git diff completed"
    );

    Ok(GitOperationResult {
        operation: "diff".to_string(),
        content: diff_text,
        commit_sha: None,
        files_changed: Some(files_changed),
        branch: None,
        pushed: None,
    })
}

pub async fn git_status(
    pm: &ProcessManager,
    working_dir: &Path,
    step_id: Option<&str>,
) -> Result<GitOperationResult, PluginError> {
    info!(
        plugin = "git-ops",
        step_id = step_id.unwrap_or(""),
        "executing git status"
    );

    let porcelain_out = pm
        .spawn_and_wait("git", &["status", "--porcelain"], working_dir, &[], step_id)
        .await?;
    if porcelain_out.exit_code != 0 {
        return Err(PluginError::execution(format!(
            "git status --porcelain failed (exit {}): {}",
            porcelain_out.exit_code, porcelain_out.stderr
        )));
    }

    let branch_out = pm
        .spawn_and_wait(
            "git",
            &["rev-parse", "--abbrev-ref", "HEAD"],
            working_dir,
            &[],
            step_id,
        )
        .await?;
    let branch = if branch_out.exit_code == 0 {
        branch_out.stdout.trim().to_string()
    } else {
        "unknown".to_string()
    };

    let files: Vec<&str> = porcelain_out
        .stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .collect();
    let is_clean = files.is_empty();
    let files_changed = files.len();

    let content = serde_json::to_string(&serde_json::json!({
        "operation": "status",
        "branch": branch,
        "clean": is_clean,
        "changed_files": files_changed,
        "files": files,
    }))
    .unwrap_or_default();

    debug!(
        plugin = "git-ops",
        step_id = step_id.unwrap_or(""),
        branch = %branch,
        is_clean,
        files_changed,
        "git status completed"
    );

    Ok(GitOperationResult {
        operation: "status".to_string(),
        content,
        commit_sha: None,
        files_changed: Some(files_changed),
        branch: Some(branch),
        pushed: None,
    })
}

fn validate_branch_component(value: &str, field: &str) -> Result<(), PluginError> {
    if value.is_empty() {
        return Err(PluginError::invalid_input(format!(
            "{field} must not be empty"
        )));
    }
    const INVALID_CHARS: &[char] = &[' ', '~', '^', ':', '?', '*', '[', '\\'];
    for ch in INVALID_CHARS {
        if value.contains(*ch) {
            return Err(PluginError::invalid_input(format!(
                "{field} contains invalid git branch character '{ch}'"
            )));
        }
    }
    if value.contains("..") {
        return Err(PluginError::invalid_input(format!(
            "{field} contains '..', which is invalid in git branch names"
        )));
    }
    Ok(())
}

pub async fn git_branch(
    pm: &ProcessManager,
    working_dir: &Path,
    workflow_id: &str,
    task_id: &str,
    step_id: Option<&str>,
) -> Result<GitOperationResult, PluginError> {
    validate_branch_component(workflow_id, "workflow_id")?;
    validate_branch_component(task_id, "task_id")?;

    let branch_name = format!("auto-dev/{workflow_id}/{task_id}");

    info!(
        plugin = "git-ops",
        step_id = step_id.unwrap_or(""),
        branch = %branch_name,
        "executing git branch"
    );

    let out = pm
        .spawn_and_wait(
            "git",
            &["checkout", "-b", &branch_name],
            working_dir,
            &[],
            step_id,
        )
        .await?;
    if out.exit_code != 0 {
        return Err(PluginError::execution(format!(
            "git checkout -b failed (exit {}): {}",
            out.exit_code, out.stderr
        )));
    }

    debug!(
        plugin = "git-ops",
        step_id = step_id.unwrap_or(""),
        branch = %branch_name,
        "git branch completed"
    );

    Ok(GitOperationResult {
        operation: "branch".to_string(),
        content: branch_name.clone(),
        commit_sha: None,
        files_changed: None,
        branch: Some(branch_name),
        pushed: None,
    })
}

pub async fn git_push(
    pm: &ProcessManager,
    working_dir: &Path,
    branch_name: Option<&str>,
    force: bool,
    step_id: Option<&str>,
) -> Result<GitOperationResult, PluginError> {
    let branch = match branch_name {
        Some(b) => b.to_string(),
        None => {
            let out = pm
                .spawn_and_wait(
                    "git",
                    &["rev-parse", "--abbrev-ref", "HEAD"],
                    working_dir,
                    &[],
                    step_id,
                )
                .await?;
            if out.exit_code != 0 {
                return Err(PluginError::execution(format!(
                    "git rev-parse HEAD failed (exit {}): {}",
                    out.exit_code, out.stderr
                )));
            }
            out.stdout.trim().to_string()
        }
    };

    info!(
        plugin = "git-ops",
        step_id = step_id.unwrap_or(""),
        branch = %branch,
        force,
        "executing git push"
    );

    let push_out = if force {
        pm.spawn_and_wait(
            "git",
            &["push", "--force", "origin", &branch],
            working_dir,
            &[],
            step_id,
        )
        .await?
    } else {
        let upstream_ref = format!("{branch}@{{upstream}}");
        let upstream_out = pm
            .spawn_and_wait(
                "git",
                &["rev-parse", "--abbrev-ref", &upstream_ref],
                working_dir,
                &[],
                step_id,
            )
            .await?;
        let has_upstream = upstream_out.exit_code == 0;
        debug!(
            plugin = "git-ops",
            step_id = step_id.unwrap_or(""),
            has_upstream,
            "upstream detection result"
        );
        if has_upstream {
            pm.spawn_and_wait(
                "git",
                &["push", "origin", &branch],
                working_dir,
                &[],
                step_id,
            )
            .await?
        } else {
            pm.spawn_and_wait(
                "git",
                &["push", "-u", "origin", &branch],
                working_dir,
                &[],
                step_id,
            )
            .await?
        }
    };

    if push_out.exit_code != 0 {
        return Err(PluginError::execution(format!(
            "git push failed (exit {}): {}",
            push_out.exit_code, push_out.stderr
        )));
    }

    debug!(
        plugin = "git-ops",
        step_id = step_id.unwrap_or(""),
        branch = %branch,
        force,
        "git push completed"
    );

    Ok(GitOperationResult {
        operation: "push".to_string(),
        content: branch.clone(),
        commit_sha: None,
        files_changed: None,
        branch: Some(branch),
        pushed: Some(true),
    })
}

pub async fn git_delete_branch(
    pm: &ProcessManager,
    working_dir: &Path,
    name: &str,
    force: bool,
    step_id: Option<&str>,
) -> Result<GitOperationResult, PluginError> {
    info!(
        plugin = "git-ops",
        step_id = step_id.unwrap_or(""),
        branch = name,
        force,
        "executing git delete-branch"
    );

    let flag = if force { "-D" } else { "-d" };
    let out = pm
        .spawn_and_wait("git", &["branch", flag, name], working_dir, &[], step_id)
        .await?;
    if out.exit_code != 0 {
        return Err(PluginError::execution(format!(
            "git branch {flag} failed (exit {}): {}",
            out.exit_code, out.stderr
        )));
    }

    debug!(
        plugin = "git-ops",
        step_id = step_id.unwrap_or(""),
        branch = name,
        "git delete-branch completed"
    );

    Ok(GitOperationResult {
        operation: "delete-branch".to_string(),
        content: name.to_string(),
        commit_sha: None,
        files_changed: None,
        branch: Some(name.to_string()),
        pushed: None,
    })
}

pub struct PlatformInfo {
    pub name: String,
    pub owner: Option<String>,
    pub repo: Option<String>,
}

pub async fn git_detect_platform(
    pm: &ProcessManager,
    working_dir: &Path,
    step_id: Option<&str>,
) -> Result<PlatformInfo, PluginError> {
    info!(
        plugin = "git-ops",
        step_id = step_id.unwrap_or(""),
        "detecting git platform"
    );

    let out = pm
        .spawn_and_wait(
            "git",
            &["remote", "get-url", "origin"],
            working_dir,
            &[],
            step_id,
        )
        .await?;

    if out.exit_code != 0 {
        debug!(
            plugin = "git-ops",
            step_id = step_id.unwrap_or(""),
            "git remote get-url failed, platform unknown"
        );
        return Ok(PlatformInfo {
            name: "unknown".to_string(),
            owner: None,
            repo: None,
        });
    }

    let url = out.stdout.trim();
    let info = parse_remote_url(url);

    debug!(
        plugin = "git-ops",
        step_id = step_id.unwrap_or(""),
        platform = %info.name,
        "platform detected"
    );

    Ok(info)
}

pub async fn git_create_pr(
    pm: &ProcessManager,
    working_dir: &Path,
    title: &str,
    body: Option<&str>,
    base: Option<&str>,
    draft: bool,
    step_id: Option<&str>,
) -> Result<serde_json::Value, PluginError> {
    let platform = git_detect_platform(pm, working_dir, step_id).await?;

    match platform.name.as_str() {
        "github" => git_create_github_pr(pm, working_dir, title, body, base, draft, step_id).await,
        "gitlab" => git_create_gitlab_mr(pm, working_dir, title, body, base, draft, step_id).await,
        _ => Err(PluginError::execution(
            "cannot detect GitHub or GitLab from git remote URL — set remote origin first",
        )),
    }
}

async fn git_create_github_pr(
    pm: &ProcessManager,
    working_dir: &Path,
    title: &str,
    body: Option<&str>,
    base: Option<&str>,
    draft: bool,
    step_id: Option<&str>,
) -> Result<serde_json::Value, PluginError> {
    info!(
        plugin = "git-ops",
        step_id = step_id.unwrap_or(""),
        "creating GitHub PR via gh CLI"
    );

    let mut args = vec!["pr", "create", "--title", title];
    if let Some(b) = body {
        args.extend_from_slice(&["--body", b]);
    }
    if let Some(b) = base {
        args.extend_from_slice(&["--base", b]);
    }
    if draft {
        args.push("--draft");
    }

    let out = pm
        .spawn_and_wait("gh", &args, working_dir, &[], step_id)
        .await
        .map_err(|e| {
            if e.code == "NOT_FOUND" {
                PluginError::execution(
                    "gh CLI not found. Install GitHub CLI: https://cli.github.com/ and run `gh auth login`",
                )
            } else {
                e
            }
        })?;

    if out.exit_code != 0 {
        return Err(PluginError::execution(format!(
            "gh pr create failed (exit {}): {}",
            out.exit_code, out.stderr
        )));
    }

    let pr_url = extract_url_from_output(&out.stdout);
    let pr_number = extract_pr_number_from_url(&pr_url);

    Ok(serde_json::json!({
        "operation": "create-pr",
        "platform": "github",
        "pr_url": pr_url,
        "pr_number": pr_number,
        "title": title,
        "draft": draft,
    }))
}

async fn git_create_gitlab_mr(
    pm: &ProcessManager,
    working_dir: &Path,
    title: &str,
    body: Option<&str>,
    base: Option<&str>,
    draft: bool,
    step_id: Option<&str>,
) -> Result<serde_json::Value, PluginError> {
    info!(
        plugin = "git-ops",
        step_id = step_id.unwrap_or(""),
        "creating GitLab MR via glab CLI"
    );

    let mut args = vec!["mr", "create", "--title", title, "--yes"];
    if let Some(b) = body {
        args.extend_from_slice(&["--description", b]);
    }
    if let Some(b) = base {
        args.extend_from_slice(&["--target-branch", b]);
    }
    if draft {
        args.push("--draft");
    }

    let out = pm
        .spawn_and_wait("glab", &args, working_dir, &[], step_id)
        .await
        .map_err(|e| {
            if e.code == "NOT_FOUND" {
                PluginError::execution(
                    "glab CLI not found. Install GitLab CLI: https://gitlab.com/gitlab-org/cli and run `glab auth login`",
                )
            } else {
                e
            }
        })?;

    if out.exit_code != 0 {
        return Err(PluginError::execution(format!(
            "glab mr create failed (exit {}): {}",
            out.exit_code, out.stderr
        )));
    }

    let mr_url = extract_url_from_output(&out.stdout);
    let mr_iid = extract_mr_iid_from_url(&mr_url);

    Ok(serde_json::json!({
        "operation": "create-pr",
        "platform": "gitlab",
        "mr_url": mr_url,
        "mr_iid": mr_iid,
        "title": title,
        "draft": draft,
    }))
}

fn parse_remote_url(url: &str) -> PlatformInfo {
    let is_github = url.contains("github.com");
    let is_gitlab = url.contains("gitlab.com");

    let name = if is_github {
        "github"
    } else if is_gitlab {
        "gitlab"
    } else {
        return PlatformInfo {
            name: "unknown".to_string(),
            owner: None,
            repo: None,
        };
    };

    let (owner, repo) = extract_owner_repo(url);

    PlatformInfo {
        name: name.to_string(),
        owner,
        repo,
    }
}

fn extract_owner_repo(url: &str) -> (Option<String>, Option<String>) {
    let path_str: String = if url.starts_with("git@") {
        match url.split_once(':') {
            Some((_, p)) => p.to_string(),
            None => return (None, None),
        }
    } else if let Some(without_proto) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    {
        match without_proto.split_once('/') {
            Some((_, rest)) => rest.to_string(),
            None => return (None, None),
        }
    } else {
        return (None, None);
    };

    let mut iter = path_str.splitn(2, '/');
    let owner = match iter.next() {
        Some(o) if !o.is_empty() => o.to_string(),
        _ => return (None, None),
    };
    let repo = match iter.next() {
        Some(r) if !r.is_empty() => r.trim_end_matches(".git").to_string(),
        _ => return (None, None),
    };

    (Some(owner), Some(repo))
}

fn count_porcelain_files(porcelain: &str) -> usize {
    porcelain.lines().filter(|l| !l.trim().is_empty()).count()
}

fn truncate_diff(diff: String) -> String {
    if diff.len() > 50_000 {
        format!("{}...(truncated)", &diff[..50_000])
    } else {
        diff
    }
}

fn parse_commit_sha_from_output(output: &str) -> Option<String> {
    output.lines().next().and_then(|line| {
        let start = line.find('[')?;
        let end = line.find(']')?;
        let inner = &line[start + 1..end];
        inner.split_whitespace().last().map(|s| s.to_string())
    })
}

#[derive(Debug)]
pub struct GitResult {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
}

impl From<ProcessOutput> for GitResult {
    fn from(o: ProcessOutput) -> Self {
        Self {
            stdout: o.stdout,
            stderr: o.stderr,
            exit_code: o.exit_code,
        }
    }
}

pub async fn run_git(args: &[&str], cwd: &str) -> Result<GitResult, GitOpsError> {
    let mut cmd = Command::new("git");
    cmd.args(args)
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let output = cmd.output().await.map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            GitOpsError::GitNotFound
        } else {
            GitOpsError::SpawnError(e)
        }
    })?;

    let exit_code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();

    Ok(GitResult {
        stdout,
        stderr,
        exit_code,
    })
}

pub async fn run_git_ok(args: &[&str], cwd: &str) -> Result<String, GitOpsError> {
    let result = run_git(args, cwd).await?;
    if result.exit_code != 0 {
        return Err(GitOpsError::CommandFailed {
            code: result.exit_code,
            stderr: result.stderr,
        });
    }
    Ok(result.stdout)
}

pub async fn push(
    cwd: &str,
    remote: &str,
    branch: Option<&str>,
) -> Result<serde_json::Value, GitOpsError> {
    let current_branch = run_git_ok(&["rev-parse", "--abbrev-ref", "HEAD"], cwd).await?;
    let branch = branch.unwrap_or(current_branch.trim());

    let result = run_git(&["push", remote, branch], cwd).await?;
    if result.exit_code != 0 {
        let result = run_git(&["push", "--set-upstream", remote, branch], cwd).await?;
        if result.exit_code != 0 {
            return Err(GitOpsError::CommandFailed {
                code: result.exit_code,
                stderr: result.stderr,
            });
        }
    }

    Ok(serde_json::json!({
        "operation": "push",
        "remote": remote,
        "branch": branch,
    }))
}

pub async fn commit_push(
    cwd: &str,
    message: &str,
    remote: &str,
) -> Result<serde_json::Value, GitOpsError> {
    run_git_ok(&["add", "-A"], cwd).await?;
    let full_message = format!("{message}\n\nCo-authored-by: pulse-auto-dev");
    run_git_ok(&["commit", "-m", &full_message], cwd).await?;
    let hash = run_git_ok(&["rev-parse", "--short", "HEAD"], cwd).await?;

    let push_result = push(cwd, remote, None).await?;

    Ok(serde_json::json!({
        "operation": "commit-push",
        "commit_hash": hash.trim(),
        "message": message,
        "push": push_result,
    }))
}

pub async fn create_branch(
    cwd: &str,
    name: &str,
    base: Option<&str>,
) -> Result<serde_json::Value, GitOpsError> {
    let mut args = vec!["checkout", "-b", name];
    if let Some(b) = base {
        args.push(b);
    }
    run_git_ok(&args, cwd).await?;

    let hash = run_git_ok(&["rev-parse", "--short", "HEAD"], cwd).await?;

    Ok(serde_json::json!({
        "operation": "create-branch",
        "branch": name,
        "base_commit": hash.trim(),
    }))
}

pub async fn log(cwd: &str, count: u32) -> Result<serde_json::Value, GitOpsError> {
    let n = count.to_string();
    let output = run_git_ok(&["log", "--oneline", "--no-decorate", "-n", &n], cwd).await?;

    let entries: Vec<&str> = output.lines().collect();

    Ok(serde_json::json!({
        "operation": "log",
        "count": entries.len(),
        "entries": entries,
    }))
}

pub async fn run_cli(program: &str, args: &[&str], cwd: &str) -> Result<GitResult, GitOpsError> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let output = cmd.output().await.map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            GitOpsError::CliToolNotFound {
                tool: program.to_string(),
                hint: format!("install {program} and ensure it is in PATH"),
            }
        } else {
            GitOpsError::SpawnError(e)
        }
    })?;

    Ok(GitResult {
        stdout: String::from_utf8_lossy(&output.stdout).to_string(),
        stderr: String::from_utf8_lossy(&output.stderr).to_string(),
        exit_code: output.status.code().unwrap_or(-1),
    })
}

pub async fn run_cli_ok(program: &str, args: &[&str], cwd: &str) -> Result<String, GitOpsError> {
    let result = run_cli(program, args, cwd).await?;
    if result.exit_code != 0 {
        return Err(GitOpsError::CommandFailed {
            code: result.exit_code,
            stderr: result.stderr,
        });
    }
    Ok(result.stdout)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    GitHub,
    GitLab,
    Unknown,
}

pub async fn detect_platform(cwd: &str) -> Result<Platform, GitOpsError> {
    let result = run_git(&["remote", "get-url", "origin"], cwd).await?;
    if result.exit_code != 0 {
        return Ok(Platform::Unknown);
    }
    let url = result.stdout.trim();
    if url.contains("github.com") {
        Ok(Platform::GitHub)
    } else if url.contains("gitlab.com") {
        Ok(Platform::GitLab)
    } else {
        Ok(Platform::Unknown)
    }
}

pub async fn create_pr(
    cwd: &str,
    title: &str,
    body: Option<&str>,
    base: Option<&str>,
    draft: bool,
    labels: Option<&[String]>,
) -> Result<serde_json::Value, GitOpsError> {
    let platform = detect_platform(cwd).await?;
    match platform {
        Platform::GitHub => create_github_pr(cwd, title, body, base, draft, labels).await,
        Platform::GitLab => create_gitlab_mr(cwd, title, body, base, draft, labels).await,
        Platform::Unknown => Err(GitOpsError::UnsupportedPlatform(
            "cannot detect GitHub or GitLab from git remote URL — set remote origin first"
                .to_string(),
        )),
    }
}

async fn create_github_pr(
    cwd: &str,
    title: &str,
    body: Option<&str>,
    base: Option<&str>,
    draft: bool,
    labels: Option<&[String]>,
) -> Result<serde_json::Value, GitOpsError> {
    let mut args = vec!["pr", "create", "--title", title];

    if let Some(b) = body {
        args.extend_from_slice(&["--body", b]);
    } else {
        args.extend_from_slice(&["--body", ""]);
    }
    if let Some(base) = base {
        args.extend_from_slice(&["--base", base]);
    }
    if draft {
        args.push("--draft");
    }

    let labels_str: String;
    if let Some(labels) = labels {
        if !labels.is_empty() {
            labels_str = labels.join(",");
            args.extend_from_slice(&["--label", &labels_str]);
        }
    }

    let output = run_cli_ok("gh", &args, cwd).await.map_err(|e| match e {
        GitOpsError::CliToolNotFound { .. } => GitOpsError::CliToolNotFound {
            tool: "gh".to_string(),
            hint: "install GitHub CLI: https://cli.github.com/ and run `gh auth login`".to_string(),
        },
        other => other,
    })?;

    let pr_url = output.trim().to_string();
    let pr_number = extract_pr_number_from_url(&pr_url);

    Ok(serde_json::json!({
        "operation": "create-pr",
        "platform": "github",
        "pr_url": pr_url,
        "pr_number": pr_number,
        "title": title,
        "draft": draft,
    }))
}

async fn create_gitlab_mr(
    cwd: &str,
    title: &str,
    body: Option<&str>,
    base: Option<&str>,
    draft: bool,
    labels: Option<&[String]>,
) -> Result<serde_json::Value, GitOpsError> {
    let mut args = vec!["mr", "create", "--title", title, "--yes"];

    if let Some(b) = body {
        args.extend_from_slice(&["--description", b]);
    }
    if let Some(base) = base {
        args.extend_from_slice(&["--target-branch", base]);
    }
    if draft {
        args.push("--draft");
    }

    let labels_str: String;
    if let Some(labels) = labels {
        if !labels.is_empty() {
            labels_str = labels.join(",");
            args.extend_from_slice(&["--label", &labels_str]);
        }
    }

    let output = run_cli_ok("glab", &args, cwd).await.map_err(|e| match e {
        GitOpsError::CliToolNotFound { .. } => GitOpsError::CliToolNotFound {
            tool: "glab".to_string(),
            hint: "install GitLab CLI: https://gitlab.com/gitlab-org/cli and run `glab auth login`"
                .to_string(),
        },
        other => other,
    })?;

    let mr_url = extract_url_from_output(&output);
    let mr_iid = extract_mr_iid_from_url(&mr_url);

    Ok(serde_json::json!({
        "operation": "create-pr",
        "platform": "gitlab",
        "mr_url": mr_url,
        "mr_iid": mr_iid,
        "title": title,
        "draft": draft,
    }))
}

fn extract_pr_number_from_url(url: &str) -> Option<u64> {
    url.rsplit('/').next().and_then(|s| s.parse::<u64>().ok())
}

fn extract_mr_iid_from_url(url: &str) -> Option<u64> {
    url.rsplit('/').next().and_then(|s| s.parse::<u64>().ok())
}

fn extract_url_from_output(output: &str) -> String {
    output
        .lines()
        .find_map(|line| {
            let trimmed = line.trim();
            if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                Some(trimmed.to_string())
            } else {
                trimmed
                    .split_whitespace()
                    .find(|w| w.starts_with("http://") || w.starts_with("https://"))
                    .map(|s| s.to_string())
            }
        })
        .unwrap_or_else(|| output.trim().to_string())
}

pub fn auto_branch_name(prefix: &str, description: &str) -> String {
    let slug: String = description
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect();

    let slug: String = slug
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-");

    let slug = if slug.len() > 60 { &slug[..60] } else { &slug };
    let slug = slug.trim_end_matches('-');

    format!("{}/{}", prefix.trim_end_matches('/'), slug)
}

pub fn check_git_available() -> bool {
    std::process::Command::new("git")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

pub fn check_gh_available() -> bool {
    std::process::Command::new("gh")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

pub fn check_glab_available() -> bool {
    std::process::Command::new("glab")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::{CommandRunner, ProcessManager, ProcessOutput};
    use async_trait::async_trait;
    use std::sync::Mutex;
    use std::time::Duration;

    struct MockRunner {
        responses: Mutex<Vec<(i32, String, String)>>,
        captured_calls: Mutex<Vec<(String, Vec<String>)>>,
    }

    impl MockRunner {
        fn new(responses: Vec<(i32, String, String)>) -> Self {
            Self {
                responses: Mutex::new(responses),
                captured_calls: Mutex::new(Vec::new()),
            }
        }

        fn get_calls(&self) -> Vec<(String, Vec<String>)> {
            self.captured_calls.lock().expect("poisoned").clone()
        }
    }

    #[async_trait]
    impl CommandRunner for MockRunner {
        async fn run(
            &self,
            command: &str,
            args: &[&str],
            _working_dir: &Path,
            _env: &[(String, String)],
            _stdin_bytes: &[u8],
            _timeout: Duration,
            _grace_period: Duration,
            _step_id: Option<&str>,
        ) -> Result<ProcessOutput, PluginError> {
            self.captured_calls.lock().expect("poisoned").push((
                command.to_string(),
                args.iter().map(|s| s.to_string()).collect(),
            ));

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

    #[async_trait]
    impl CommandRunner for std::sync::Arc<MockRunner> {
        async fn run(
            &self,
            command: &str,
            args: &[&str],
            working_dir: &Path,
            env: &[(String, String)],
            stdin_bytes: &[u8],
            timeout: Duration,
            grace_period: Duration,
            step_id: Option<&str>,
        ) -> Result<ProcessOutput, PluginError> {
            (**self)
                .run(
                    command,
                    args,
                    working_dir,
                    env,
                    stdin_bytes,
                    timeout,
                    grace_period,
                    step_id,
                )
                .await
        }
    }

    #[tokio::test]
    async fn test_commit_operation() {
        use std::sync::Arc;
        let runner = Arc::new(MockRunner::new(vec![
            (0, String::new(), String::new()),
            (0, "M  file.txt\n".to_string(), String::new()),
            (0, "[main abc1234] commit\n".to_string(), String::new()),
            (0, "abc1234\n".to_string(), String::new()),
        ]));
        let pm =
            ProcessManager::with_runner(Duration::from_secs(10), Box::new(Arc::clone(&runner)));

        let result = git_commit(&pm, Path::new("/tmp"), "test commit", None)
            .await
            .unwrap();

        assert_eq!(result.operation, "commit");
        assert_eq!(result.commit_sha, Some("abc1234".to_string()));
        assert!(result.files_changed.is_some());

        let calls = runner.get_calls();
        assert!(!calls.is_empty(), "git must be called");
        let add_call = &calls[0];
        assert_eq!(
            add_call.1,
            vec!["add", "-A"],
            "first call must be git add -A"
        );
    }

    #[tokio::test]
    async fn test_commit_attribution() {
        use std::sync::Arc;
        let runner = Arc::new(MockRunner::new(vec![
            (0, String::new(), String::new()),
            (0, "A  new.txt\n".to_string(), String::new()),
            (0, "[main def5678] my message\n".to_string(), String::new()),
            (0, "def5678\n".to_string(), String::new()),
        ]));
        let pm =
            ProcessManager::with_runner(Duration::from_secs(10), Box::new(Arc::clone(&runner)));

        git_commit(&pm, Path::new("/tmp"), "my message", None)
            .await
            .unwrap();

        let calls = runner.get_calls();
        let commit_call = calls
            .iter()
            .find(|(_, args)| args.first().map(|a| a == "commit").unwrap_or(false))
            .expect("git commit call must exist");

        let msg_idx = commit_call
            .1
            .iter()
            .position(|a| a == "-m")
            .expect("-m flag must be present");
        let commit_message = &commit_call.1[msg_idx + 1];
        assert!(
            commit_message.contains("Co-authored-by: pulse-auto-dev"),
            "commit message must contain Co-authored-by trailer, got: {commit_message}"
        );
        assert!(
            commit_message.contains("\n\nCo-authored-by"),
            "trailer must be separated by blank line, got: {commit_message}"
        );
    }

    #[tokio::test]
    async fn test_diff_operation() {
        let runner = MockRunner::new(vec![
            (
                0,
                "diff --git a/foo.txt b/foo.txt\n+added line\n".to_string(),
                String::new(),
            ),
            (0, " M foo.txt\n M bar.txt\n".to_string(), String::new()),
        ]);
        let pm = ProcessManager::with_runner(Duration::from_secs(10), Box::new(runner));

        let result = git_diff(&pm, Path::new("/tmp"), None).await.unwrap();

        assert_eq!(result.operation, "diff");
        assert!(result.content.contains("diff --git"));
        assert_eq!(
            result.files_changed,
            Some(2),
            "two changed files from porcelain"
        );
    }

    #[tokio::test]
    async fn test_status_operation() {
        let runner = MockRunner::new(vec![
            (0, String::new(), String::new()),
            (0, "main\n".to_string(), String::new()),
        ]);
        let pm = ProcessManager::with_runner(Duration::from_secs(10), Box::new(runner));

        let result = git_status(&pm, Path::new("/tmp"), None).await.unwrap();

        assert_eq!(result.operation, "status");
        assert_eq!(result.branch, Some("main".to_string()));
        assert_eq!(result.files_changed, Some(0));

        let parsed: serde_json::Value =
            serde_json::from_str(&result.content).expect("content must be valid JSON");
        assert_eq!(parsed["clean"], true);
        assert_eq!(parsed["branch"], "main");
        assert_eq!(parsed["changed_files"], 0);
    }

    #[tokio::test]
    async fn test_status_dirty_repo() {
        let runner = MockRunner::new(vec![
            (0, " M foo.txt\nA  bar.txt\n".to_string(), String::new()),
            (0, "feature/x\n".to_string(), String::new()),
        ]);
        let pm = ProcessManager::with_runner(Duration::from_secs(10), Box::new(runner));

        let result = git_status(&pm, Path::new("/tmp"), None).await.unwrap();

        assert_eq!(result.files_changed, Some(2));
        assert_eq!(result.branch, Some("feature/x".to_string()));
        let parsed: serde_json::Value = serde_json::from_str(&result.content).unwrap();
        assert_eq!(parsed["clean"], false);
        assert_eq!(parsed["changed_files"], 2);
    }

    #[test]
    fn test_parse_commit_sha_from_output() {
        let output = "[main abc1234] commit message\n 1 file changed";
        assert_eq!(
            parse_commit_sha_from_output(output),
            Some("abc1234".to_string())
        );
    }

    #[test]
    fn test_parse_commit_sha_short() {
        let output = "[feature/test def5678] fix: something\n";
        assert_eq!(
            parse_commit_sha_from_output(output),
            Some("def5678".to_string())
        );
    }

    #[test]
    fn test_parse_commit_sha_root_commit() {
        let output = "[main (root-commit) abc1234] Initial commit\n";
        assert_eq!(
            parse_commit_sha_from_output(output),
            Some("abc1234".to_string())
        );
    }

    #[test]
    fn test_parse_commit_sha_root_commit_branch_named() {
        let output = "[feature/init (root-commit) ff00112] bootstrap project\n";
        assert_eq!(
            parse_commit_sha_from_output(output),
            Some("ff00112".to_string())
        );
    }

    #[test]
    fn test_count_porcelain_files() {
        assert_eq!(count_porcelain_files(""), 0);
        assert_eq!(count_porcelain_files("M  foo.txt\n"), 1);
        assert_eq!(count_porcelain_files("M  foo.txt\nA  bar.txt\n"), 2);
        assert_eq!(count_porcelain_files("M  foo.txt\n\nA  bar.txt\n"), 2);
    }

    #[test]
    fn protected_branches_list() {
        assert!(crate::safety::is_protected_branch("main"));
        assert!(crate::safety::is_protected_branch("master"));
        assert!(!crate::safety::is_protected_branch("feature/foo"));
    }

    #[tokio::test]
    async fn status_on_temp_repo() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();

        run_git_ok(&["init"], cwd).await.unwrap();
        run_git_ok(&["config", "user.email", "test@test.com"], cwd)
            .await
            .unwrap();
        run_git_ok(&["config", "user.name", "Test"], cwd)
            .await
            .unwrap();

        std::fs::write(dir.path().join("file.txt"), "hello").unwrap();
        run_git_ok(&["add", "."], cwd).await.unwrap();
        run_git_ok(&["commit", "-m", "init"], cwd).await.unwrap();

        let pm = ProcessManager::new(Duration::from_secs(10));
        let result = git_status(&pm, dir.path(), None).await.unwrap();
        let parsed: serde_json::Value =
            serde_json::from_str(&result.content).expect("must be JSON");
        assert_eq!(parsed["clean"], true);
    }

    #[tokio::test]
    async fn commit_on_temp_repo() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();

        run_git_ok(&["init"], cwd).await.unwrap();
        run_git_ok(&["config", "user.email", "test@test.com"], cwd)
            .await
            .unwrap();
        run_git_ok(&["config", "user.name", "Test"], cwd)
            .await
            .unwrap();

        std::fs::write(dir.path().join("a.txt"), "initial").unwrap();
        run_git_ok(&["add", "."], cwd).await.unwrap();
        run_git_ok(&["commit", "-m", "init"], cwd).await.unwrap();

        std::fs::write(dir.path().join("b.txt"), "new file").unwrap();
        let pm = ProcessManager::new(Duration::from_secs(10));
        let result = git_commit(&pm, dir.path(), "add b.txt", None)
            .await
            .unwrap();
        assert_eq!(result.operation, "commit");
        assert!(
            result
                .commit_sha
                .as_ref()
                .map(|s| !s.is_empty())
                .unwrap_or(false),
            "commit SHA must be non-empty"
        );
        assert_eq!(result.files_changed, Some(1));
    }

    #[tokio::test]
    async fn diff_on_temp_repo() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();

        run_git_ok(&["init"], cwd).await.unwrap();
        run_git_ok(&["config", "user.email", "test@test.com"], cwd)
            .await
            .unwrap();
        run_git_ok(&["config", "user.name", "Test"], cwd)
            .await
            .unwrap();

        std::fs::write(dir.path().join("a.txt"), "initial").unwrap();
        run_git_ok(&["add", "."], cwd).await.unwrap();
        run_git_ok(&["commit", "-m", "init"], cwd).await.unwrap();

        std::fs::write(dir.path().join("a.txt"), "modified").unwrap();

        let pm = ProcessManager::new(Duration::from_secs(10));
        let result = git_diff(&pm, dir.path(), None).await.unwrap();
        assert_eq!(result.operation, "diff");
        assert_eq!(result.files_changed, Some(1));
    }

    #[tokio::test]
    async fn create_branch_on_temp_repo() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();

        run_git_ok(&["init"], cwd).await.unwrap();
        run_git_ok(&["config", "user.email", "test@test.com"], cwd)
            .await
            .unwrap();
        run_git_ok(&["config", "user.name", "Test"], cwd)
            .await
            .unwrap();
        std::fs::write(dir.path().join("f.txt"), "x").unwrap();
        run_git_ok(&["add", "."], cwd).await.unwrap();
        run_git_ok(&["commit", "-m", "init"], cwd).await.unwrap();

        let result = create_branch(cwd, "feature/test", None).await.unwrap();
        assert_eq!(result["operation"], "create-branch");
        assert_eq!(result["branch"], "feature/test");
    }

    #[tokio::test]
    async fn log_on_temp_repo() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();

        run_git_ok(&["init"], cwd).await.unwrap();
        run_git_ok(&["config", "user.email", "test@test.com"], cwd)
            .await
            .unwrap();
        run_git_ok(&["config", "user.name", "Test"], cwd)
            .await
            .unwrap();
        std::fs::write(dir.path().join("f.txt"), "x").unwrap();
        run_git_ok(&["add", "."], cwd).await.unwrap();
        run_git_ok(&["commit", "-m", "first"], cwd).await.unwrap();

        let result = log(cwd, 5).await.unwrap();
        assert_eq!(result["count"], 1);
    }

    #[test]
    fn extract_pr_number_github_url() {
        assert_eq!(
            extract_pr_number_from_url("https://github.com/owner/repo/pull/42"),
            Some(42)
        );
    }

    #[test]
    fn extract_pr_number_trailing_text() {
        assert_eq!(
            extract_pr_number_from_url("https://github.com/owner/repo/pull/999"),
            Some(999)
        );
    }

    #[test]
    fn extract_pr_number_invalid_url() {
        assert_eq!(extract_pr_number_from_url("not-a-url"), None);
    }

    #[test]
    fn extract_mr_iid_gitlab_url() {
        assert_eq!(
            extract_mr_iid_from_url("https://gitlab.com/org/repo/-/merge_requests/17"),
            Some(17)
        );
    }

    #[test]
    fn extract_url_from_glab_output_direct() {
        let output = "https://gitlab.com/org/repo/-/merge_requests/5\n";
        assert_eq!(
            extract_url_from_output(output),
            "https://gitlab.com/org/repo/-/merge_requests/5"
        );
    }

    #[test]
    fn extract_url_from_glab_output_with_prefix() {
        let output =
            "Creating merge request...\n!5 https://gitlab.com/org/repo/-/merge_requests/5\n";
        assert_eq!(
            extract_url_from_output(output),
            "https://gitlab.com/org/repo/-/merge_requests/5"
        );
    }

    #[test]
    fn extract_url_from_glab_output_no_url() {
        assert_eq!(extract_url_from_output("no url here"), "no url here");
    }

    #[tokio::test]
    async fn detect_platform_no_remote() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();
        run_git_ok(&["init"], cwd).await.unwrap();

        let platform = detect_platform(cwd).await.unwrap();
        assert_eq!(platform, Platform::Unknown);
    }

    #[tokio::test]
    async fn detect_platform_github_remote() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();
        run_git_ok(&["init"], cwd).await.unwrap();
        run_git_ok(
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/owner/repo.git",
            ],
            cwd,
        )
        .await
        .unwrap();

        let platform = detect_platform(cwd).await.unwrap();
        assert_eq!(platform, Platform::GitHub);
    }

    #[tokio::test]
    async fn detect_platform_gitlab_remote() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();
        run_git_ok(&["init"], cwd).await.unwrap();
        run_git_ok(
            &["remote", "add", "origin", "git@gitlab.com:org/repo.git"],
            cwd,
        )
        .await
        .unwrap();

        let platform = detect_platform(cwd).await.unwrap();
        assert_eq!(platform, Platform::GitLab);
    }

    #[tokio::test]
    async fn create_pr_unknown_platform_returns_error() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();
        run_git_ok(&["init"], cwd).await.unwrap();
        run_git_ok(
            &[
                "remote",
                "add",
                "origin",
                "https://bitbucket.org/owner/repo.git",
            ],
            cwd,
        )
        .await
        .unwrap();

        let result = create_pr(cwd, "test PR", None, None, false, None).await;
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(matches!(err, GitOpsError::UnsupportedPlatform(_)));
    }

    #[test]
    fn auto_branch_simple() {
        assert_eq!(
            auto_branch_name("auto-dev/feature", "add pagination"),
            "auto-dev/feature/add-pagination"
        );
    }

    #[test]
    fn auto_branch_special_chars() {
        assert_eq!(
            auto_branch_name("auto-dev/fix", "fix: user's email (validation)"),
            "auto-dev/fix/fix-user-s-email-validation"
        );
    }

    #[test]
    fn auto_branch_truncation() {
        let long_desc = "a".repeat(200);
        let result = auto_branch_name("auto-dev/feature", &long_desc);
        assert!(result.len() <= "auto-dev/feature/".len() + 60);
    }

    #[test]
    fn auto_branch_empty_description() {
        assert_eq!(
            auto_branch_name("auto-dev/feature", ""),
            "auto-dev/feature/"
        );
    }

    #[test]
    fn auto_branch_trailing_prefix_slash() {
        assert_eq!(
            auto_branch_name("auto-dev/feature/", "test"),
            "auto-dev/feature/test"
        );
    }

    #[tokio::test]
    async fn run_cli_nonexistent_tool_returns_cli_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();
        let result = run_cli("nonexistent-tool-xyz", &["--version"], cwd).await;
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            GitOpsError::CliToolNotFound { .. }
        ));
    }

    #[test]
    fn test_validate_branch_component_empty() {
        let err = validate_branch_component("", "workflow_id").unwrap_err();
        assert!(err.message.contains("must not be empty"));
    }

    #[test]
    fn test_validate_branch_component_invalid_chars() {
        for ch in &[' ', '~', '^', ':', '?', '*', '[', '\\'] {
            let val = format!("wf{ch}id");
            let err = validate_branch_component(&val, "workflow_id").unwrap_err();
            assert!(
                err.message.contains("invalid git branch character"),
                "expected invalid char error for '{ch}', got: {}",
                err.message
            );
        }
    }

    #[test]
    fn test_validate_branch_component_double_dot() {
        let err = validate_branch_component("wf..id", "workflow_id").unwrap_err();
        assert!(err.message.contains(".."));
    }

    #[test]
    fn test_validate_branch_component_valid() {
        assert!(validate_branch_component("wf-001", "workflow_id").is_ok());
        assert!(validate_branch_component("task_99", "task_id").is_ok());
        assert!(validate_branch_component("feature-abc", "task_id").is_ok());
    }

    #[tokio::test]
    async fn test_branch_naming_convention() {
        use std::sync::Arc;
        let runner = Arc::new(MockRunner::new(vec![(0, String::new(), String::new())]));
        let pm =
            ProcessManager::with_runner(Duration::from_secs(10), Box::new(Arc::clone(&runner)));

        let result = git_branch(&pm, Path::new("/tmp"), "wf-001", "task-42", None)
            .await
            .unwrap();

        assert_eq!(result.operation, "branch");
        assert_eq!(result.branch, Some("auto-dev/wf-001/task-42".to_string()));
        assert_eq!(result.content, "auto-dev/wf-001/task-42");

        let calls = runner.get_calls();
        let checkout_call = calls
            .iter()
            .find(|(_, args)| args.first().map(|a| a == "checkout").unwrap_or(false))
            .expect("git checkout call must exist");
        assert!(
            checkout_call.1.contains(&"-b".to_string()),
            "must use -b flag"
        );
        assert!(
            checkout_call
                .1
                .contains(&"auto-dev/wf-001/task-42".to_string()),
            "must use correct branch name"
        );
    }

    #[tokio::test]
    async fn test_push_new_branch_sets_upstream() {
        use std::sync::Arc;
        let runner = Arc::new(MockRunner::new(vec![
            (1, String::new(), "fatal: no upstream".to_string()),
            (0, String::new(), String::new()),
        ]));
        let pm =
            ProcessManager::with_runner(Duration::from_secs(10), Box::new(Arc::clone(&runner)));

        let result = git_push(&pm, Path::new("/tmp"), Some("feature/new"), false, None)
            .await
            .unwrap();

        assert_eq!(result.operation, "push");
        assert_eq!(result.branch, Some("feature/new".to_string()));
        assert_eq!(result.pushed, Some(true));

        let calls = runner.get_calls();
        let push_call = calls
            .iter()
            .find(|(_, args)| args.first().map(|a| a == "push").unwrap_or(false))
            .expect("git push call must exist");
        assert!(
            push_call.1.contains(&"-u".to_string()),
            "must include -u flag when no upstream: {push_call:?}"
        );
        assert!(
            push_call.1.contains(&"origin".to_string()),
            "must include origin"
        );
        assert!(
            push_call.1.contains(&"feature/new".to_string()),
            "must include branch name"
        );
    }

    #[tokio::test]
    async fn test_push_existing_upstream_no_flag() {
        use std::sync::Arc;
        let runner = Arc::new(MockRunner::new(vec![
            (0, "origin/feature/existing\n".to_string(), String::new()),
            (0, String::new(), String::new()),
        ]));
        let pm =
            ProcessManager::with_runner(Duration::from_secs(10), Box::new(Arc::clone(&runner)));

        let result = git_push(
            &pm,
            Path::new("/tmp"),
            Some("feature/existing"),
            false,
            None,
        )
        .await
        .unwrap();

        assert_eq!(result.pushed, Some(true));

        let calls = runner.get_calls();
        let push_call = calls
            .iter()
            .find(|(_, args)| args.first().map(|a| a == "push").unwrap_or(false))
            .expect("git push call must exist");
        assert!(
            !push_call.1.contains(&"-u".to_string()),
            "must NOT include -u flag when upstream exists: {push_call:?}"
        );
    }

    #[tokio::test]
    async fn test_push_without_branch_reads_head() {
        use std::sync::Arc;
        let runner = Arc::new(MockRunner::new(vec![
            (0, "auto-dev/wf-1/t-1\n".to_string(), String::new()),
            (1, String::new(), "fatal: no upstream".to_string()),
            (0, String::new(), String::new()),
        ]));
        let pm =
            ProcessManager::with_runner(Duration::from_secs(10), Box::new(Arc::clone(&runner)));

        let result = git_push(&pm, Path::new("/tmp"), None, false, None)
            .await
            .unwrap();

        assert_eq!(result.branch, Some("auto-dev/wf-1/t-1".to_string()));
        assert_eq!(result.pushed, Some(true));
    }

    #[tokio::test]
    async fn test_branch_on_real_repo() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();

        run_git_ok(&["init"], cwd).await.unwrap();
        run_git_ok(&["config", "user.email", "t@t.com"], cwd)
            .await
            .unwrap();
        run_git_ok(&["config", "user.name", "T"], cwd)
            .await
            .unwrap();
        std::fs::write(dir.path().join("f.txt"), "x").unwrap();
        run_git_ok(&["add", "."], cwd).await.unwrap();
        run_git_ok(&["commit", "-m", "init"], cwd).await.unwrap();

        let pm = ProcessManager::new(Duration::from_secs(10));
        let result = git_branch(&pm, dir.path(), "wf-test", "task-99", None)
            .await
            .unwrap();
        assert_eq!(result.branch, Some("auto-dev/wf-test/task-99".to_string()));

        let current = run_git_ok(&["rev-parse", "--abbrev-ref", "HEAD"], cwd)
            .await
            .unwrap();
        assert_eq!(current.trim(), "auto-dev/wf-test/task-99");
    }

    #[tokio::test]
    async fn test_force_push_without_flag_uses_no_force_arg() {
        use std::sync::Arc;
        let runner = Arc::new(MockRunner::new(vec![
            (1, String::new(), "fatal: no upstream".to_string()),
            (0, String::new(), String::new()),
        ]));
        let pm =
            ProcessManager::with_runner(Duration::from_secs(10), Box::new(Arc::clone(&runner)));

        git_push(&pm, Path::new("/tmp"), Some("feature/x"), false, None)
            .await
            .unwrap();

        let calls = runner.get_calls();
        let push_call = calls
            .iter()
            .find(|(_, args)| args.first().map(|a| a == "push").unwrap_or(false))
            .expect("git push call must exist");
        assert!(
            !push_call.1.contains(&"--force".to_string()),
            "must NOT include --force when force=false: {push_call:?}"
        );
    }

    #[tokio::test]
    async fn test_force_push_with_flag_uses_force_arg() {
        use std::sync::Arc;
        let runner = Arc::new(MockRunner::new(vec![(0, String::new(), String::new())]));
        let pm =
            ProcessManager::with_runner(Duration::from_secs(10), Box::new(Arc::clone(&runner)));

        let result = git_push(&pm, Path::new("/tmp"), Some("feature/x"), true, None)
            .await
            .unwrap();

        assert_eq!(result.pushed, Some(true));
        let calls = runner.get_calls();
        let push_call = calls
            .iter()
            .find(|(_, args)| args.first().map(|a| a == "push").unwrap_or(false))
            .expect("git push call must exist");
        assert!(
            push_call.1.contains(&"--force".to_string()),
            "must include --force when force=true: {push_call:?}"
        );
        assert!(
            push_call.1.contains(&"origin".to_string()),
            "must include origin"
        );
        assert!(
            push_call.1.contains(&"feature/x".to_string()),
            "must include branch name"
        );
    }

    #[tokio::test]
    async fn test_git_delete_branch_mock() {
        use std::sync::Arc;
        let runner = Arc::new(MockRunner::new(vec![(0, String::new(), String::new())]));
        let pm =
            ProcessManager::with_runner(Duration::from_secs(10), Box::new(Arc::clone(&runner)));

        let result = git_delete_branch(&pm, Path::new("/tmp"), "feature/old", false, None)
            .await
            .unwrap();

        assert_eq!(result.operation, "delete-branch");
        assert_eq!(result.branch, Some("feature/old".to_string()));

        let calls = runner.get_calls();
        let branch_call = calls
            .iter()
            .find(|(_, args)| args.first().map(|a| a == "branch").unwrap_or(false))
            .expect("git branch call must exist");
        assert!(
            branch_call.1.contains(&"-d".to_string()),
            "force=false must use -d"
        );
        assert!(
            !branch_call.1.contains(&"-D".to_string()),
            "force=false must not use -D"
        );
    }

    #[tokio::test]
    async fn test_git_delete_branch_force_flag() {
        use std::sync::Arc;
        let runner = Arc::new(MockRunner::new(vec![(0, String::new(), String::new())]));
        let pm =
            ProcessManager::with_runner(Duration::from_secs(10), Box::new(Arc::clone(&runner)));

        git_delete_branch(&pm, Path::new("/tmp"), "feature/old", true, None)
            .await
            .unwrap();

        let calls = runner.get_calls();
        let branch_call = calls
            .iter()
            .find(|(_, args)| args.first().map(|a| a == "branch").unwrap_or(false))
            .expect("git branch call must exist");
        assert!(
            branch_call.1.contains(&"-D".to_string()),
            "force=true must use -D"
        );
    }

    #[test]
    fn test_parse_remote_url_github_https() {
        let info = parse_remote_url("https://github.com/owner/myrepo.git");
        assert_eq!(info.name, "github");
        assert_eq!(info.owner, Some("owner".to_string()));
        assert_eq!(info.repo, Some("myrepo".to_string()));
    }

    #[test]
    fn test_parse_remote_url_github_https_no_git_suffix() {
        let info = parse_remote_url("https://github.com/owner/myrepo");
        assert_eq!(info.name, "github");
        assert_eq!(info.owner, Some("owner".to_string()));
        assert_eq!(info.repo, Some("myrepo".to_string()));
    }

    #[test]
    fn test_parse_remote_url_github_ssh() {
        let info = parse_remote_url("git@github.com:owner/myrepo.git");
        assert_eq!(info.name, "github");
        assert_eq!(info.owner, Some("owner".to_string()));
        assert_eq!(info.repo, Some("myrepo".to_string()));
    }

    #[test]
    fn test_parse_remote_url_gitlab_https() {
        let info = parse_remote_url("https://gitlab.com/group/project.git");
        assert_eq!(info.name, "gitlab");
        assert_eq!(info.owner, Some("group".to_string()));
        assert_eq!(info.repo, Some("project".to_string()));
    }

    #[test]
    fn test_parse_remote_url_gitlab_ssh() {
        let info = parse_remote_url("git@gitlab.com:group/project.git");
        assert_eq!(info.name, "gitlab");
        assert_eq!(info.owner, Some("group".to_string()));
        assert_eq!(info.repo, Some("project".to_string()));
    }

    #[test]
    fn test_parse_remote_url_unknown() {
        let info = parse_remote_url("https://bitbucket.org/owner/repo.git");
        assert_eq!(info.name, "unknown");
        assert!(info.owner.is_none());
        assert!(info.repo.is_none());
    }

    #[test]
    fn test_parse_remote_url_gitlab_in_repo_name_not_matched() {
        let info = parse_remote_url("https://github.com/owner/gitlab-tools.git");
        assert_eq!(
            info.name, "github",
            "a repo named 'gitlab-tools' on github.com must be detected as github, not gitlab"
        );
    }

    #[test]
    fn test_parse_remote_url_non_com_gitlab_is_unknown() {
        let info = parse_remote_url("https://self-hosted-gitlab.example.com/owner/repo.git");
        assert_eq!(
            info.name, "unknown",
            "self-hosted gitlab without gitlab.com must be unknown (strict matching)"
        );
    }

    #[tokio::test]
    async fn test_detect_github_https() {
        let runner = MockRunner::new(vec![(
            0,
            "https://github.com/owner/myrepo.git\n".to_string(),
            String::new(),
        )]);
        let pm = ProcessManager::with_runner(Duration::from_secs(10), Box::new(runner));
        let info = git_detect_platform(&pm, Path::new("/tmp"), None)
            .await
            .unwrap();
        assert_eq!(info.name, "github");
        assert_eq!(info.owner, Some("owner".to_string()));
        assert_eq!(info.repo, Some("myrepo".to_string()));
    }

    #[tokio::test]
    async fn test_detect_github_ssh() {
        let runner = MockRunner::new(vec![(
            0,
            "git@github.com:owner/myrepo.git\n".to_string(),
            String::new(),
        )]);
        let pm = ProcessManager::with_runner(Duration::from_secs(10), Box::new(runner));
        let info = git_detect_platform(&pm, Path::new("/tmp"), None)
            .await
            .unwrap();
        assert_eq!(info.name, "github");
        assert_eq!(info.owner, Some("owner".to_string()));
    }

    #[tokio::test]
    async fn test_detect_gitlab_https() {
        let runner = MockRunner::new(vec![(
            0,
            "https://gitlab.com/group/project.git\n".to_string(),
            String::new(),
        )]);
        let pm = ProcessManager::with_runner(Duration::from_secs(10), Box::new(runner));
        let info = git_detect_platform(&pm, Path::new("/tmp"), None)
            .await
            .unwrap();
        assert_eq!(info.name, "gitlab");
        assert_eq!(info.owner, Some("group".to_string()));
        assert_eq!(info.repo, Some("project".to_string()));
    }

    #[tokio::test]
    async fn test_detect_gitlab_ssh() {
        let runner = MockRunner::new(vec![(
            0,
            "git@gitlab.com:group/project.git\n".to_string(),
            String::new(),
        )]);
        let pm = ProcessManager::with_runner(Duration::from_secs(10), Box::new(runner));
        let info = git_detect_platform(&pm, Path::new("/tmp"), None)
            .await
            .unwrap();
        assert_eq!(info.name, "gitlab");
    }

    #[tokio::test]
    async fn test_detect_unknown_platform() {
        let runner = MockRunner::new(vec![(
            0,
            "https://bitbucket.org/owner/repo.git\n".to_string(),
            String::new(),
        )]);
        let pm = ProcessManager::with_runner(Duration::from_secs(10), Box::new(runner));
        let info = git_detect_platform(&pm, Path::new("/tmp"), None)
            .await
            .unwrap();
        assert_eq!(info.name, "unknown");
    }

    #[tokio::test]
    async fn test_detect_platform_no_remote_returns_unknown() {
        let runner = MockRunner::new(vec![(
            128,
            String::new(),
            "fatal: No such remote 'origin'".to_string(),
        )]);
        let pm = ProcessManager::with_runner(Duration::from_secs(10), Box::new(runner));
        let info = git_detect_platform(&pm, Path::new("/tmp"), None)
            .await
            .unwrap();
        assert_eq!(info.name, "unknown");
    }

    #[tokio::test]
    async fn test_create_pr_github_mock() {
        let runner = MockRunner::new(vec![
            (
                0,
                "https://github.com/owner/repo.git\n".to_string(),
                String::new(),
            ),
            (
                0,
                "https://github.com/owner/repo/pull/42\n".to_string(),
                String::new(),
            ),
        ]);
        let pm = ProcessManager::with_runner(Duration::from_secs(10), Box::new(runner));

        let result = git_create_pr(&pm, Path::new("/tmp"), "My PR", None, None, false, None)
            .await
            .unwrap();

        assert_eq!(result["platform"], "github");
        assert_eq!(result["pr_url"], "https://github.com/owner/repo/pull/42");
        assert_eq!(result["pr_number"], 42);
        assert_eq!(result["title"], "My PR");
    }

    #[tokio::test]
    async fn test_create_pr_gitlab_mock() {
        let runner = MockRunner::new(vec![
            (
                0,
                "https://gitlab.com/group/project.git\n".to_string(),
                String::new(),
            ),
            (
                0,
                "https://gitlab.com/group/project/-/merge_requests/7\n".to_string(),
                String::new(),
            ),
        ]);
        let pm = ProcessManager::with_runner(Duration::from_secs(10), Box::new(runner));

        let result = git_create_pr(&pm, Path::new("/tmp"), "My MR", None, None, false, None)
            .await
            .unwrap();

        assert_eq!(result["platform"], "gitlab");
        assert_eq!(result["mr_iid"], 7);
        assert_eq!(result["title"], "My MR");
    }

    #[tokio::test]
    async fn test_create_pr_unknown_platform_returns_error() {
        let runner = MockRunner::new(vec![(
            0,
            "https://bitbucket.org/owner/repo.git\n".to_string(),
            String::new(),
        )]);
        let pm = ProcessManager::with_runner(Duration::from_secs(10), Box::new(runner));

        let result = git_create_pr(&pm, Path::new("/tmp"), "PR", None, None, false, None).await;
        assert!(result.is_err(), "unknown platform must return error");
        assert!(result
            .unwrap_err()
            .message
            .contains("cannot detect GitHub or GitLab"));
    }

    #[test]
    fn test_gh_not_found_error_message() {
        let e = PluginError::not_found("command not found: gh");
        let remapped = if e.code == "NOT_FOUND" {
            PluginError::execution(
                "gh CLI not found. Install GitHub CLI: https://cli.github.com/ and run `gh auth login`",
            )
        } else {
            e
        };
        assert!(
            remapped.message.contains("Install GitHub CLI"),
            "message must contain install instructions"
        );
        assert!(
            !remapped.message.contains("token"),
            "no token info must appear in error"
        );
    }

    #[test]
    fn test_glab_not_found_error_message() {
        let e = PluginError::not_found("command not found: glab");
        let remapped = if e.code == "NOT_FOUND" {
            PluginError::execution(
                "glab CLI not found. Install GitLab CLI: https://gitlab.com/gitlab-org/cli and run `glab auth login`",
            )
        } else {
            e
        };
        assert!(remapped.message.contains("Install GitLab CLI"));
        assert!(!remapped.message.contains("token"));
    }
}
