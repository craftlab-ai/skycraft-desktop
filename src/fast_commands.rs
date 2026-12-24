use crate::app_index::{self, LaunchOutcome};
use crate::control::{self, DesktopAction};
use crate::safety::SafetyGuard;
use crate::win_hooks;
use chrono::Local;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const REPEAT_TTL_SECS: u64 = 15;

#[derive(Debug, Clone, PartialEq, Eq)]
enum RepeatableAction {
    Hotkey {
        keys: Vec<String>,
        repeat: usize,
        ok_msg: String,
        browser_only: bool,
    },
    Scroll {
        delta: i32,
        ok_msg: String,
    },
}

#[derive(Debug, Clone)]
struct LastInstantAction {
    action: RepeatableAction,
    recorded_at: Instant,
}

static LAST_INSTANT: OnceLock<Mutex<Option<LastInstantAction>>> = OnceLock::new();

fn last_instant_lock() -> &'static Mutex<Option<LastInstantAction>> {
    LAST_INSTANT.get_or_init(|| Mutex::new(None))
}

fn record_repeatable(action: RepeatableAction) {
    let mut slot = last_instant_lock().lock().unwrap_or_else(|e| e.into_inner());
    *slot = Some(LastInstantAction {
        action,
        recorded_at: Instant::now(),
    });
}

fn get_recent_repeatable(now: Instant) -> Option<RepeatableAction> {
    let slot = last_instant_lock().lock().unwrap_or_else(|e| e.into_inner());
    let entry = slot.as_ref()?;
    if now.duration_since(entry.recorded_at) <= Duration::from_secs(REPEAT_TTL_SECS) {
        Some(entry.action.clone())
    } else {
        None
    }
}

/// Returns true only when `process_name` belongs to a desktop web browser.
/// Guards `BROWSER_ONLY` shortcuts (`Ctrl+T`, `Ctrl+R`, `Alt+Left`, `Ctrl+L`) so they never
/// fire accidentally inside Excel, VS Code, or terminal windows.
pub fn is_browser_process(process_name: &str) -> bool {
    let lower = process_name.trim().to_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
    matches!(
        stem,
        "chrome" | "msedge" | "firefox" | "brave" | "opera" | "vivaldi" | "arc" | "chromium"
    )
}

/// Resolves `BROWSER_ONLY` commands when a browser is actively focused.
/// Returns `Some((keys, reply))` if matched AND active process is a browser.
fn resolve_browser_only_command(
    norm: &str,
    active_process: Option<&str>,
) -> Option<(&'static [&'static str], &'static str)> {
    let cmd: (&'static [&'static str], &'static str) =
        if norm == "nova aba" || norm == "abre uma nova aba" || norm == "abrir nova aba" {
            (&["ctrl", "t"], "Nova aba aberta.")
        } else if norm == "recarrega"
            || norm == "recarregar"
            || norm == "recarrega a pagina"
            || norm == "atualiza a pagina"
            || norm == "atualizar pagina"
        {
            (&["ctrl", "r"], "Página recarregada.")
        } else if norm == "volta pagina"
            || norm == "voltar pagina"
            || norm == "pagina anterior"
            || norm == "volta a pagina"
        {
            (&["alt", "left"], "Voltando página.")
        } else if norm == "avanca pagina"
            || norm == "avancar pagina"
            || norm == "proxima pagina"
        {
            (&["alt", "right"], "Avançando página.")
        } else if norm == "barra de endereco"
            || norm == "vai pro endereco"
            || norm == "foca na url"
        {
            (&["ctrl", "l"], "Barra de endereço focada.")
        } else {
            return None;
        };

    let proc_name = active_process?;
    if !is_browser_process(proc_name) {
        return None;
    }
    Some(cmd)
}

/// Ultra-fast local Rust router (< 5ms, zero AI call) for everyday Portuguese voice commands,
/// backed by dynamic Windows app indexing, fuzzy phonetic matching, frecency ranking, and window focus.
/// Returns `Some(spoken_reply)` if handled immediately, or `None` to fall through to AI.
pub fn try_execute_instant(goal: &str, guard: &SafetyGuard) -> Option<String> {
    let lower = goal.trim().to_lowercase();
    let norm = app_index::normalize_pt(goal);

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

    // 1.5. Refresh local app index on voice demand
    if is_refresh_apps_command(&norm) {
        app_index::refresh_async();
        let count = app_index::indexed_app_count();
        return Some(format!(
            "Atualizando a lista de aplicativos do notebook. Atualmente tenho {count} registrados."
        ));
    }

    // 1.6. Voice-trained personal alias ("chama o Visual Studio Code de código")
    if let Some((app_query, alias)) = parse_alias_command(&norm) {
        return match app_index::add_user_alias(&alias, &app_query) {
            Ok((saved_alias, display_name)) => Some(format!(
                "Combinado! Quando você falar {saved_alias}, eu abro {display_name}."
            )),
            Err(e) => Some(format!("Não consegui salvar o apelido: {e}")),
        };
    }

    // 2. Dynamic app launcher & window switcher (zero AI call when single-step)
    if !has_multistep_followup(&norm) {
        // 2a. Explicit focus/switch window intent ("vai pro spotify", "muda pro chrome", "foca no discord")
        if let Some(target_query) = parse_focus_intent(&norm) {
            if let Ok(title) = app_index::focus_window_by_query(&target_query, guard) {
                return Some(format!("Trazendo {title} para frente."));
            }
            if let Ok(outcome) = app_index::launch_or_focus_app(&target_query, guard, false) {
                return Some(format_launch_outcome(outcome));
            }
        }

        // 2b. Explicit open/launch intent ("abre o discord", "inicia o power bi", "abre um novo bloco de notas")
        if let Some((app_query, force_new)) = parse_open_intent(&norm)
            && let Ok(outcome) = app_index::launch_or_focus_app(&app_query, guard, force_new)
        {
            return Some(format_launch_outcome(outcome));
        }
    }

    // 3. Instant OS hotkeys
    if lower.contains("minimiza tudo")
        || lower.contains("área de trabalho")
        || lower.contains("area de trabalho")
    {
        return Some(run_instant_hotkey(
            &["win", "d"],
            1,
            guard,
            "Mostrando a área de trabalho.",
        ));
    }
    if lower == "copia" || lower == "copiar" || lower == "copia isso" {
        return Some(run_instant_hotkey(&["ctrl", "c"], 1, guard, "Copiado."));
    }
    if lower == "cola" || lower == "colar" || lower == "cola isso" {
        return Some(run_instant_hotkey(&["ctrl", "v"], 1, guard, "Colado."));
    }
    if lower == "desfaz" || lower == "desfazer" {
        return Some(run_instant_hotkey(&["ctrl", "z"], 1, guard, "Desfeito."));
    }

    // 3.5. Contextual repeat ("de novo", "repete", "desce mais", "sobe mais") within 15s TTL
    if (norm == "de novo"
        || norm == "repete"
        || norm == "repetir"
        || norm == "faz de novo"
        || norm == "mais um pouco")
        && let Some(prev) = get_recent_repeatable(Instant::now())
    {
        return execute_repeatable(&prev, guard, win_hooks::foreground_process_name().as_deref());
    }

    if norm == "desce mais" || norm == "rola mais pra baixo" || norm == "desce a tela" || norm == "rola pra baixo" {
        let delta = if norm.contains("mais") { -6 } else { -5 };
        let act = RepeatableAction::Scroll {
            delta,
            ok_msg: "Rolando para baixo.".into(),
        };
        record_repeatable(act.clone());
        return execute_repeatable(&act, guard, None);
    }
    if norm == "sobe mais" || norm == "rola mais pra cima" || norm == "sobe a tela" || norm == "rola pra cima" {
        let delta = if norm.contains("mais") { 6 } else { 5 };
        let act = RepeatableAction::Scroll {
            delta,
            ok_msg: "Rolando para cima.".into(),
        };
        record_repeatable(act.clone());
        return execute_repeatable(&act, guard, None);
    }

    // 3.6. BROWSER_ONLY instant shortcuts (only fire when Chrome/Edge/Firefox/etc. is focused)
    let active_proc = win_hooks::foreground_process_name();
    if let Some((keys, reply)) = resolve_browser_only_command(&norm, active_proc.as_deref()) {
        let act = RepeatableAction::Hotkey {
            keys: keys.iter().map(|k| (*k).to_string()).collect(),
            repeat: 1,
            ok_msg: reply.to_string(),
            browser_only: true,
        };
        record_repeatable(act.clone());
        return execute_repeatable(&act, guard, active_proc.as_deref());
    }

    // 4. Instant media / volume keys
    if lower.contains("pausa a música")
        || lower.contains("pausa a musica")
        || lower.contains("toca a música")
        || lower.contains("toca a musica")
        || lower == "pausa"
        || lower == "play"
    {
        return Some(run_instant_hotkey(
            &["media_play_pause"],
            1,
            guard,
            "Ok.",
        ));
    }
    if lower.contains("próxima música") || lower.contains("proxima musica") {
        let act = RepeatableAction::Hotkey {
            keys: vec!["media_next".into()],
            repeat: 1,
            ok_msg: "Próxima faixa.".into(),
            browser_only: false,
        };
        record_repeatable(act);
        return Some(run_instant_hotkey(
            &["media_next"],
            1,
            guard,
            "Próxima faixa.",
        ));
    }
    if lower.contains("aumenta o volume") || lower.contains("aumentar volume") {
        let act = RepeatableAction::Hotkey {
            keys: vec!["volume_up".into()],
            repeat: 4,
            ok_msg: "Volume aumentado.".into(),
            browser_only: false,
        };
        record_repeatable(act);
        return Some(run_instant_hotkey(
            &["volume_up"],
            4,
            guard,
            "Volume aumentado.",
        ));
    }
    if lower.contains("abaixa o volume") || lower.contains("diminui o volume") {
        let act = RepeatableAction::Hotkey {
            keys: vec!["volume_down".into()],
            repeat: 4,
            ok_msg: "Volume diminuído.".into(),
            browser_only: false,
        };
        record_repeatable(act);
        return Some(run_instant_hotkey(
            &["volume_down"],
            4,
            guard,
            "Volume diminuído.",
        ));
    }
    if has_word(&lower, "muta")
        || has_word(&lower, "mutar")
        || lower.contains("silencia o pc")
        || lower == "mudo"
    {
        return Some(run_instant_hotkey(
            &["volume_mute"],
            1,
            guard,
            "Áudio alternado.",
        ));
    }

    None
}

/// Speculative Fast-Path pre-launcher for compound multi-step commands
/// (e.g. `"abre o Spotify e coloca rock"` or `"abre o Excel e soma a coluna"`).
/// Opens or focuses the native app immediately before Step 1's screenshot, cutting 1–2 LLM turns.
pub fn try_prelaunch_compound(goal: &str, guard: &SafetyGuard) -> Option<String> {
    let norm = app_index::normalize_pt(goal);
    if !has_multistep_followup(&norm) {
        return None;
    }

    let (app_query, force_new) = extract_compound_app_query(&norm)?;
    let matched = app_index::find_best_match(&app_query, 0.80)?;
    if matched.target.is_web_url() {
        return None;
    }

    match app_index::launch_or_focus_app(&app_query, guard, force_new) {
        Ok(LaunchOutcome::Focused {
            display_name,
            window_title,
        }) => Some(format!(
            "Aplicativo \"{display_name}\" já foi focado automaticamente ({window_title})."
        )),
        Ok(LaunchOutcome::Launched { display_name }) => Some(format!(
            "Aplicativo \"{display_name}\" já foi aberto automaticamente via Fast-Path."
        )),
        Err(_) => None,
    }
}

fn format_launch_outcome(outcome: LaunchOutcome) -> String {
    match outcome {
        LaunchOutcome::Focused { display_name, .. } => {
            format!("Trazendo {display_name} para frente.")
        }
        LaunchOutcome::Launched { display_name } => format!("Abrindo {display_name}."),
    }
}

fn is_refresh_apps_command(norm: &str) -> bool {
    let triggers = [
        "atualiza lista de apps",
        "atualizar lista de apps",
        "atualiza os apps",
        "atualizar os apps",
        "atualiza os aplicativos",
        "atualizar os aplicativos",
        "recarrega os apps",
        "recarregar os apps",
        "recarrega os aplicativos",
        "reindexa os apps",
        "escanear aplicativos",
    ];
    triggers.iter().any(|t| norm.contains(t))
}

fn has_multistep_followup(norm: &str) -> bool {
    norm.contains(" e ")
        || norm.contains("escrev")
        || norm.contains("digit")
        || norm.contains("pesquis")
        || norm.contains("busc")
        || norm.contains("mand")
        || norm.contains("envi")
        || norm.contains("coloc")
        || norm.contains("toc")
        || norm.contains("cria")
        || norm.contains("soma")
}

/// Parses `"chama o <app> de <apelido>"` / `"apelida o <app> de <apelido>"`.
fn parse_alias_command(norm: &str) -> Option<(String, String)> {
    let prefixes = [
        "chama o ",
        "chama a ",
        "chame o ",
        "chame a ",
        "apelida o ",
        "apelida a ",
        "apelide o ",
        "apelide a ",
    ];
    for p in prefixes {
        if let Some(rest) = norm.strip_prefix(p)
            && let Some((app_part, alias_part)) = rest.rsplit_once(" de ")
        {
            let app = app_index::strip_leading_articles(app_part).trim();
            let alias = app_index::strip_leading_articles(alias_part).trim();
            if app.len() >= 2 && alias.len() >= 2 && alias.split_whitespace().count() <= 3 {
                return Some((app.to_string(), alias.to_string()));
            }
        }
    }
    None
}

fn parse_focus_intent(norm: &str) -> Option<String> {
    let prefixes = [
        "vai pro ",
        "vai pra ",
        "vai para o ",
        "vai para a ",
        "vai para ",
        "muda pro ",
        "muda pra ",
        "muda para o ",
        "muda para a ",
        "alterna pro ",
        "alterna pra ",
        "foca no ",
        "foca na ",
        "focar no ",
        "focar na ",
        "traz o ",
        "traz a ",
        "mostra o ",
        "mostra a ",
    ];
    for p in prefixes {
        if let Some(rest) = norm.strip_prefix(p) {
            let cleaned = app_index::strip_leading_articles(rest);
            if cleaned.len() >= 2 && cleaned.split_whitespace().count() <= 5 {
                return Some(cleaned.to_string());
            }
        }
    }
    None
}

fn parse_open_intent(norm: &str) -> Option<(String, bool)> {
    let cues = [
        "abre ",
        "abra ",
        "abrir ",
        "inicia ",
        "inicie ",
        "iniciar ",
        "executa ",
        "execute ",
        "executar ",
        "roda ",
        "rodar ",
        "lanca ",
        "lancar ",
    ];

    for cue in cues {
        let rest_opt = norm.strip_prefix(cue).or_else(|| {
            let spaced = format!(" {cue}");
            norm.find(&spaced).map(|idx| &norm[idx + spaced.len()..])
        });
        if let Some(rest) = rest_opt {
            let rest = rest.trim();
            let force_new = rest.starts_with("um novo ")
                || rest.starts_with("uma nova ")
                || rest.starts_with("novo ")
                || rest.starts_with("nova ")
                || rest.starts_with("outro ")
                || rest.starts_with("outra ");
            let cleaned = app_index::strip_leading_articles(
                rest.strip_prefix("outro ")
                    .or_else(|| rest.strip_prefix("outra "))
                    .unwrap_or(rest),
            );
            if cleaned.len() >= 2 && cleaned.split_whitespace().count() <= 5 {
                return Some((cleaned.to_string(), force_new));
            }
        }
    }
    None
}

fn extract_compound_app_query(norm: &str) -> Option<(String, bool)> {
    let head = app_index::cut_before_followup(norm);
    parse_open_intent(head).or_else(|| parse_focus_intent(head).map(|q| (q, false)))
}

fn has_word(text: &str, target: &str) -> bool {
    text.split(|c: char| !c.is_alphanumeric())
        .any(|w| w == target)
}

fn execute_repeatable(
    act: &RepeatableAction,
    guard: &SafetyGuard,
    active_process: Option<&str>,
) -> Option<String> {
    match act {
        RepeatableAction::Hotkey {
            keys,
            repeat,
            ok_msg,
            browser_only,
        } => {
            if *browser_only {
                let proc_name = active_process?;
                if !is_browser_process(proc_name) {
                    return None;
                }
            }
            let key_refs: Vec<&str> = keys.iter().map(String::as_str).collect();
            Some(run_instant_hotkey(&key_refs, *repeat, guard, ok_msg))
        }
        RepeatableAction::Scroll { delta, ok_msg } => {
            match control::execute_action(&DesktopAction::Scroll { delta: *delta }, guard, None, None)
            {
                Ok(_) => Some(ok_msg.clone()),
                Err(e) => Some(format!("Não consegui rolar: {e}")),
            }
        }
    }
}

fn run_instant_hotkey(keys: &[&str], repeat: usize, guard: &SafetyGuard, ok_msg: &str) -> String {
    let key_vec: Vec<String> = keys.iter().map(|k| (*k).to_string()).collect();
    for _ in 0..repeat {
        if let Err(e) = control::execute_action(
            &DesktopAction::Hotkey {
                keys: key_vec.clone(),
            },
            guard,
            None,
            None,
        ) {
            return format!("Não consegui executar o comando: {e}");
        }
    }
    ok_msg.to_string()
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
        assert!(try_execute_instant("explica o que é mutação genética", &guard).is_none());
    }

    #[test]
    fn parses_open_focus_compound_and_alias_intents() {
        assert_eq!(
            parse_open_intent("abre o discord"),
            Some(("discord".into(), false))
        );
        assert_eq!(
            parse_open_intent("abre um novo bloco de notas"),
            Some(("bloco de notas".into(), true))
        );
        assert_eq!(
            parse_open_intent("por favor abre o visual studio code"),
            Some(("visual studio code".into(), false))
        );
        assert_eq!(
            parse_focus_intent("vai pro spotify"),
            Some("spotify".into())
        );
        assert_eq!(
            parse_focus_intent("foca na janela do excel"),
            Some("janela do excel".into())
        );
        assert_eq!(
            extract_compound_app_query("abre o spotify e coloca rock"),
            Some(("spotify".into(), false))
        );
        assert_eq!(
            parse_alias_command("chama o visual studio code de codigo"),
            Some(("visual studio code".into(), "codigo".into()))
        );
    }

    #[test]
    fn browser_only_guard_blocks_non_browsers_and_allows_browsers() {
        assert!(is_browser_process("chrome.exe"));
        assert!(is_browser_process("MSEdge.exe"));
        assert!(is_browser_process("firefox.exe"));
        assert!(!is_browser_process("Code.exe"));
        assert!(!is_browser_process("EXCEL.EXE"));

        assert!(resolve_browser_only_command("nova aba", Some("chrome.exe")).is_some());
        assert!(resolve_browser_only_command("recarrega a pagina", Some("msedge.exe")).is_some());
        // Must NEVER fire Ctrl+T / Ctrl+R inside VS Code or Excel
        assert!(resolve_browser_only_command("nova aba", Some("Code.exe")).is_none());
        assert!(resolve_browser_only_command("recarrega a pagina", Some("EXCEL.EXE")).is_none());
        assert!(resolve_browser_only_command("nova aba", None).is_none());
    }

    #[test]
    fn repeatable_action_respects_15s_ttl() {
        let act = RepeatableAction::Scroll {
            delta: -5,
            ok_msg: "Rolando para baixo.".into(),
        };
        record_repeatable(act.clone());
        let now = Instant::now();
        assert_eq!(get_recent_repeatable(now), Some(act));
        // After 16s TTL, repeat memory expires cleanly
        assert_eq!(
            get_recent_repeatable(now + Duration::from_secs(REPEAT_TTL_SECS + 1)),
            None
        );
    }
}
