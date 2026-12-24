use crate::providers::{build_hidden_command, run_cancellable_cli};
use crate::safety::SafetyGuard;
use anyhow::Result;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static CODEX_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Calls the user's authenticated OpenAI Codex CLI (`codex exec`) with native `-i <image>`
/// attachment (when `image_path` is provided and exists), unique per-call `-o <file>` with
/// RAII cleanup, 45s timeout, and instant cancellation.
pub async fn invoke(
    binary: &Path,
    prompt: &str,
    image_path: Option<&Path>,
    guard: &SafetyGuard,
) -> Result<String> {
    let seq = CODEX_SEQ.fetch_add(1, Ordering::Relaxed);
    let out_file = std::env::temp_dir().join(format!(
        "skycraft_codex_out_{}_{}.txt",
        std::process::id(),
        seq
    ));
    let _cleanup = TempFileGuard(out_file.clone());
    let _ = std::fs::remove_file(&out_file);

    let mut args = vec![
        "exec".to_string(),
        "--skip-git-repo-check".to_string(),
        "-s".to_string(),
        "read-only".to_string(),
    ];
    if let Some(img) = image_path
        && img.exists()
    {
        args.push("-i".to_string());
        args.push(img.to_string_lossy().to_string());
    }
    args.extend([
        "-o".to_string(),
        out_file.to_string_lossy().to_string(),
        "-".to_string(),
    ]);

    let cmd = build_hidden_command(binary, &args);
    let stdout = run_cancellable_cli(cmd, prompt, guard, "Codex").await?;

    if let Ok(content) = std::fs::read_to_string(&out_file)
        && !content.trim().is_empty()
    {
        return Ok(content);
    }

    Ok(stdout)
}
