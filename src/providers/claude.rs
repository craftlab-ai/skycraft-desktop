use crate::providers::{build_hidden_command, run_cancellable_cli};
use crate::safety::SafetyGuard;
use anyhow::Result;
use std::path::Path;

/// Calls the user's authenticated Claude Code CLI (`claude -p`) via stdin
/// with 45s timeout and instant `Alt+Esc` cancellation.
pub async fn invoke(
    binary: &Path,
    prompt: &str,
    _image_path: Option<&Path>,
    guard: &SafetyGuard,
) -> Result<String> {
    let args = vec![
        "-p".to_string(),
        "--output-format".to_string(),
        "text".to_string(),
        "--allowedTools".to_string(),
        "Read".to_string(),
    ];

    let cmd = build_hidden_command(binary, &args);
    run_cancellable_cli(cmd, prompt, guard, "Claude").await
}
