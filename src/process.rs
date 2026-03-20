//! Process management for the git-ops plugin.
//!
//! Provides [`ProcessManager`] for spawning CLI processes with timeout escalation
//! (SIGTERM → grace period → SIGKILL) and health checks, plus the [`CommandRunner`]
//! trait that enables [`MockCommandRunner`] for unit tests.

use async_trait::async_trait;
use crate::error::PluginError;
use std::path::Path;
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::sync::OnceCell;
use tracing::{debug, error, info, warn};

/// Captured output from a spawned child process.
#[derive(Debug, Clone)]
pub struct ProcessOutput {
    /// Contents of stdout.
    pub stdout: String,
    /// Contents of stderr.
    pub stderr: String,
    /// OS exit code; `-1` when the code is unavailable (e.g. killed by signal).
    pub exit_code: i32,
    /// Wall-clock duration of the process in milliseconds.
    pub duration_ms: u64,
}

/// Abstraction over process spawning.  Real code uses [`TokioCommandRunner`];
/// tests inject a [`MockCommandRunner`].
#[async_trait]
pub trait CommandRunner: Send + Sync {
    /// Spawn `command` with `args`, run it inside `working_dir`, inject `env`
    /// additively, and return the captured output.
    ///
    /// The implementation is responsible for enforcing `timeout` and the
    /// `grace_period` escalation (SIGTERM → grace → SIGKILL).
    ///
    /// `stdin_bytes` is written to the child's stdin if non-empty; the stdin
    /// pipe is closed immediately after writing so the child receives EOF.
    ///
    /// `step_id` is threaded through all per-step log lines when provided.
    #[allow(clippy::too_many_arguments)]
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
    ) -> Result<ProcessOutput, PluginError>;
}

/// Production [`CommandRunner`] backed by [`tokio::process::Command`].
pub struct TokioCommandRunner;

#[async_trait]
impl CommandRunner for TokioCommandRunner {
    #[allow(clippy::too_many_arguments)]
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
        let start = Instant::now();
        let sid = step_id.unwrap_or("");

        let mut cmd = tokio::process::Command::new(command);
        cmd.args(args)
            .current_dir(working_dir)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());

        // Additive env — never clear inherited environment.
        for (k, v) in env {
            cmd.env(k, v);
        }

        // Configure stdin: pipe if we have bytes to write, null otherwise.
        if !stdin_bytes.is_empty() {
            cmd.stdin(std::process::Stdio::piped());
        } else {
            cmd.stdin(std::process::Stdio::null());
        }

        debug!(
            plugin = "git-ops",
            command = command,
            working_dir = %working_dir.display(),
            step_id = sid,
            "spawning CLI process"
        );

        let mut child = cmd.spawn().map_err(|e| {
            error!(
                plugin = "git-ops",
                error = %e,
                command = command,
                step_id = sid,
                "failed to spawn process"
            );
            if e.kind() == std::io::ErrorKind::NotFound {
                PluginError::not_found(format!("command not found: {command}"))
            } else {
                PluginError::execution(format!("failed to spawn process '{command}': {e}"))
            }
        })?;

        // Write stdin bytes then close the pipe so the child receives EOF.
        if !stdin_bytes.is_empty() {
            if let Some(mut stdin_handle) = child.stdin.take() {
                use tokio::io::AsyncWriteExt;
                let _ = stdin_handle.write_all(stdin_bytes).await;
                // Drop here to close stdin (EOF for child)
            }
        }

        // Grab I/O handles and spawn concurrent readers to prevent the OS pipe
        // buffer (~64 KB) from filling and blocking the child before it exits.
        // This avoids spurious timeouts for large output (e.g. full JSON sessions).
        let stdout_handle = child.stdout.take();
        let stderr_handle = child.stderr.take();

        let stdout_task = tokio::spawn(async move {
            let mut bytes = Vec::new();
            if let Some(mut h) = stdout_handle {
                let _ = h.read_to_end(&mut bytes).await;
            }
            bytes
        });
        let stderr_task = tokio::spawn(async move {
            let mut bytes = Vec::new();
            if let Some(mut h) = stderr_handle {
                let _ = h.read_to_end(&mut bytes).await;
            }
            bytes
        });

        let wait_result = tokio::time::timeout(timeout, child.wait()).await;
        let duration_ms = start.elapsed().as_millis() as u64;

        match wait_result {
            Ok(Ok(status)) => {
                // Pipe readers complete as soon as the child closes its end.
                let stdout_bytes = stdout_task.await.unwrap_or_default();
                let stderr_bytes = stderr_task.await.unwrap_or_default();

                let exit_code = status.code().unwrap_or(-1);
                let stdout = String::from_utf8_lossy(&stdout_bytes).into_owned();
                let stderr = String::from_utf8_lossy(&stderr_bytes).into_owned();

                debug!(
                    plugin = "git-ops",
                    exit_code = exit_code,
                    duration_ms = duration_ms,
                    step_id = sid,
                    "process completed"
                );

                Ok(ProcessOutput {
                    stdout,
                    stderr,
                    exit_code,
                    duration_ms,
                })
            }

            Ok(Err(wait_err)) => {
                error!(
                    plugin = "git-ops",
                    error = %wait_err,
                    step_id = sid,
                    "failed waiting for child process"
                );
                Err(PluginError::execution(format!(
                    "process wait failed: {wait_err}"
                )))
            }

            Err(_elapsed) => {
                warn!(
                    plugin = "git-ops",
                    command = command,
                    timeout_ms = timeout.as_millis(),
                    step_id = sid,
                    "process timed out, sending SIGTERM"
                );

                // Send SIGTERM on Unix so the process can clean up.
                #[cfg(unix)]
                if let Some(pid) = child.id() {
                    use nix::sys::signal::{kill, Signal};
                    use nix::unistd::Pid;
                    let _ = kill(Pid::from_raw(pid as i32), Signal::SIGTERM);
                }

                // Wait out the grace period before escalating.
                tokio::time::sleep(grace_period).await;

                warn!(
                    plugin = "git-ops",
                    grace_period_ms = grace_period.as_millis(),
                    step_id = sid,
                    "grace period expired, sending SIGKILL"
                );
                let _ = child.kill().await;
                // Reap the child after SIGKILL to prevent zombie accumulation.
                // Per Tokio docs: "After calling kill, you should call wait."
                let _ = child.wait().await;

                // The child is dead; pipe readers drain what was buffered and finish.
                let _ = stdout_task.await.unwrap_or_default();
                let _ = stderr_task.await.unwrap_or_default();

                Err(PluginError::execution(format!(
                    "process timed out after {}ms",
                    timeout.as_millis()
                )))
            }
        }
    }
}

/// Manages spawning CLI processes with configurable timeout escalation and
/// a cached health check for the `git` CLI binary.
pub struct ProcessManager {
    timeout: Duration,
    grace_period: Duration,
    runner: Box<dyn CommandRunner>,
    health_cache: OnceCell<Result<(), String>>,
}

impl ProcessManager {
    /// Create a `ProcessManager` backed by [`TokioCommandRunner`] with
    /// `timeout` and a default 5-second SIGTERM grace period.
    pub fn new(timeout: Duration) -> Self {
        Self {
            timeout,
            grace_period: Duration::from_secs(5),
            runner: Box::new(TokioCommandRunner),
            health_cache: OnceCell::new(),
        }
    }

    /// Create a `ProcessManager` with a custom [`CommandRunner`].
    /// Intended for testing only.
    #[doc(hidden)]
    pub fn with_runner(timeout: Duration, runner: Box<dyn CommandRunner>) -> Self {
        Self {
            timeout,
            grace_period: Duration::from_secs(5),
            runner,
            health_cache: OnceCell::new(),
        }
    }

    /// Spawn `command args` inside `working_dir` with additive `env` vars.
    ///
    /// On timeout the implementation sends SIGTERM, waits the configured grace
    /// period, and then sends SIGKILL — guaranteeing no zombie processes.
    ///
    /// * `working_dir` is always set explicitly — the parent working directory
    ///   is never inherited.
    /// * `env` entries are added to the inherited environment (not a clean slate).
    /// * `step_id` is included in all per-step log lines when `Some`.
    pub async fn spawn_and_wait(
        &self,
        command: &str,
        args: &[&str],
        working_dir: &Path,
        env: &[(String, String)],
        step_id: Option<&str>,
    ) -> Result<ProcessOutput, PluginError> {
        self.spawn_and_wait_with_stdin(command, args, working_dir, env, &[], step_id)
            .await
    }

    /// Like [`spawn_and_wait`] but writes `stdin_bytes` to the child's stdin
    /// before waiting, then closes the pipe so the child receives EOF.
    pub async fn spawn_and_wait_with_stdin(
        &self,
        command: &str,
        args: &[&str],
        working_dir: &Path,
        env: &[(String, String)],
        stdin_bytes: &[u8],
        step_id: Option<&str>,
    ) -> Result<ProcessOutput, PluginError> {
        info!(
            plugin = "git-ops",
            command = command,
            working_dir = %working_dir.display(),
            timeout_ms = self.timeout.as_millis(),
            step_id = step_id.unwrap_or(""),
            "spawning CLI process via ProcessManager"
        );

        self.runner
            .run(
                command,
                args,
                working_dir,
                env,
                stdin_bytes,
                self.timeout,
                self.grace_period,
                step_id,
            )
            .await
    }

    /// Verify that `git` is reachable and its version is >= 2.20.
    ///
    /// The result is cached after the first call so subsequent invocations are free.
    ///
    /// **Note:** `working_dir` is only used on the *first* call; subsequent calls
    /// return the cached result regardless of the `working_dir` argument.
    pub async fn check_tool_health(&self, working_dir: &Path) -> Result<(), PluginError> {
        let cached = self
            .health_cache
            .get_or_init(|| async {
                match self
                    .spawn_and_wait("git", &["--version"], working_dir, &[], None)
                    .await
                {
                    Ok(output) if output.exit_code == 0 => {
                        match parse_git_version(&output.stdout) {
                            Some((major, minor)) if is_git_version_sufficient(major, minor) => {
                                info!(
                                    plugin = "git-ops",
                                    status = "healthy",
                                    version = format!("{major}.{minor}"),
                                    major,
                                    minor,
                                    "git health check passed"
                                );
                                Ok(())
                            }
                            Some((major, minor)) => {
                                error!(
                                    plugin = "git-ops",
                                    status = "error",
                                    major,
                                    minor,
                                    min_major = 2u32,
                                    min_minor = 20u32,
                                    "git version too old"
                                );
                                Err(format!("git version {major}.{minor} is below minimum 2.20"))
                            }
                            None => {
                                let raw = output.stdout.trim().to_string();
                                error!(
                                    plugin = "git-ops",
                                    status = "error",
                                    raw = %raw,
                                    "could not parse git version output"
                                );
                                Err(format!("could not parse git version from: {raw}"))
                            }
                        }
                    }
                    Ok(output) => {
                        error!(
                            plugin = "git-ops",
                            status = "error",
                            exit_code = output.exit_code,
                            stderr = %output.stderr,
                            "git health check failed"
                        );
                        Err(format!(
                            "git --version exited with code {}",
                            output.exit_code
                        ))
                    }
                    Err(e) => {
                        error!(
                            plugin = "git-ops",
                            status = "error",
                            reason = %e,
                            "git CLI not found"
                        );
                        Err(e.to_string())
                    }
                }
            })
            .await;

        match cached {
            Ok(()) => Ok(()),
            Err(msg) => Err(PluginError::not_found(format!(
                "git not found or not functional: {msg}"
            ))),
        }
    }
}

/// Free-function wrapper around [`ProcessManager::check_tool_health`].
///
/// Provided for callers that prefer the function form.
pub async fn check_tool_health(
    process_mgr: &ProcessManager,
    working_dir: &Path,
) -> Result<(), PluginError> {
    process_mgr.check_tool_health(working_dir).await
}

/// Parse `git --version` output into `(major, minor)`.
///
/// Handles formats like "git version 2.39.2" and "git version 2.39.2.windows.1".
pub fn parse_git_version(output: &str) -> Option<(u32, u32)> {
    let version_str = output.trim().strip_prefix("git version ")?;
    let mut parts = version_str.split('.');
    let major: u32 = parts.next()?.parse().ok()?;
    let minor: u32 = parts.next()?.parse().ok()?;
    Some((major, minor))
}

/// Returns `true` when the git version satisfies the minimum requirement of 2.20.
pub fn is_git_version_sufficient(major: u32, minor: u32) -> bool {
    major > 2 || (major == 2 && minor >= 20)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Test double that returns pre-configured [`ProcessOutput`] values.
    ///
    /// Each call pops the first entry from `responses`.  After the list is
    /// exhausted it returns a default success response.
    ///
    /// The runner also captures `working_dir`, `env`, and `stdin_bytes` from
    /// the last call so tests can assert on those parameters.
    struct MockCommandRunner {
        /// `(exit_code, stdout, stderr, delay_ms)`
        responses: Mutex<Vec<(i32, String, String, u64)>>,
        /// Working directory passed to the most recent `run()` call.
        last_working_dir: Mutex<Option<std::path::PathBuf>>,
        /// Env pairs passed to the most recent `run()` call.
        last_env: Mutex<Vec<(String, String)>>,
        /// Stdin bytes passed to the most recent `run()` call.
        last_stdin: Mutex<Vec<u8>>,
    }

    impl MockCommandRunner {
        fn new(responses: Vec<(i32, String, String, u64)>) -> Self {
            Self {
                responses: Mutex::new(responses),
                last_working_dir: Mutex::new(None),
                last_env: Mutex::new(Vec::new()),
                last_stdin: Mutex::new(Vec::new()),
            }
        }
    }

    #[async_trait]
    impl CommandRunner for std::sync::Arc<MockCommandRunner> {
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

    #[async_trait]
    impl CommandRunner for MockCommandRunner {
        async fn run(
            &self,
            _command: &str,
            _args: &[&str],
            working_dir: &Path,
            env: &[(String, String)],
            stdin_bytes: &[u8],
            timeout: Duration,
            _grace_period: Duration,
            _step_id: Option<&str>,
        ) -> Result<ProcessOutput, PluginError> {
            // Capture for assertion in tests.
            *self
                .last_working_dir
                .lock()
                .expect("MockCommandRunner mutex poisoned") = Some(working_dir.to_path_buf());
            *self
                .last_env
                .lock()
                .expect("MockCommandRunner mutex poisoned") = env.to_vec();
            *self
                .last_stdin
                .lock()
                .expect("MockCommandRunner mutex poisoned") = stdin_bytes.to_vec();

            let (exit_code, stdout, stderr, delay_ms) = {
                let mut guard = self
                    .responses
                    .lock()
                    .expect("MockCommandRunner mutex poisoned");
                if guard.is_empty() {
                    (0, String::new(), String::new(), 0)
                } else {
                    guard.remove(0)
                }
            };

            if delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                // Simulate the timeout error that TokioCommandRunner would return.
                if Duration::from_millis(delay_ms) > timeout {
                    return Err(PluginError::execution(format!(
                        "process timed out after {}ms",
                        timeout.as_millis()
                    )));
                }
            }

            Ok(ProcessOutput {
                stdout,
                stderr,
                exit_code,
                duration_ms: delay_ms,
            })
        }
    }

    #[tokio::test]
    async fn test_spawn_and_wait_success() {
        let runner =
            MockCommandRunner::new(vec![(0, "hello stdout".to_string(), String::new(), 0)]);
        let pm = ProcessManager::with_runner(Duration::from_secs(10), Box::new(runner));

        let result = pm
            .spawn_and_wait("echo", &["hello"], Path::new("/tmp"), &[], None)
            .await;

        assert!(result.is_ok(), "expected Ok, got: {result:?}");
        let output = result.unwrap();
        assert_eq!(output.exit_code, 0);
        assert_eq!(output.stdout, "hello stdout");
    }

    #[tokio::test]
    async fn test_spawn_and_wait_nonzero_exit() {
        let runner =
            MockCommandRunner::new(vec![(1, String::new(), "error occurred".to_string(), 0)]);
        let pm = ProcessManager::with_runner(Duration::from_secs(10), Box::new(runner));

        let result = pm
            .spawn_and_wait("false", &[], Path::new("/tmp"), &[], None)
            .await;

        assert!(
            result.is_ok(),
            "non-zero exit should be Ok(output), got: {result:?}"
        );
        let output = result.unwrap();
        assert_eq!(output.exit_code, 1);
        assert_eq!(output.stderr, "error occurred");
    }

    #[tokio::test]
    async fn test_spawn_and_wait_timeout_sigterm() {
        // delay_ms (5 000) > timeout (100 ms) → MockCommandRunner returns Err.
        let runner = MockCommandRunner::new(vec![(0, String::new(), String::new(), 5_000)]);
        let pm = ProcessManager::with_runner(Duration::from_millis(100), Box::new(runner));

        let result = pm
            .spawn_and_wait("slow-process", &[], Path::new("/tmp"), &[], None)
            .await;

        assert!(result.is_err(), "expected Err on timeout, got: {result:?}");
        let err = result.unwrap_err();
        assert!(
            err.message.contains("timed out"),
            "expected 'timed out' in message, got: {}",
            err.message
        );
    }

    #[tokio::test]
    async fn test_spawn_and_wait_env_injected() {
        use std::sync::Arc;

        let runner = Arc::new(MockCommandRunner::new(vec![(
            0,
            String::new(),
            String::new(),
            0,
        )]));
        let runner_box: Box<dyn CommandRunner> = Box::new(Arc::clone(&runner));
        let pm = ProcessManager::with_runner(Duration::from_secs(10), runner_box);

        let env = vec![
            ("MY_VAR".to_string(), "my_value".to_string()),
            ("OTHER".to_string(), "42".to_string()),
        ];
        let _ = pm
            .spawn_and_wait("echo", &[], Path::new("/tmp"), &env, Some("step-env-test"))
            .await;

        let captured_env = runner.last_env.lock().expect("mutex poisoned").clone();
        assert_eq!(
            captured_env, env,
            "env vars must be passed through to the runner"
        );
    }

    #[tokio::test]
    async fn test_spawn_and_wait_working_dir_set() {
        use std::sync::Arc;

        let runner = Arc::new(MockCommandRunner::new(vec![(
            0,
            String::new(),
            String::new(),
            0,
        )]));
        let runner_box: Box<dyn CommandRunner> = Box::new(Arc::clone(&runner));
        let pm = ProcessManager::with_runner(Duration::from_secs(10), runner_box);

        let working_dir = Path::new("/var/tmp");
        let _ = pm
            .spawn_and_wait("echo", &[], working_dir, &[], Some("step-wd-test"))
            .await;

        let captured_wd = runner
            .last_working_dir
            .lock()
            .expect("mutex poisoned")
            .clone();
        assert_eq!(
            captured_wd,
            Some(working_dir.to_path_buf()),
            "working_dir must be passed through to the runner"
        );
    }

    #[tokio::test]
    async fn test_spawn_and_wait_with_stdin() {
        use std::sync::Arc;

        let runner = Arc::new(MockCommandRunner::new(vec![(
            0,
            "got stdin".to_string(),
            String::new(),
            0,
        )]));
        let runner_box: Box<dyn CommandRunner> = Box::new(Arc::clone(&runner));
        let pm = ProcessManager::with_runner(Duration::from_secs(10), runner_box);

        let stdin_content = b"hello from stdin";
        let result = pm
            .spawn_and_wait_with_stdin(
                "cat",
                &[],
                Path::new("/tmp"),
                &[],
                stdin_content,
                Some("step-stdin-test"),
            )
            .await;

        assert!(result.is_ok(), "expected Ok, got: {result:?}");
        let captured_stdin = runner.last_stdin.lock().expect("mutex poisoned").clone();
        assert_eq!(
            captured_stdin,
            stdin_content.to_vec(),
            "stdin bytes must be passed through to the runner"
        );
    }

    #[tokio::test]
    async fn test_health_check_success() {
        let runner = MockCommandRunner::new(vec![(
            0,
            "git version 2.39.2\n".to_string(),
            String::new(),
            0,
        )]);
        let pm = ProcessManager::with_runner(Duration::from_secs(10), Box::new(runner));

        let result = pm.check_tool_health(Path::new("/tmp")).await;
        assert!(result.is_ok(), "health check should pass: {result:?}");
    }

    #[tokio::test]
    async fn test_health_check_failure_old_version() {
        let runner = MockCommandRunner::new(vec![(
            0,
            "git version 2.19.0\n".to_string(),
            String::new(),
            0,
        )]);
        let pm = ProcessManager::with_runner(Duration::from_secs(10), Box::new(runner));

        let result = pm.check_tool_health(Path::new("/tmp")).await;
        assert!(result.is_err(), "health check should fail for old version");
        let err = result.unwrap_err();
        assert!(
            err.message.contains("2.19") || err.message.contains("below minimum"),
            "unexpected message: {}",
            err.message
        );
    }

    #[tokio::test]
    async fn test_health_check_failure_not_found() {
        let runner = MockCommandRunner::new(vec![(
            1,
            String::new(),
            "command not found: git".to_string(),
            0,
        )]);
        let pm = ProcessManager::with_runner(Duration::from_secs(10), Box::new(runner));

        let result = pm.check_tool_health(Path::new("/tmp")).await;
        assert!(result.is_err(), "health check should fail: {result:?}");
        let err = result.unwrap_err();
        assert_eq!(err.code, "NOT_FOUND");
        assert!(
            err.message.contains("git not found or not functional"),
            "unexpected message: {}",
            err.message
        );
    }

    #[tokio::test]
    async fn test_health_check_cached_after_first_call() {
        // First call succeeds; second call would return failure — but the cache
        // means the second runner response is never consumed.
        let runner = MockCommandRunner::new(vec![
            (0, "git version 2.39.2\n".to_string(), String::new(), 0),
            (1, String::new(), "should not reach this".to_string(), 0),
        ]);
        let pm = ProcessManager::with_runner(Duration::from_secs(10), Box::new(runner));

        let first = pm.check_tool_health(Path::new("/tmp")).await;
        let second = pm.check_tool_health(Path::new("/tmp")).await;

        assert!(first.is_ok(), "first check should pass");
        assert!(
            second.is_ok(),
            "second check should return cached Ok result"
        );
    }

    #[tokio::test]
    async fn test_free_fn_check_tool_health() {
        let runner = MockCommandRunner::new(vec![(
            0,
            "git version 2.39.2\n".to_string(),
            String::new(),
            0,
        )]);
        let pm = ProcessManager::with_runner(Duration::from_secs(10), Box::new(runner));

        let result = check_tool_health(&pm, Path::new("/tmp")).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_process_manager_is_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<ProcessManager>();
    }

    // ── Version parsing unit tests ─────────────────────────────────────────

    #[test]
    fn test_parse_git_version_standard() {
        assert_eq!(parse_git_version("git version 2.39.2"), Some((2, 39)));
        assert_eq!(parse_git_version("git version 2.20.0"), Some((2, 20)));
        assert_eq!(parse_git_version("git version 3.0.0"), Some((3, 0)));
    }

    #[test]
    fn test_parse_git_version_windows_suffix() {
        // Windows git appends ".windows.N"
        assert_eq!(
            parse_git_version("git version 2.39.2.windows.1"),
            Some((2, 39))
        );
    }

    #[test]
    fn test_parse_git_version_with_trailing_newline() {
        assert_eq!(parse_git_version("git version 2.39.2\n"), Some((2, 39)));
    }

    #[test]
    fn test_parse_git_version_invalid() {
        assert_eq!(parse_git_version("not git output"), None);
        assert_eq!(parse_git_version(""), None);
    }

    #[test]
    fn test_is_git_version_sufficient() {
        // Exactly 2.20
        assert!(is_git_version_sufficient(2, 20));
        // Above 2.20
        assert!(is_git_version_sufficient(2, 39));
        // Major > 2
        assert!(is_git_version_sufficient(3, 0));
        // Below 2.20
        assert!(!is_git_version_sufficient(2, 19));
        assert!(!is_git_version_sufficient(2, 0));
        assert!(!is_git_version_sufficient(1, 99));
    }

    #[tokio::test]
    async fn test_health_check_version_parsing_mock() {
        // 2.39.2 >= 2.20 → OK
        let runner = MockCommandRunner::new(vec![(
            0,
            "git version 2.39.2\n".to_string(),
            String::new(),
            0,
        )]);
        let pm = ProcessManager::with_runner(Duration::from_secs(10), Box::new(runner));
        assert!(pm.check_tool_health(Path::new("/tmp")).await.is_ok());

        // 2.19.0 < 2.20 → Err
        let runner2 = MockCommandRunner::new(vec![(
            0,
            "git version 2.19.0\n".to_string(),
            String::new(),
            0,
        )]);
        let pm2 = ProcessManager::with_runner(Duration::from_secs(10), Box::new(runner2));
        let err = pm2.check_tool_health(Path::new("/tmp")).await.unwrap_err();
        assert!(err.message.contains("git not found or not functional"));
    }
}
