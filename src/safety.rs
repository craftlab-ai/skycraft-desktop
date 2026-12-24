use crate::control::DesktopAction;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use tokio::sync::Notify;

/// Shared safety guard with instant kill-switch, per-run monotonic cancellation,
/// privacy window filtering, and risky-action detection.
#[derive(Clone, Debug)]
pub struct SafetyGuard {
    killed: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
    run_generation: Option<u64>,
    notify: Arc<Notify>,
    blocked_window_keywords: Vec<String>,
}

impl Default for SafetyGuard {
    fn default() -> Self {
        Self {
            killed: Arc::new(AtomicBool::new(false)),
            generation: Arc::new(AtomicU64::new(0)),
            run_generation: None,
            notify: Arc::new(Notify::new()),
            blocked_window_keywords: vec![
                "1password".into(),
                "bitwarden".into(),
                "keepass".into(),
                "lastpass".into(),
                "dashlane".into(),
                "internet banking".into(),
                "nubank".into(),
                "itau".into(),
                "bradesco".into(),
                "santander".into(),
                "banco do brasil".into(),
                "caixa economica".into(),
                "mercado pago".into(),
                "btg pactual".into(),
            ],
        }
    }
}

impl SafetyGuard {
    pub fn trigger_kill(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.killed.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    #[cfg(test)]
    pub fn reset(&self) {
        self.killed.store(false, Ordering::SeqCst);
    }

    /// Starts a new isolated execution generation. Any previously forked `SafetyGuard`
    /// from an older run remains permanently killed even after `killed` is cleared for the new run.
    pub fn start_new_run(&self) -> Self {
        let next_gen = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.killed.store(false, Ordering::SeqCst);
        self.notify.notify_waiters();
        Self {
            killed: self.killed.clone(),
            generation: self.generation.clone(),
            run_generation: Some(next_gen),
            notify: self.notify.clone(),
            blocked_window_keywords: self.blocked_window_keywords.clone(),
        }
    }

    pub fn is_killed(&self) -> bool {
        if self.killed.load(Ordering::SeqCst) {
            return true;
        }
        if let Some(expected) = self.run_generation {
            return self.generation.load(Ordering::SeqCst) != expected;
        }
        false
    }

    /// Resolves immediately as soon as `is_killed()` becomes true (zero polling latency).
    pub async fn cancelled(&self) {
        loop {
            let notified = self.notify.notified();
            if self.is_killed() {
                return;
            }
            notified.await;
        }
    }

    pub fn is_sensitive_window(&self, title: &str) -> bool {
        let normalized = normalize_pt(title);
        self.blocked_window_keywords
            .iter()
            .any(|kw| normalized.contains(kw))
    }

    /// Detects potentially destructive OS actions that require explicit user confirmation.
    pub fn detect_risky_action(&self, action: &DesktopAction) -> Option<String> {
        match action {
            DesktopAction::Hotkey { keys } => {
                let lower: Vec<String> = keys.iter().map(|k| k.trim().to_lowercase()).collect();
                let has_alt = lower.iter().any(|k| k == "alt");
                let has_ctrl = lower.iter().any(|k| k == "ctrl" || k == "control");
                let has_shift = lower.iter().any(|k| k == "shift");
                let has_delete = lower.iter().any(|k| k == "delete" || k == "del");

                if has_alt && lower.iter().any(|k| k == "f4") {
                    return Some("Fechar a janela ativa (Alt+F4)".into());
                }
                if has_ctrl && lower.iter().any(|k| k == "f4") {
                    return Some("Fechar aba/documento (Ctrl+F4)".into());
                }
                if has_shift && has_delete {
                    return Some("Excluir permanentemente (Shift+Delete)".into());
                }
                if has_ctrl && has_delete {
                    return Some("Excluir texto/item (Ctrl+Delete)".into());
                }
                if has_ctrl && lower.iter().any(|k| k == "w") {
                    return Some("Fechar aba/janela (Ctrl+W)".into());
                }
                if has_ctrl && lower.iter().any(|k| k == "q") {
                    return Some("Encerrar aplicativo (Ctrl+Q)".into());
                }
                if has_delete {
                    return Some("Pressionar tecla Delete".into());
                }
                None
            }
            DesktopAction::TypeText { text, .. } => detect_destructive_text(text),
            DesktopAction::UiType { name, text } => detect_destructive_text(text)
                .map(|msg| format!("{msg} no campo \"{name}\"")),
            DesktopAction::BrowserType { id, text, .. } => detect_destructive_text(text)
                .map(|msg| format!("{msg} no campo CDP [{id}]")),
            DesktopAction::UiClick { name } => {
                let l = normalize_pt(name);
                let risky_buttons = [
                    "excluir",
                    "apagar",
                    "deletar",
                    "delete",
                    "remover",
                    "enviar",
                    "send",
                    "pagar",
                    "comprar",
                    "finalizar compra",
                    "formatar",
                    "desligar",
                    "reiniciar",
                ];
                if risky_buttons.iter().any(|kw| l.contains(kw)) {
                    return Some(format!("Clicar no botão sensível \"{name}\""));
                }
                None
            }
            _ => None,
        }
    }
}

fn detect_destructive_text(text: &str) -> Option<String> {
    let l = normalize_pt(text);
    let patterns = [
        "rm -rf",
        "rm -fr",
        "rm -r ",
        "remove-item",
        "rmdir /s",
        "rd /s",
        "del /f",
        "del /s",
        "del /q",
        "erase ",
        "format ",
        "format-volume",
        "diskpart",
        "shutdown",
        "stop-computer",
        "restart-computer",
        "taskkill /f",
        "reg delete",
        "invoke-expression",
        "iex ",
    ];
    if patterns.iter().any(|p| l.contains(p)) {
        return Some(format!("Digitar comando destrutivo: {text}"));
    }
    None
}

/// Lowercases and strips common Portuguese diacritics so e.g. `"Itaú"` matches `"itau"`.
fn normalize_pt(input: &str) -> String {
    input
        .to_lowercase()
        .chars()
        .map(|c| match c {
            'á' | 'à' | 'â' | 'ã' | 'ä' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
            'ú' | 'ù' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            other => other,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kill_switch_toggles_cleanly() {
        let guard = SafetyGuard::default();
        assert!(!guard.is_killed());
        guard.trigger_kill();
        assert!(guard.is_killed());
        guard.reset();
        assert!(!guard.is_killed());
    }

    #[test]
    fn forked_run_guard_stays_killed_after_new_run_starts() {
        let root = SafetyGuard::default();
        let run1 = root.start_new_run();
        assert!(!run1.is_killed());

        root.trigger_kill();
        assert!(run1.is_killed());

        let run2 = root.start_new_run();
        assert!(!run2.is_killed());
        // Old run MUST remain permanently killed even though run2 reset the global flag
        assert!(run1.is_killed());

        root.trigger_kill();
        assert!(run2.is_killed());
    }

    #[test]
    fn detects_sensitive_windows() {
        let guard = SafetyGuard::default();
        assert!(guard.is_sensitive_window("1Password - Cofre Pessoal"));
        assert!(guard.is_sensitive_window("Nubank - Internet Banking"));
        assert!(guard.is_sensitive_window("Itau Empresas"));
        assert!(guard.is_sensitive_window("Itaú - Google Chrome"));
        assert!(guard.is_sensitive_window("Caixa Econômica Federal"));
        assert!(!guard.is_sensitive_window("Bloco de Notas - notas.txt"));
    }

    #[test]
    fn detects_risky_actions_and_allows_safe_ones() {
        let guard = SafetyGuard::default();
        assert!(
            guard
                .detect_risky_action(&DesktopAction::Hotkey {
                    keys: vec!["alt".into(), "f4".into()],
                })
                .is_some()
        );
        assert!(
            guard
                .detect_risky_action(&DesktopAction::Hotkey {
                    keys: vec!["ctrl".into(), "w".into()],
                })
                .is_some()
        );
        assert!(
            guard
                .detect_risky_action(&DesktopAction::Hotkey {
                    keys: vec!["ctrl".into(), "delete".into()],
                })
                .is_some()
        );
        assert!(
            guard
                .detect_risky_action(&DesktopAction::Hotkey {
                    keys: vec!["ctrl".into(), "q".into()],
                })
                .is_some()
        );
        assert!(
            guard
                .detect_risky_action(&DesktopAction::TypeText {
                    text: "Remove-Item -Recurse C:\\dados".into(),
                    press_enter: Some(true),
                })
                .is_some()
        );
        assert!(
            guard
                .detect_risky_action(&DesktopAction::TypeText {
                    text: "rmdir /s /q C:\\temp".into(),
                    press_enter: Some(true),
                })
                .is_some()
        );
        assert!(
            guard
                .detect_risky_action(&DesktopAction::UiType {
                    name: "Terminal".into(),
                    text: "rm -fr /tmp/test".into(),
                })
                .is_some()
        );
        assert!(
            guard
                .detect_risky_action(&DesktopAction::UiClick {
                    name: "Finalizar compra".into(),
                })
                .is_some()
        );
        assert!(
            guard
                .detect_risky_action(&DesktopAction::Hotkey {
                    keys: vec!["ctrl".into(), "c".into()],
                })
                .is_none()
        );
        assert!(
            guard
                .detect_risky_action(&DesktopAction::UiClick {
                    name: "Arquivo".into(),
                })
                .is_none()
        );
        assert!(
            guard
                .detect_risky_action(&DesktopAction::UiType {
                    name: "Pesquisar".into(),
                    text: "receita de bolo".into(),
                })
                .is_none()
        );
    }
}
