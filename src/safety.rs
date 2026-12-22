use crate::control::DesktopAction;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

/// Shared safety guard with instant kill-switch, privacy window filtering,
/// and risky-action detection (inspired by Freefall safety confirmations).
#[derive(Clone, Debug)]
pub struct SafetyGuard {
    killed: Arc<AtomicBool>,
    blocked_window_keywords: Vec<String>,
}

impl Default for SafetyGuard {
    fn default() -> Self {
        Self {
            killed: Arc::new(AtomicBool::new(false)),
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
            ],
        }
    }
}

impl SafetyGuard {
    pub fn trigger_kill(&self) {
        self.killed.store(true, Ordering::SeqCst);
    }

    pub fn reset(&self) {
        self.killed.store(false, Ordering::SeqCst);
    }

    pub fn is_killed(&self) -> bool {
        self.killed.load(Ordering::SeqCst)
    }

    pub fn is_sensitive_window(&self, title: &str) -> bool {
        let lower = title.to_lowercase();
        self.blocked_window_keywords
            .iter()
            .any(|kw| lower.contains(kw))
    }

    /// Detects potentially destructive OS actions that require explicit user confirmation.
    pub fn detect_risky_action(&self, action: &DesktopAction) -> Option<String> {
        match action {
            DesktopAction::Hotkey { keys } => {
                let lower: Vec<String> = keys.iter().map(|k| k.trim().to_lowercase()).collect();
                let has_alt = lower.iter().any(|k| k == "alt");
                let has_ctrl = lower.iter().any(|k| k == "ctrl" || k == "control");
                let has_shift = lower.iter().any(|k| k == "shift");

                if has_alt && lower.iter().any(|k| k == "f4") {
                    return Some("Fechar a janela ativa (Alt+F4)".into());
                }
                if has_shift && lower.iter().any(|k| k == "delete" || k == "del") {
                    return Some("Excluir permanentemente (Shift+Delete)".into());
                }
                if has_ctrl && lower.iter().any(|k| k == "w") {
                    return Some("Fechar aba/janela (Ctrl+W)".into());
                }
                if lower.len() == 1 && (lower[0] == "delete" || lower[0] == "del") {
                    return Some("Pressionar tecla Delete".into());
                }
                None
            }
            DesktopAction::TypeText { text, .. } => {
                let l = text.to_lowercase();
                if l.contains("rm -rf")
                    || l.contains("remove-item")
                    || l.contains("format ")
                    || l.contains("del /f")
                {
                    return Some(format!("Digitar comando destrutivo: {text}"));
                }
                None
            }
            DesktopAction::UiClick { name } => {
                let l = name.to_lowercase();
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
    fn detects_sensitive_windows() {
        let guard = SafetyGuard::default();
        assert!(guard.is_sensitive_window("1Password - Cofre Pessoal"));
        assert!(guard.is_sensitive_window("Nubank - Internet Banking"));
        assert!(guard.is_sensitive_window("Itau Empresas"));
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
                .detect_risky_action(&DesktopAction::TypeText {
                    text: "Remove-Item -Recurse C:\\dados".into(),
                    press_enter: Some(true),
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
    }
}
