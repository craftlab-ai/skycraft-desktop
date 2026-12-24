use crate::providers::{build_hidden_command, run_cancellable_cli};
use crate::safety::SafetyGuard;
use anyhow::Result;
use std::path::Path;

/// Calls the user's authenticated Claude Code CLI (`claude -p`) via stdin
/// with `--add-dir` for screenshot inspection, 45s timeout and instant `Alt+Esc` cancellation.
pub async fn invoke(
    binary: &Path,
    prompt: &str,
    image_path: Option<&Path>,
    guard: &SafetyGuard,
) -> Result<String> {
    let mut args = vec![
        "-p".to_string(),
        "--output-format".to_string(),
        "text".to_string(),
        "--allowedTools".to_string(),
        "Read".to_string(),
    ];
    if let Some(img) = image_path
        && let Some(dir) = img.parent()
    {
        args.push("--add-dir".to_string());
        args.push(dir.to_string_lossy().to_string());
    }

    let cmd = build_hidden_command(binary, &args);
    run_cancellable_cli(cmd, prompt, guard, "Claude").await
}
