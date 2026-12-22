use crate::control::{self, DesktopAction};
use crate::safety::SafetyGuard;
use chrono::Local;
use std::process::Command;

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

/// Ultra-fast local Rust router (< 5ms, zero AI call) for everyday Portuguese voice commands.
/// Returns `Some(spoken_reply)` if handled immediately, or `None` to fall through to AI.
pub fn try_execute_instant(goal: &str, guard: &SafetyGuard) -> Option<String> {
    let lower = goal.trim().to_lowercase();

    // 0. Standalone cancel / stop words (< 1ms, zero AI call)
    let cancel_words = [
        "para",
        "pare",
        "parar",
        "cancela",
        "cancelar",
        "esquece",
        "deixa pra lá",
        "deixa pra la",
        "nada não",
        "nada nao",
    ];
    let stripped = lower.trim_matches(|c: char| !c.is_alphanumeric() && !c.is_whitespace());
    if cancel_words.contains(&stripped) {
        return Some("Tudo bem.".into());
    }

    // 1. Time & Date
    if lower.contains("que horas") || lower.contains("que hora") || lower == "horas" {
        let now = Local::now();
        return Some(format!("Agora são {}.", now.format("%H:%M")));
    }
    if lower.contains("que dia é hoje") || lower.contains("data de hoje") {
        let now = Local::now();
        return Some(format!("Hoje é {}.", now.format("%d/%m/%Y")));
    }

    // 2. Quick app launcher (only if user clearly asked to open/launch)
    let wants_open = lower.starts_with("abre ")
        || lower.starts_with("abra ")
        || lower.starts_with("abrir ")
        || lower.contains("abre o ")
        || lower.contains("abra o ")
        || lower.contains("abre a ")
        || lower.contains("abra a ");

    // If the user also wants to type/search inside the app, let the AI handle the multi-step sequence!
    let has_followup = lower.contains(" e ")
        || lower.contains("escrev")
        || lower.contains("digit")
        || lower.contains("pesquis")
        || lower.contains("busc");

    if wants_open && !has_followup {
        if lower.contains("bloco de notas") || lower.contains("notepad") {
            launch_windows("notepad");
            return Some("Abrindo o Bloco de Notas.".into());
        }
        if lower.contains("calculadora") || lower.contains("calc") {
            launch_windows("calc");
            return Some("Abrindo a Calculadora.".into());
        }
        if lower.contains("chrome") {
            launch_windows("chrome");
            return Some("Abrindo o Chrome.".into());
        }
        if lower.contains("edge") {
            launch_windows("msedge");
            return Some("Abrindo o Edge.".into());
        }
        if lower.contains("explorador") || lower.contains("arquivos") {
            launch_windows("explorer");
            return Some("Abrindo o Explorador de Arquivos.".into());
        }
        if lower.contains("terminal") || lower.contains("powershell") {
            launch_windows("wt");
            return Some("Abrindo o Terminal.".into());
        }
        if lower.contains("configurações") || lower.contains("configuracoes") {
            launch_windows("ms-settings:");
            return Some("Abrindo as Configurações.".into());
        }
        if lower.contains("youtube") {
            launch_windows("https://www.youtube.com");
            return Some("Abrindo o YouTube.".into());
        }
        if lower.contains("whatsapp") {
            launch_windows("https://web.whatsapp.com");
            return Some("Abrindo o WhatsApp.".into());
        }
    }

    // 3. Instant OS hotkeys
    if lower.contains("minimiza tudo") || lower.contains("área de trabalho") || lower.contains("area de trabalho") {
        let _ = control::execute_action(
            &DesktopAction::Hotkey {
                keys: vec!["win".into(), "d".into()],
            },
            guard,
            None,
            None,
        );
        return Some("Mostrando a área de trabalho.".into());
    }
    if lower == "copia" || lower == "copiar" || lower == "copia isso" {
        let _ = control::execute_action(
            &DesktopAction::Hotkey {
                keys: vec!["ctrl".into(), "c".into()],
            },
            guard,
            None,
            None,
        );
        return Some("Copiado.".into());
    }
    if lower == "cola" || lower == "colar" || lower == "cola isso" {
        let _ = control::execute_action(
            &DesktopAction::Hotkey {
                keys: vec!["ctrl".into(), "v".into()],
            },
            guard,
            None,
            None,
        );
        return Some("Colado.".into());
    }
    if lower == "desfaz" || lower == "desfazer" {
        let _ = control::execute_action(
            &DesktopAction::Hotkey {
                keys: vec!["ctrl".into(), "z".into()],
            },
            guard,
            None,
            None,
        );
        return Some("Desfeito.".into());
    }

    // 4. Instant media / volume keys
    if lower.contains("pausa a música")
        || lower.contains("pausa a musica")
        || lower.contains("toca a música")
        || lower.contains("toca a musica")
        || lower == "pausa"
        || lower == "play"
    {
        let _ = control::execute_action(
            &DesktopAction::Hotkey {
                keys: vec!["media_play_pause".into()],
            },
            guard,
            None,
            None,
        );
        return Some("Ok.".into());
    }
    if lower.contains("próxima música") || lower.contains("proxima musica") {
        let _ = control::execute_action(
            &DesktopAction::Hotkey {
                keys: vec!["media_next".into()],
            },
            guard,
            None,
            None,
        );
        return Some("Próxima faixa.".into());
    }
    if lower.contains("aumenta o volume") || lower.contains("aumentar volume") {
        for _ in 0..4 {
            let _ = control::execute_action(
                &DesktopAction::Hotkey {
                    keys: vec!["volume_up".into()],
                },
                guard,
                None,
                None,
            );
        }
        return Some("Volume aumentado.".into());
    }
    if lower.contains("abaixa o volume") || lower.contains("diminui o volume") {
        for _ in 0..4 {
            let _ = control::execute_action(
                &DesktopAction::Hotkey {
                    keys: vec!["volume_down".into()],
                },
                guard,
                None,
                None,
            );
        }
        return Some("Volume diminuído.".into());
    }
    if lower.contains("muta") || lower.contains("silencia o pc") || lower == "mudo" {
        let _ = control::execute_action(
            &DesktopAction::Hotkey {
                keys: vec!["volume_mute".into()],
            },
            guard,
            None,
            None,
        );
        return Some("Áudio alternado.".into());
    }

    None
}

fn launch_windows(target: &str) {
    let mut cmd = Command::new("cmd");
    cmd.args(["/C", "start", "", target]);
    #[cfg(target_os = "windows")]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let _ = cmd.spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_cancel_words_instantly() {
        let guard = SafetyGuard::default();
        for phrase in ["para", "Cancela!", "esquece.", "deixa pra lá"] {
            assert_eq!(
                try_execute_instant(phrase, &guard).as_deref(),
                Some("Tudo bem."),
                "falha em: {phrase}"
            );
        }
    }

    #[test]
    fn handles_time_and_date() {
        let guard = SafetyGuard::default();
        assert!(
            try_execute_instant("que horas são agora?", &guard)
                .unwrap_or_default()
                .starts_with("Agora são ")
        );
        assert!(
            try_execute_instant("que dia é hoje", &guard)
                .unwrap_or_default()
                .starts_with("Hoje é ")
        );
    }

    #[test]
    fn delegates_multistep_and_general_questions_to_ai() {
        let guard = SafetyGuard::default();
        assert!(try_execute_instant("abre o bloco de notas e escreve oi", &guard).is_none());
        assert!(try_execute_instant("pesquise passagem para o Rio", &guard).is_none());
    }
}
