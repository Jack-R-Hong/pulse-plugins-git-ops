#![forbid(unsafe_code)]

use plugin_git_ops::GitOpsPlugin;

pulse_plugin_sdk::main!(GitOpsPlugin as StepExecutorPlugin);
