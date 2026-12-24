use crate::safety::SafetyGuard;
use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{
    OnceLock, RwLock,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

#[cfg(target_os = "windows")]
use windows_sys::Win32::Foundation::{
    BOOL, CloseHandle, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, HWND, LPARAM,
};
#[cfg(target_os = "windows")]
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, REG_EXPAND_SZ, REG_SZ, RegCloseKey,
    RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW,
};
#[cfg(target_os = "windows")]
use windows_sys::Win32::System::Threading::{
    AttachThreadInput, GetCurrentThreadId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
#[cfg(target_os = "windows")]
use windows_sys::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, BringWindowToTop, EnumWindows, GetForegroundWindow,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow, SwitchToThisWindow,
};

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum AppLaunchTarget {
    /// Shortcut (`.lnk`/`.url`) or executable path on disk.
    Path(String),
    /// Windows Store / UWP `AppUserModelID` (launched via `explorer.exe shell:AppsFolder\<id>`).
    Aumid(String),
    /// Built-in OS command or URI (`notepad`, `calc`, `ms-settings:`, `https://...`).
    Command(String),
}

impl AppLaunchTarget {
    pub fn is_web_url(&self) -> bool {
        match self {
            AppLaunchTarget::Command(cmd) => {
                cmd.starts_with("http://") || cmd.starts_with("https://")
            }
            AppLaunchTarget::Path(p) => p.to_lowercase().ends_with(".url"),
            AppLaunchTarget::Aumid(_) => false,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum AppSource {
    Builtin,
    Desktop,
    RegistryAppPaths,
    StartMenu,
    UwpAppsFolder,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppEntry {
    pub id: String,
    pub display_name: String,
    pub target: AppLaunchTarget,
    #[serde(default)]
    pub process_hints: Vec<String>,
    #[serde(default)]
    pub aliases: Vec<String>,
    pub source: AppSource,
    #[serde(default)]
    pub launch_count: u32,
    #[serde(default)]
    pub last_launched_unix: i64,
}

#[derive(Debug, Clone)]
pub struct AppMatch {
    pub id: String,
    pub display_name: String,
    pub score: f32,
    pub target: AppLaunchTarget,
    pub process_hints: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct OpenWindow {
    pub hwnd: isize,
    pub title: String,
    pub process_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchOutcome {
    Focused {
        display_name: String,
        window_title: String,
    },
    Launched {
        display_name: String,
    },
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PersistedIndex {
    apps: Vec<AppEntry>,
}

struct AppIndexStore {
    apps: Vec<AppEntry>,
    user_aliases: HashMap<String, String>,
}

static APP_INDEX: OnceLock<RwLock<AppIndexStore>> = OnceLock::new();
static SCAN_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

fn store() -> &'static RwLock<AppIndexStore> {
    APP_INDEX.get_or_init(|| {
        let mut apps = load_cached_apps().unwrap_or_default();
        if apps.is_empty() {
            apps = builtin_apps();
        } else {
            merge_entries(&mut apps, builtin_apps());
        }
        let user_aliases = load_user_aliases();
        RwLock::new(AppIndexStore { apps, user_aliases })
    })
}

/// Initializes the local cache immediately and launches a non-blocking background discovery scan
/// across Start Menu shortcuts, Desktop shortcuts, Registry App Paths, and Windows Store / UWP apps.
pub fn init_background() {
    let _ = store();
    refresh_async();
}

/// Triggers a non-blocking background rescan of all installed Windows apps, preserving frecency stats.
pub fn refresh_async() {
    if SCAN_IN_PROGRESS
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }

    std::thread::spawn(|| {
        let discovered = discover_all_apps();
        let user_aliases = load_user_aliases();

        let snapshot_to_save = {
            let mut guard = store().write().unwrap_or_else(|e| e.into_inner());
            let mut prev_stats: HashMap<String, (u32, i64)> = HashMap::new();
            for existing in &guard.apps {
                if existing.launch_count > 0 {
                    prev_stats.insert(
                        existing.id.clone(),
                        (existing.launch_count, existing.last_launched_unix),
                    );
                }
            }

            let mut merged = builtin_apps();
            merge_entries(&mut merged, discovered);

            for app in &mut merged {
                if let Some((count, last_ts)) = prev_stats.get(&app.id) {
                    app.launch_count = *count;
                    app.last_launched_unix = *last_ts;
                }
            }

            guard.apps = merged;
            guard.user_aliases = user_aliases;
            guard.apps.clone()
        };

        let _ = save_cached_apps(&snapshot_to_save);
        SCAN_IN_PROGRESS.store(false, Ordering::SeqCst);
    });
}

pub fn indexed_app_count() -> usize {
    store()
        .read()
        .map(|s| s.apps.len())
        .unwrap_or(0)
}

/// Persists a user-defined spoken alias (e.g. `"zap"` -> `"WhatsApp"`) into
/// `%LOCALAPPDATA%\skycraft\aliases.json` and immediately updates the in-memory index.
pub fn add_user_alias(alias: &str, app_query: &str) -> Result<(String, String)> {
    let clean_alias = normalize_pt(alias);
    if clean_alias.len() < 2 {
        return Err(anyhow!("Apelido muito curto para registrar."));
    }

    let matched = find_best_match(app_query, 0.68).ok_or_else(|| {
        anyhow!("Não encontrei o aplicativo \"{app_query}\" na lista instalada.")
    })?;

    let mut aliases_to_save = {
        let mut guard = store().write().unwrap_or_else(|e| e.into_inner());
        guard
            .user_aliases
            .insert(clean_alias.clone(), matched.display_name.clone());
        guard.user_aliases.clone()
    };
    aliases_to_save.insert(clean_alias.clone(), matched.display_name.clone());
    save_user_aliases(&aliases_to_save)?;

    Ok((clean_alias, matched.display_name))
}

/// Finds the highest-scoring installed app for a spoken Portuguese/English query using
/// phonetic expansion, fuzzy string similarity (Jaro-Winkler + Damerau-Levenshtein), and frecency.
pub fn find_best_match(query: &str, min_score: f32) -> Option<AppMatch> {
    let guard = store().read().ok()?;
    find_best_match_in(&guard.apps, &guard.user_aliases, query, min_score)
}

fn find_best_match_in(
    apps: &[AppEntry],
    user_aliases: &HashMap<String, String>,
    query: &str,
    min_score: f32,
) -> Option<AppMatch> {
    let norm_query = normalize_pt(query);
    if norm_query.len() < 2 {
        return None;
    }

    // Check explicit user-defined alias table first
    let expanded_query = if let Some(target_name) = user_aliases.get(&norm_query) {
        normalize_pt(target_name)
    } else {
        phonetic_expand(&norm_query)
    };

    let now = now_unix();
    let mut best: Option<AppMatch> = None;

    for app in apps {
        let base_score = score_entry(&norm_query, &expanded_query, app);
        if base_score < min_score {
            continue;
        }

        // Frecency boost breaks ties in favor of the user's real everyday apps
        let frecency = frecency_boost(app.launch_count, app.last_launched_unix, now);
        // Prefer native installed desktop/UWP apps over web URL fallbacks when scores tie
        let native_bonus = if app.target.is_web_url() { 0.0 } else { 0.035 };
        let total = base_score + frecency + native_bonus;

        let replace = best
            .as_ref()
            .map(|curr| total > curr.score)
            .unwrap_or(true);
        if replace {
            best = Some(AppMatch {
                id: app.id.clone(),
                display_name: app.display_name.clone(),
                score: total,
                target: app.target.clone(),
                process_hints: app.process_hints.clone(),
            });
        }
    }

    best
}

/// Returns up to `limit` relevant app names for injecting compact context into the LLM prompt.
pub fn suggest_top_apps(goal: &str, limit: usize) -> Vec<String> {
    if limit == 0 {
        return Vec::new();
    }
    let Ok(guard) = store().read() else {
        return Vec::new();
    };

    let norm_goal = normalize_pt(goal);
    let now = now_unix();
    let mut scored: Vec<(f32, &AppEntry)> = Vec::new();

    for app in &guard.apps {
        let mut best_token_score = 0.0_f32;
        let app_norm = normalize_pt(&app.display_name);
        if app_norm.len() >= 3 && contains_word_phrase(&norm_goal, &app_norm) {
            best_token_score = 1.0;
        }
        for alias in &app.aliases {
            let a = normalize_pt(alias);
            if a.len() >= 3 && contains_word_phrase(&norm_goal, &a) {
                best_token_score = best_token_score.max(0.95);
            }
        }
        let frec = frecency_boost(app.launch_count, app.last_launched_unix, now);
        let rank = best_token_score + frec;
        if best_token_score >= 0.8 || app.launch_count > 0 {
            scored.push((rank, app));
        }
    }

    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (_, app) in scored {
        if seen.insert(app.id.clone()) {
            out.push(app.display_name.clone());
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}

/// Checks whether a natural Portuguese command explicitly targets a locally installed native app
/// (or an already open non-sensitive window) with an action intent — avoiding false positives on
/// general web searches or conversational questions.
pub fn mentions_local_app_with_intent(goal: &str, guard: &SafetyGuard) -> bool {
    let norm = normalize_pt(goal);
    if norm.len() < 4 {
        return false;
    }

    // Pure informational questions should stay on Antigravity / chat unless explicit UI verb
    let pure_question_starts = [
        "o que e ",
        "o que sao ",
        "como funciona ",
        "quem e ",
        "explica ",
        "explique ",
        "qual e ",
        "qual a diferenca ",
    ];
    if pure_question_starts.iter().any(|p| norm.starts_with(p)) {
        return false;
    }

    let Some(candidate) = extract_app_candidate_from_sentence(&norm) else {
        return false;
    };

    // Ignore generic non-app nouns that often follow "no/na/abre" in web tasks
    const GENERIC_WEB_WORDS: &[&str] = &[
        "site",
        "link",
        "pagina",
        "google",
        "internet",
        "web",
        "navegador",
        "browser",
        "email",
        "e mail",
        "mapa",
        "video",
        "musica",
        "foto",
        "imagem",
        "pdf",
        "arquivo",
        "documento",
        "pasta",
        "computador",
        "notebook",
        "pc",
        "tela",
        "sistema",
        "brasil",
        "rio",
        "sao paulo",
        "youtube",
    ];
    if GENERIC_WEB_WORDS.contains(&candidate.as_str()) {
        return false;
    }

    // 1. Check currently open non-sensitive windows first
    if find_matching_open_window(&candidate, guard).is_some() {
        return true;
    }

    // 2. Check installed native apps (exclude pure web URL entries so Antigravity browser handles web)
    if let Some(m) = find_best_match(&candidate, 0.84)
        && !m.target.is_web_url()
    {
        return true;
    }

    false
}

/// Launches or focuses an installed app by natural spoken query, updating its frecency score.
pub fn launch_or_focus_app(
    query: &str,
    guard: &SafetyGuard,
    force_new_instance: bool,
) -> Result<LaunchOutcome> {
    let matched = find_best_match(query, 0.72).ok_or_else(|| {
        anyhow!("Não encontrei o aplicativo \"{query}\" instalado neste notebook.")
    })?;

    if guard.is_sensitive_window(&matched.display_name) {
        return Err(anyhow!(
            "Privacidade: acesso automático bloqueado para aplicativo sensível (\"{}\").",
            matched.display_name
        ));
    }

    // Focus existing window instead of spawning duplicates (unless user asked for a new window
    // or it's a web URL where the user wants a new tab/page).
    if !force_new_instance
        && !matched.target.is_web_url()
        && let Some(win) = find_open_window_for_entry(&matched, guard)
        && focus_hwnd(win.hwnd)
    {
        record_launch(&matched.id);
        return Ok(LaunchOutcome::Focused {
            display_name: matched.display_name,
            window_title: win.title,
        });
    }

    spawn_launch_target(&matched.target)?;
    record_launch(&matched.id);

    Ok(LaunchOutcome::Launched {
        display_name: matched.display_name,
    })
}

/// Focuses an already-open non-sensitive window matching title or process name.
pub fn focus_window_by_query(query: &str, guard: &SafetyGuard) -> Result<String> {
    let win = find_matching_open_window(query, guard).ok_or_else(|| {
        anyhow!("Nenhuma janela aberta corresponde a \"{query}\".")
    })?;

    if guard.is_sensitive_window(&win.title) {
        return Err(anyhow!(
            "Privacidade: foco bloqueado para janela sensível (\"{}\").",
            win.title
        ));
    }

    if !focus_hwnd(win.hwnd) {
        return Err(anyhow!(
            "Não consegui trazer a janela \"{}\" para frente.",
            win.title
        ));
    }

    // Also reward frecency if this window corresponds to an indexed app
    if let Some(m) = find_best_match(query, 0.78) {
        record_launch(&m.id);
    }

    Ok(win.title)
}

/// Lists all visible top-level non-Skycraft, non-sensitive Windows windows with their process names.
pub fn list_open_windows(guard: &SafetyGuard) -> Vec<OpenWindow> {
    #[cfg(target_os = "windows")]
    {
        let mut raw = enumerate_visible_windows();
        raw.retain(|w| !guard.is_sensitive_window(&w.title));
        raw
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = guard;
        Vec::new()
    }
}

fn find_open_window_for_entry(entry: &AppMatch, guard: &SafetyGuard) -> Option<OpenWindow> {
    let windows = list_open_windows(guard);
    let entry_norm = normalize_pt(&entry.display_name);
    let hints: Vec<String> = entry
        .process_hints
        .iter()
        .map(|h| normalize_pt(h))
        .filter(|h| h.len() >= 2)
        .collect();

    let mut best: Option<(f32, OpenWindow)> = None;
    for w in windows {
        let proc_norm = normalize_pt(&w.process_name);
        let title_norm = normalize_pt(&w.title);

        let mut score = 0.0_f32;
        for hint in &hints {
            if proc_norm == *hint {
                score = score.max(1.0);
            } else if hint.len() >= 4 && title_norm.contains(hint.as_str()) {
                score = score.max(0.90);
            }
        }
        if entry_norm.len() >= 3 && title_norm.contains(entry_norm.as_str()) {
            score = score.max(0.88);
        }

        if score >= 0.85 {
            let replace = best.as_ref().map(|(s, _)| score > *s).unwrap_or(true);
            if replace {
                best = Some((score, w));
            }
        }
    }
    best.map(|(_, w)| w)
}

fn find_matching_open_window(query: &str, guard: &SafetyGuard) -> Option<OpenWindow> {
    let norm = normalize_pt(query);
    if norm.len() < 2 {
        return None;
    }
    let expanded = phonetic_expand(&norm);
    let windows = list_open_windows(guard);

    let mut best: Option<(f32, OpenWindow)> = None;
    for w in windows {
        let proc_norm = normalize_pt(&w.process_name);
        let title_norm = normalize_pt(&w.title);

        let mut s = similarity_score(&norm, &proc_norm)
            .max(similarity_score(&expanded, &proc_norm))
            .max(similarity_score(&norm, &title_norm))
            .max(similarity_score(&expanded, &title_norm));

        if expanded.len() >= 3 && contains_word_phrase(&title_norm, &expanded) {
            s = s.max(0.92);
        }
        if expanded.len() >= 3 && proc_norm == expanded {
            s = 1.0;
        }

        if s >= 0.82 {
            let replace = best.as_ref().map(|(b, _)| s > *b).unwrap_or(true);
            if replace {
                best = Some((s, w));
            }
        }
    }
    best.map(|(_, w)| w)
}

fn record_launch(app_id: &str) {
    let now = now_unix();
    let snapshot = {
        let mut guard = store().write().unwrap_or_else(|e| e.into_inner());
        let mut updated = false;
        for app in &mut guard.apps {
            if app.id == app_id {
                app.launch_count = app.launch_count.saturating_add(1);
                app.last_launched_unix = now;
                updated = true;
                break;
            }
        }
        if updated {
            Some(guard.apps.clone())
        } else {
            None
        }
    };

    if let Some(apps) = snapshot {
        std::thread::spawn(move || {
            let _ = save_cached_apps(&apps);
        });
    }
}

/// Opens an `http://` or `https://` URL visibly in the user's default Windows browser.
pub fn open_url_in_browser(url: &str) -> Result<()> {
    let trimmed = url.trim();
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
        return Err(anyhow!("URL inválida para abrir no navegador: {trimmed}"));
    }
    spawn_launch_target(&AppLaunchTarget::Command(trimmed.to_string()))
}

fn spawn_launch_target(target: &AppLaunchTarget) -> Result<()> {
    match target {
        AppLaunchTarget::Aumid(aumid) => {
            let mut cmd = Command::new("explorer.exe");
            cmd.arg(format!("shell:AppsFolder\\{aumid}"));
            #[cfg(target_os = "windows")]
            cmd.creation_flags(CREATE_NO_WINDOW);
            cmd.spawn()
                .with_context(|| format!("Falha ao abrir app UWP ({aumid})"))?;
            Ok(())
        }
        AppLaunchTarget::Path(path) => {
            let lower = path.to_lowercase();
            let p = Path::new(path);
            if lower.ends_with(".exe") && p.is_file() {
                let mut cmd = Command::new(path);
                if let Some(parent) = p.parent() {
                    cmd.current_dir(parent);
                }
                cmd.spawn()
                    .with_context(|| format!("Falha ao abrir executável ({path})"))?;
            } else {
                // Using explorer.exe avoids cmd.exe metacharacter parsing (e.g. `&` in `.lnk` names)
                let mut cmd = Command::new("explorer.exe");
                cmd.arg(path);
                #[cfg(target_os = "windows")]
                cmd.creation_flags(CREATE_NO_WINDOW);
                cmd.spawn()
                    .with_context(|| format!("Falha ao abrir atalho ({path})"))?;
            }
            Ok(())
        }
        AppLaunchTarget::Command(raw) => {
            let mut cmd = if raw.contains("://") || raw.ends_with(':') {
                let mut c = Command::new("explorer.exe");
                c.arg(raw);
                c
            } else {
                let mut c = Command::new("cmd");
                c.args(["/C", "start", "", raw]);
                c
            };
            #[cfg(target_os = "windows")]
            cmd.creation_flags(CREATE_NO_WINDOW);
            cmd.spawn()
                .with_context(|| format!("Falha ao executar comando ({raw})"))?;
            Ok(())
        }
    }
}

#[cfg(target_os = "windows")]
fn focus_hwnd(raw_hwnd: isize) -> bool {
    let hwnd = raw_hwnd as HWND;
    if hwnd.is_null() {
        return false;
    }
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        } else {
            ShowWindow(hwnd, SW_SHOW);
        }

        if GetForegroundWindow() == hwnd {
            return true;
        }

        // Fast path: try direct activation first
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let _ = BringWindowToTop(hwnd);
        if SetForegroundWindow(hwnd) != 0 && GetForegroundWindow() == hwnd {
            return true;
        }

        // Bypass Windows Foreground Lock when Skycraft does not currently hold foreground focus:
        // temporarily attach our thread's input queue to the current foreground & target threads.
        let fg = GetForegroundWindow();
        let cur_tid = GetCurrentThreadId();
        let fg_tid = if !fg.is_null() {
            GetWindowThreadProcessId(fg, std::ptr::null_mut())
        } else {
            0
        };
        let target_tid = GetWindowThreadProcessId(hwnd, std::ptr::null_mut());

        let attached_fg = fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, 1) != 0;
        let attached_target = target_tid != 0
            && target_tid != cur_tid
            && target_tid != fg_tid
            && AttachThreadInput(cur_tid, target_tid, 1) != 0;

        let _ = BringWindowToTop(hwnd);
        let ok = SetForegroundWindow(hwnd) != 0;

        if attached_target {
            AttachThreadInput(cur_tid, target_tid, 0);
        }
        if attached_fg {
            AttachThreadInput(cur_tid, fg_tid, 0);
        }

        if ok && GetForegroundWindow() == hwnd {
            return true;
        }

        // Final Win32 fallback: SwitchToThisWindow reliably restores & foregrounds background apps
        SwitchToThisWindow(hwnd, 1);
        std::thread::sleep(Duration::from_millis(40));
        GetForegroundWindow() == hwnd || ok
    }
}

#[cfg(not(target_os = "windows"))]
fn focus_hwnd(_raw_hwnd: isize) -> bool {
    false
}

#[cfg(target_os = "windows")]
fn enumerate_visible_windows() -> Vec<OpenWindow> {
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        unsafe {
            if IsWindowVisible(hwnd) == 0 {
                return 1;
            }
            let len = GetWindowTextLengthW(hwnd);
            if len <= 0 {
                return 1;
            }
            let mut buf = vec![0u16; (len as usize) + 1];
            let copied = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
            if copied <= 0 {
                return 1;
            }
            let title = String::from_utf16_lossy(&buf[..copied as usize])
                .trim()
                .to_string();
            if title.is_empty()
                || title.eq_ignore_ascii_case("Skycraft")
                || title.eq_ignore_ascii_case("Program Manager")
                || title.eq_ignore_ascii_case("Windows Input Experience")
            {
                return 1;
            }

            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            let process_name = query_process_stem(pid).unwrap_or_default();

            let out = &mut *(lparam as *mut Vec<OpenWindow>);
            out.push(OpenWindow {
                hwnd: hwnd as isize,
                title,
                process_name,
            });
            1
        }
    }

    let mut windows: Vec<OpenWindow> = Vec::new();
    unsafe {
        EnumWindows(Some(enum_proc), (&mut windows as *mut Vec<OpenWindow>) as LPARAM);
    }
    windows
}

#[cfg(target_os = "windows")]
fn query_process_stem(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let mut buf = vec![0u16; 512];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut size);
        CloseHandle(handle);
        if ok == 0 || size == 0 {
            return None;
        }
        let full = String::from_utf16_lossy(&buf[..size as usize]);
        Path::new(&full)
            .file_stem()
            .and_then(|s| s.to_str())
            .map(|s| s.to_lowercase())
    }
}

// ============================================================================
// Discovery: Start Menu (.lnk), Desktop (.lnk/.url), Registry App Paths, UWP
// ============================================================================

fn discover_all_apps() -> Vec<AppEntry> {
    let mut entries = Vec::new();
    entries.extend(scan_start_menu_shortcuts());
    entries.extend(scan_desktop_shortcuts());
    #[cfg(target_os = "windows")]
    {
        entries.extend(scan_registry_app_paths());
        entries.extend(scan_uwp_start_apps());
    }
    entries
}

fn scan_start_menu_shortcuts() -> Vec<AppEntry> {
    let mut dirs = Vec::new();
    if let Ok(pd) = std::env::var("ProgramData") {
        dirs.push(
            PathBuf::from(pd)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
        );
    }
    if let Ok(ad) = std::env::var("APPDATA") {
        dirs.push(
            PathBuf::from(ad)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
        );
    }

    let mut out = Vec::new();
    for dir in dirs {
        collect_shortcuts_recursive(&dir, 0, 5, AppSource::StartMenu, &mut out);
    }
    out
}

fn scan_desktop_shortcuts() -> Vec<AppEntry> {
    let mut dirs = Vec::new();
    if let Ok(up) = std::env::var("USERPROFILE") {
        let base = PathBuf::from(&up);
        dirs.push(base.join("Desktop"));
        dirs.push(base.join("OneDrive").join("Desktop"));
        dirs.push(base.join("OneDrive").join("Área de Trabalho"));
    }
    if let Ok(pub_dir) = std::env::var("PUBLIC") {
        dirs.push(PathBuf::from(pub_dir).join("Desktop"));
    }

    let mut out = Vec::new();
    for dir in dirs {
        collect_shortcuts_recursive(&dir, 0, 1, AppSource::Desktop, &mut out);
    }
    out
}

fn collect_shortcuts_recursive(
    dir: &Path,
    depth: usize,
    max_depth: usize,
    source: AppSource,
    out: &mut Vec<AppEntry>,
) {
    if depth > max_depth || !dir.is_dir() {
        return;
    }
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };
    for entry in read_dir.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_shortcuts_recursive(&path, depth + 1, max_depth, source, out);
            continue;
        }
        let ext = path
            .extension()
            .and_then(OsStr::to_str)
            .unwrap_or("")
            .to_lowercase();
        if ext != "lnk" && ext != "url" {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(OsStr::to_str) else {
            continue;
        };
        let display_name = clean_display_name(stem);
        if display_name.is_empty() || is_noise_shortcut(&display_name) {
            continue;
        }

        let id = normalize_pt(&display_name);
        if id.len() < 2 {
            continue;
        }
        let mut hints = default_hints_for_name(&id);
        hints.push(id.clone());
        let aliases = default_aliases_for_name(&id);

        out.push(AppEntry {
            id,
            display_name,
            target: AppLaunchTarget::Path(path.to_string_lossy().to_string()),
            process_hints: dedup_strings(hints),
            aliases: dedup_strings(aliases),
            source,
            launch_count: 0,
            last_launched_unix: 0,
        });
    }
}

#[cfg(target_os = "windows")]
fn scan_registry_app_paths() -> Vec<AppEntry> {
    let mut out = Vec::new();
    let subkey = r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths";
    for root in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        scan_registry_app_paths_root(root, subkey, &mut out);
    }
    out
}

#[cfg(target_os = "windows")]
fn scan_registry_app_paths_root(root: HKEY, subkey: &str, out: &mut Vec<AppEntry>) {
    let subkey_w = to_wide_null(subkey);
    let mut parent_key: HKEY = std::ptr::null_mut();
    let status = unsafe { RegOpenKeyExW(root, subkey_w.as_ptr(), 0, KEY_READ, &mut parent_key) };
    if status != ERROR_SUCCESS {
        return;
    }

    let mut index: u32 = 0;
    loop {
        let mut name_buf = [0u16; 260];
        let mut name_len = name_buf.len() as u32;
        let enum_status = unsafe {
            RegEnumKeyExW(
                parent_key,
                index,
                name_buf.as_mut_ptr(),
                &mut name_len,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        index += 1;
        if enum_status == ERROR_NO_MORE_ITEMS {
            break;
        }
        if enum_status != ERROR_SUCCESS {
            continue;
        }

        let exe_key = String::from_utf16_lossy(&name_buf[..name_len as usize]);
        let exe_stem = Path::new(&exe_key)
            .file_stem()
            .and_then(OsStr::to_str)
            .unwrap_or(&exe_key)
            .to_lowercase();
        if exe_stem.len() < 2 || is_noise_shortcut(&exe_stem) {
            continue;
        }

        let child_w = to_wide_null(&exe_key);
        let mut child_key: HKEY = std::ptr::null_mut();
        if unsafe { RegOpenKeyExW(parent_key, child_w.as_ptr(), 0, KEY_READ, &mut child_key) }
            != ERROR_SUCCESS
        {
            continue;
        }

        let default_path = read_reg_default_string(child_key);
        unsafe {
            RegCloseKey(child_key);
        }

        let Some(raw_path) = default_path else {
            continue;
        };
        let cleaned_path = raw_path.trim().trim_matches('"').to_string();
        if cleaned_path.is_empty() {
            continue;
        }

        let (display_name, mut aliases) = friendly_name_for_exe(&exe_stem);
        let id = normalize_pt(&display_name);
        aliases.push(exe_stem.clone());
        aliases.extend(default_aliases_for_name(&id));

        let mut hints = default_hints_for_name(&id);
        hints.push(exe_stem);

        out.push(AppEntry {
            id,
            display_name,
            target: AppLaunchTarget::Path(cleaned_path),
            process_hints: dedup_strings(hints),
            aliases: dedup_strings(aliases),
            source: AppSource::RegistryAppPaths,
            launch_count: 0,
            last_launched_unix: 0,
        });
    }

    unsafe {
        RegCloseKey(parent_key);
    }
}

#[cfg(target_os = "windows")]
fn read_reg_default_string(key: HKEY) -> Option<String> {
    let mut val_type: u32 = 0;
    let mut buf = vec![0u16; 520];
    let mut bytes_len = (buf.len() * 2) as u32;
    let status = unsafe {
        RegQueryValueExW(
            key,
            std::ptr::null(),
            std::ptr::null_mut(),
            &mut val_type,
            buf.as_mut_ptr() as *mut u8,
            &mut bytes_len,
        )
    };
    if status != ERROR_SUCCESS || (val_type != REG_SZ && val_type != REG_EXPAND_SZ) {
        return None;
    }
    let u16_len = (bytes_len as usize) / 2;
    let slice = &buf[..u16_len.min(buf.len())];
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    let text = String::from_utf16_lossy(&slice[..end]).trim().to_string();
    if text.is_empty() { None } else { Some(text) }
}

#[cfg(target_os = "windows")]
fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(target_os = "windows")]
#[derive(Deserialize)]
struct StartAppItem {
    #[serde(rename = "Name")]
    name: Option<String>,
    #[serde(rename = "AppID")]
    app_id: Option<String>,
}

/// Discovers Microsoft Store / UWP apps (WhatsApp Desktop, Spotify Store, Xbox, Photos, etc.)
/// via `Get-StartApps` in a hidden PowerShell subprocess with a strict 6-second timeout.
#[cfg(target_os = "windows")]
fn scan_uwp_start_apps() -> Vec<AppEntry> {
    let script = "[Console]::OutputEncoding=[Text.Encoding]::UTF8; Get-StartApps | ConvertTo-Json -Compress";
    let mut cmd = Command::new("powershell");
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);

    let Ok(mut child) = cmd.spawn() else {
        return Vec::new();
    };

    let start = Instant::now();
    let max_wait = Duration::from_secs(6);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if start.elapsed() >= max_wait {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Vec::new();
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => {
                let _ = child.kill();
                return Vec::new();
            }
        }
    }

    let Ok(output) = child.wait_with_output() else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }

    let raw = String::from_utf8_lossy(&output.stdout);
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    let items: Vec<StartAppItem> = if trimmed.starts_with('[') {
        serde_json::from_str(trimmed).unwrap_or_default()
    } else if let Ok(single) = serde_json::from_str::<StartAppItem>(trimmed) {
        vec![single]
    } else {
        Vec::new()
    };

    let mut out = Vec::new();
    for item in items {
        let (Some(raw_name), Some(app_id)) = (item.name, item.app_id) else {
            continue;
        };
        let display_name = clean_display_name(&raw_name);
        if display_name.is_empty() || is_noise_shortcut(&display_name) || app_id.trim().is_empty() {
            continue;
        }
        let id = normalize_pt(&display_name);
        if id.len() < 2 {
            continue;
        }

        let mut hints = default_hints_for_name(&id);
        hints.push(id.clone());
        let aliases = default_aliases_for_name(&id);

        out.push(AppEntry {
            id,
            display_name,
            target: AppLaunchTarget::Aumid(app_id.trim().to_string()),
            process_hints: dedup_strings(hints),
            aliases: dedup_strings(aliases),
            source: AppSource::UwpAppsFolder,
            launch_count: 0,
            last_launched_unix: 0,
        });
    }
    out
}

fn builtin_apps() -> Vec<AppEntry> {
    vec![
        make_builtin(
            "Bloco de Notas",
            "notepad",
            &["notepad"],
            &["bloco de notas", "notepad", "bloco", "notas"],
        ),
        make_builtin(
            "Calculadora",
            "calc",
            &["calculatorapp", "calc"],
            &["calculadora", "calc", "calculator"],
        ),
        make_builtin(
            "Google Chrome",
            "chrome",
            &["chrome"],
            &["chrome", "google chrome", "crome"],
        ),
        make_builtin(
            "Microsoft Edge",
            "msedge",
            &["msedge"],
            &["edge", "microsoft edge", "msedge"],
        ),
        make_builtin(
            "Mozilla Firefox",
            "firefox",
            &["firefox"],
            &["firefox", "mozilla", "mozilla firefox", "raposa"],
        ),
        make_builtin(
            "Explorador de Arquivos",
            "explorer",
            &["explorer"],
            &[
                "explorador",
                "explorador de arquivos",
                "gerenciador de arquivos",
                "meus arquivos",
                "arquivos",
                "pastas",
                "explorer",
                "file explorer",
            ],
        ),
        make_builtin(
            "Terminal",
            "wt",
            &["windowsterminal", "powershell", "pwsh", "cmd"],
            &["terminal", "windows terminal", "powershell", "prompt", "cmd", "wt"],
        ),
        make_builtin(
            "Configurações",
            "ms-settings:",
            &["systemsettings"],
            &["configuracoes", "configuracao", "settings", "ajustes"],
        ),
        make_builtin(
            "Paint",
            "mspaint",
            &["mspaint"],
            &["paint", "mspaint"],
        ),
        make_builtin(
            "Gerenciador de Tarefas",
            "taskmgr",
            &["taskmgr"],
            &["gerenciador de tarefas", "task manager", "taskmgr"],
        ),
        make_builtin(
            "YouTube",
            "https://www.youtube.com",
            &[],
            &["youtube", "you tube", "iutube", "yutube", "utube"],
        ),
        make_builtin(
            "WhatsApp",
            "https://web.whatsapp.com",
            &["whatsapp"],
            &["whatsapp", "whats", "zap", "zapzap", "uatsap"],
        ),
        make_builtin(
            "Google",
            "https://www.google.com",
            &[],
            &["google", "gugol", "gugou", "buscador"],
        ),
        make_builtin(
            "Gmail",
            "https://mail.google.com",
            &[],
            &["gmail", "g mail", "email", "e mail"],
        ),
        make_builtin(
            "Instagram",
            "https://www.instagram.com",
            &[],
            &["instagram", "insta"],
        ),
        make_builtin(
            "LinkedIn",
            "https://www.linkedin.com",
            &[],
            &["linkedin", "linked in"],
        ),
        make_builtin(
            "Netflix",
            "https://www.netflix.com",
            &[],
            &["netflix", "net flix"],
        ),
        make_builtin(
            "Spotify",
            "https://open.spotify.com",
            &["spotify"],
            &["spotify", "spotifai"],
        ),
        make_builtin(
            "ChatGPT",
            "https://chatgpt.com",
            &[],
            &["chatgpt", "chat gpt", "gpt"],
        ),
        make_builtin(
            "GitHub",
            "https://github.com",
            &[],
            &["github", "git hub"],
        ),
        make_builtin(
            "X (Twitter)",
            "https://x.com",
            &[],
            &["twitter", "x"],
        ),
        make_builtin(
            "Mercado Livre",
            "https://www.mercadolivre.com.br",
            &[],
            &["mercado livre", "mercadolivre"],
        ),
        make_builtin(
            "Amazon",
            "https://www.amazon.com.br",
            &[],
            &["amazon"],
        ),
        make_builtin(
            "Google Drive",
            "https://drive.google.com",
            &[],
            &["google drive", "drive"],
        ),
        make_builtin(
            "Google Docs",
            "https://docs.google.com",
            &[],
            &["google docs", "docs"],
        ),
        make_builtin(
            "Google Agenda",
            "https://calendar.google.com",
            &[],
            &["google agenda", "google calendar", "calendar", "agenda"],
        ),
        make_builtin(
            "Canva",
            "https://www.canva.com",
            &[],
            &["canva"],
        ),
    ]
}

fn make_builtin(display: &str, cmd: &str, hints: &[&str], aliases: &[&str]) -> AppEntry {
    AppEntry {
        id: normalize_pt(display),
        display_name: display.to_string(),
        target: AppLaunchTarget::Command(cmd.to_string()),
        process_hints: hints.iter().map(|s| (*s).to_string()).collect(),
        aliases: aliases.iter().map(|s| (*s).to_string()).collect(),
        source: AppSource::Builtin,
        launch_count: 0,
        last_launched_unix: 0,
    }
}

fn merge_entries(base: &mut Vec<AppEntry>, incoming: Vec<AppEntry>) {
    let mut map: HashMap<String, AppEntry> = HashMap::new();
    for entry in base.drain(..) {
        map.insert(entry.id.clone(), entry);
    }

    for entry in incoming {
        if let Some(existing) = map.get_mut(&entry.id) {
            // Merge aliases and process hints from all discovery sources
            for a in entry.aliases {
                if !existing.aliases.iter().any(|x| x == &a) {
                    existing.aliases.push(a);
                }
            }
            for h in entry.process_hints {
                if !existing.process_hints.iter().any(|x| x == &h) {
                    existing.process_hints.push(h);
                }
            }
            // Prefer native installed app (StartMenu / UWP / Registry) over web fallback or lower-priority source
            let existing_is_web = existing.target.is_web_url();
            let incoming_is_web = entry.target.is_web_url();
            if (existing_is_web && !incoming_is_web)
                || (!incoming_is_web && entry.source > existing.source)
            {
                existing.target = entry.target;
                existing.source = entry.source;
                existing.display_name = entry.display_name;
            }
        } else {
            map.insert(entry.id.clone(), entry);
        }
    }

    *base = map.into_values().collect();
    base.sort_by(|a, b| a.id.cmp(&b.id));
}

fn friendly_name_for_exe(exe_stem: &str) -> (String, Vec<String>) {
    match exe_stem {
        "winword" => ("Microsoft Word".into(), vec!["word".into(), "winword".into()]),
        "excel" => (
            "Microsoft Excel".into(),
            vec!["excel".into(), "planilha".into()],
        ),
        "powerpnt" => (
            "Microsoft PowerPoint".into(),
            vec!["powerpoint".into(), "power point".into(), "slides".into()],
        ),
        "outlook" | "olk" => ("Outlook".into(), vec!["outlook".into(), "email".into()]),
        "msaccess" => ("Microsoft Access".into(), vec!["access".into()]),
        "onenote" => ("OneNote".into(), vec!["onenote".into(), "one note".into()]),
        "code" => (
            "Visual Studio Code".into(),
            vec!["vs code".into(), "vscode".into(), "code".into(), "vsc".into()],
        ),
        "devenv" => ("Visual Studio".into(), vec!["visual studio".into()]),
        "chrome" => ("Google Chrome".into(), vec!["chrome".into()]),
        "msedge" => ("Microsoft Edge".into(), vec!["edge".into()]),
        "firefox" => ("Firefox".into(), vec!["firefox".into(), "mozilla".into()]),
        "brave" => ("Brave".into(), vec!["brave".into()]),
        "opera" => ("Opera".into(), vec!["opera".into()]),
        "obs64" | "obs32" => ("OBS Studio".into(), vec!["obs".into(), "obs studio".into()]),
        "spotify" => ("Spotify".into(), vec!["spotify".into()]),
        "discord" => ("Discord".into(), vec!["discord".into()]),
        "telegram" => ("Telegram".into(), vec!["telegram".into()]),
        "slack" => ("Slack".into(), vec!["slack".into()]),
        "steam" => ("Steam".into(), vec!["steam".into()]),
        "vlc" => ("VLC Media Player".into(), vec!["vlc".into()]),
        "pbidesktop" => (
            "Power BI Desktop".into(),
            vec!["power bi".into(), "powerbi".into(), "pbi".into()],
        ),
        other => {
            let mut chars = other.chars();
            let cap = match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => other.to_string(),
            };
            (cap, vec![other.to_string()])
        }
    }
}

fn default_aliases_for_name(norm_id: &str) -> Vec<String> {
    let mut out = Vec::new();
    if norm_id.contains("visual studio code") {
        out.extend(["vs code", "vscode", "code", "vsc", "codigo"].map(str::to_string));
    }
    if norm_id.contains("whatsapp") {
        out.extend(["whats", "zap", "zapzap", "uatsap"].map(str::to_string));
    }
    if norm_id.contains("spotify") {
        out.extend(["espotifai", "spotfy", "musica"].map(str::to_string));
    }
    if norm_id.contains("excel") {
        out.extend(["excel", "planilha", "exel"].map(str::to_string));
    }
    if norm_id.contains("word") && !norm_id.contains("wordpad") {
        out.extend(["word", "uord"].map(str::to_string));
    }
    if norm_id.contains("powerpoint") {
        out.extend(["powerpoint", "power point", "slides"].map(str::to_string));
    }
    if norm_id.contains("power bi") {
        out.extend(["power bi", "powerbi", "pbi"].map(str::to_string));
    }
    if norm_id.contains("chrome") {
        out.extend(["chrome", "crome", "google chrome"].map(str::to_string));
    }
    if norm_id.contains("edge") {
        out.extend(["edge", "msedge"].map(str::to_string));
    }
    if norm_id.contains("obs") {
        out.extend(["obs", "obs studio"].map(str::to_string));
    }
    if norm_id.contains("docker") {
        out.extend(["docker", "docker desktop"].map(str::to_string));
    }
    if norm_id.contains("discord") {
        out.extend(["discord", "discorde"].map(str::to_string));
    }
    if norm_id.contains("notion") {
        out.extend(["notion", "nochan"].map(str::to_string));
    }
    if norm_id.contains("obsidian") {
        out.extend(["obsidian"].map(str::to_string));
    }
    if norm_id.contains("telegram") {
        out.extend(["telegram"].map(str::to_string));
    }
    if norm_id.contains("antigravity") {
        out.extend(["antigravity", "antigravidade", "agy"].map(str::to_string));
    }
    if norm_id.contains("photoshop") {
        out.extend(["photoshop", "ps"].map(str::to_string));
    }
    if norm_id.contains("cursor") {
        out.extend(["cursor"].map(str::to_string));
    }
    out
}

fn default_hints_for_name(norm_id: &str) -> Vec<String> {
    let mut out = Vec::new();
    if norm_id.contains("visual studio code") {
        out.push("code".into());
    } else if norm_id.contains("chrome") {
        out.push("chrome".into());
    } else if norm_id.contains("edge") {
        out.push("msedge".into());
    } else if norm_id.contains("excel") {
        out.push("excel".into());
    } else if norm_id.contains("word") {
        out.push("winword".into());
    } else if norm_id.contains("powerpoint") {
        out.push("powerpnt".into());
    } else if norm_id.contains("power bi") {
        out.push("pbidesktop".into());
    } else if norm_id.contains("obs") {
        out.push("obs64".into());
    } else if norm_id.contains("whatsapp") {
        out.push("whatsapp".into());
    } else if norm_id.contains("spotify") {
        out.push("spotify".into());
    } else if norm_id.contains("discord") {
        out.push("discord".into());
    } else if norm_id.contains("terminal") {
        out.push("windowsterminal".into());
    } else if let Some(first) = norm_id.split_whitespace().next()
        && first.len() >= 3
    {
        out.push(first.to_string());
    }
    out
}

fn clean_display_name(raw: &str) -> String {
    raw.trim()
        .trim_end_matches(" - Shortcut")
        .trim_end_matches(" - Atalho")
        .trim()
        .to_string()
}

fn is_noise_shortcut(name: &str) -> bool {
    let norm = normalize_pt(name);
    let noise_terms = [
        "uninstall",
        "desinstalar",
        "remover",
        "readme",
        "leia me",
        "license",
        "licenca",
        "changelog",
        "release notes",
        "documentation",
        "documentacao",
        "website",
        "web site",
        "help",
        "ajuda",
        "manual",
        "visit ",
        "unins",
        "update ",
        "updater",
        "setup",
        "installer",
        "instalador",
    ];
    noise_terms.iter().any(|t| norm.contains(t))
}

fn dedup_strings(items: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in items {
        let norm = normalize_pt(&item);
        if !norm.is_empty() && seen.insert(norm.clone()) {
            out.push(norm);
        }
    }
    out
}

// ============================================================================
// Persistence (%LOCALAPPDATA%\skycraft\app_index.json & aliases.json)
// ============================================================================

fn app_data_dir() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("APPDATA").map(PathBuf::from))?;
    let dir = base.join("skycraft");
    let _ = fs::create_dir_all(&dir);
    Some(dir)
}

fn index_cache_path() -> Option<PathBuf> {
    Some(app_data_dir()?.join("app_index.json"))
}

fn aliases_file_path() -> Option<PathBuf> {
    Some(app_data_dir()?.join("aliases.json"))
}

fn load_cached_apps() -> Option<Vec<AppEntry>> {
    let path = index_cache_path()?;
    let raw = fs::read_to_string(path).ok()?;
    let parsed: PersistedIndex = serde_json::from_str(&raw).ok()?;
    Some(parsed.apps)
}

fn save_cached_apps(apps: &[AppEntry]) -> Result<()> {
    let Some(path) = index_cache_path() else {
        return Ok(());
    };
    let tmp = path.with_extension("json.tmp");
    let payload = serde_json::to_string_pretty(&PersistedIndex {
        apps: apps.to_vec(),
    })?;
    fs::write(&tmp, payload)?;
    let _ = fs::rename(&tmp, &path).or_else(|_| {
        fs::copy(&tmp, &path)?;
        let _ = fs::remove_file(&tmp);
        Ok::<(), std::io::Error>(())
    });
    Ok(())
}

fn load_user_aliases() -> HashMap<String, String> {
    let Some(path) = aliases_file_path() else {
        return HashMap::new();
    };
    let Ok(raw) = fs::read_to_string(path) else {
        return HashMap::new();
    };
    let parsed: HashMap<String, String> = serde_json::from_str(&raw).unwrap_or_default();
    parsed
        .into_iter()
        .map(|(k, v)| (normalize_pt(&k), v))
        .filter(|(k, v)| !k.is_empty() && !v.trim().is_empty())
        .collect()
}

fn save_user_aliases(aliases: &HashMap<String, String>) -> Result<()> {
    let Some(path) = aliases_file_path() else {
        return Ok(());
    };
    let payload = serde_json::to_string_pretty(aliases)?;
    fs::write(path, payload)?;
    Ok(())
}

// ============================================================================
// PT-BR Phonetic Normalization, Fuzzy Matching & Frecency Scoring
// ============================================================================

pub fn normalize_pt(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_space = true;
    for ch in input.chars() {
        let lower = ch.to_lowercase().next().unwrap_or(ch);
        let mapped = match lower {
            'á' | 'à' | 'â' | 'ã' | 'ä' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
            'ú' | 'ù' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            'ñ' => 'n',
            c if c.is_ascii_alphanumeric() => c,
            _ => ' ',
        };
        if mapped == ' ' {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(mapped);
            prev_space = false;
        }
    }
    out.trim().to_string()
}

/// Maps common Portuguese Whisper ASR phonetic mishearings of English app names to canonical forms.
pub fn phonetic_expand(norm: &str) -> String {
    match norm {
        "espotifai" | "espotify" | "spotfy" | "spotifai" => "spotify".into(),
        "zap" | "zapzap" | "uatsap" | "whatsap" | "watsapp" | "watts" | "whats" => {
            "whatsapp".into()
        }
        "discorde" | "discordi" | "discor" => "discord".into(),
        "vs code" | "vscode" | "ve esse code" | "vesse code" | "vsc" | "vs coude" | "codigo" => {
            "visual studio code".into()
        }
        "equisel" | "ecsel" | "exel" | "planilha" => "excel".into(),
        "uord" | "uordi" | "wordi" => "word".into(),
        "pauerpoint" | "power point" | "pauer point" => "powerpoint".into(),
        "pauer bi" | "power bi" | "powerbi" | "pbi" => "power bi".into(),
        "crome" | "cromi" | "gugou crome" => "chrome".into(),
        "edgi" | "edje" => "edge".into(),
        "obs" | "o b s" | "obesse" | "o be esse" => "obs studio".into(),
        "istim" | "estim" | "istin" => "steam".into(),
        "nouchon" | "nochan" | "noxon" => "notion".into(),
        "obsidiam" => "obsidian".into(),
        "telegra" | "telegran" => "telegram".into(),
        "esleque" | "isleque" | "sleque" => "slack".into(),
        "doquer" | "doker" => "docker".into(),
        "fotoxop" | "foto shop" | "fotoshop" => "photoshop".into(),
        "iutube" | "youtobe" | "yutube" | "you tube" => "youtube".into(),
        "antigravidade" | "anti gravity" => "antigravity".into(),
        "bloco" | "notas" => "bloco de notas".into(),
        "calc" | "calculador" => "calculadora".into(),
        "arquivos" | "explorador" | "gerenciador de arquivos" | "meus arquivos" | "pastas" => {
            "explorador de arquivos".into()
        }
        "prompt" | "powershell" | "cmd" | "console" => "terminal".into(),
        "config" | "ajustes" | "settings" => "configuracoes".into(),
        _ => norm.to_string(),
    }
}

fn score_entry(raw_query: &str, expanded_query: &str, app: &AppEntry) -> f32 {
    let mut best = similarity_score(raw_query, &app.id)
        .max(similarity_score(expanded_query, &app.id));

    for alias in &app.aliases {
        let s = similarity_score(raw_query, alias).max(similarity_score(expanded_query, alias));
        if s > best {
            best = s;
        }
    }
    for hint in &app.process_hints {
        let s = similarity_score(raw_query, hint).max(similarity_score(expanded_query, hint));
        if s > best {
            best = s;
        }
    }
    best
}

/// Pure-Rust multi-signal fuzzy similarity score in `0.0..=1.0` combining exact/prefix/token
/// matching, Jaro-Winkler distance, and normalized Damerau-Levenshtein distance.
pub fn similarity_score(query: &str, candidate: &str) -> f32 {
    let q = normalize_pt(query);
    let c = normalize_pt(candidate);
    if q.is_empty() || c.is_empty() {
        return 0.0;
    }
    if q == c {
        return 1.0;
    }

    let q_len = q.chars().count();
    let c_len = c.chars().count();

    if q_len >= 3 && c.starts_with(&q) {
        let ratio = (q_len as f32 / c_len as f32).clamp(0.0, 1.0);
        return 0.90 + 0.07 * ratio;
    }

    if q_len >= 3 && contains_word_phrase(&c, &q) {
        let ratio = (q_len as f32 / c_len as f32).clamp(0.0, 1.0);
        return 0.85 + 0.08 * ratio;
    }

    // Check individual candidate tokens for strong typo matches (e.g. "spotfy" vs "spotify music")
    let mut token_best = 0.0_f32;
    if !q.contains(' ') {
        for tok in c.split_whitespace() {
            if tok.len() >= 3 {
                let s = fuzzy_pair(&q, tok);
                if s > token_best {
                    token_best = s;
                }
            }
        }
    }

    let full = fuzzy_pair(&q, &c);
    full.max(token_best * 0.95)
}

fn fuzzy_pair(a: &str, b: &str) -> f32 {
    let jw = jaro_winkler(a, b);
    let dl = normalized_damerau_levenshtein(a, b);
    0.55 * jw + 0.45 * dl
}

fn jaro_winkler(a: &str, b: &str) -> f32 {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let la = a_chars.len();
    let lb = b_chars.len();
    if la == 0 || lb == 0 {
        return 0.0;
    }
    if a_chars == b_chars {
        return 1.0;
    }

    let match_dist = (la.max(lb) / 2).saturating_sub(1);
    let mut a_matched = vec![false; la];
    let mut b_matched = vec![false; lb];
    let mut matches = 0usize;

    for i in 0..la {
        let start = i.saturating_sub(match_dist);
        let end = (i + match_dist + 1).min(lb);
        for j in start..end {
            if b_matched[j] || a_chars[i] != b_chars[j] {
                continue;
            }
            a_matched[i] = true;
            b_matched[j] = true;
            matches += 1;
            break;
        }
    }

    if matches == 0 {
        return 0.0;
    }

    let mut transpositions = 0usize;
    let mut k = 0usize;
    for i in 0..la {
        if !a_matched[i] {
            continue;
        }
        while !b_matched[k] {
            k += 1;
        }
        if a_chars[i] != b_chars[k] {
            transpositions += 1;
        }
        k += 1;
    }

    let m = matches as f32;
    let jaro = (m / la as f32 + m / lb as f32 + (m - (transpositions as f32 / 2.0)) / m) / 3.0;

    let prefix = a_chars
        .iter()
        .zip(b_chars.iter())
        .take(4)
        .take_while(|(ca, cb)| ca == cb)
        .count() as f32;

    (jaro + prefix * 0.1 * (1.0 - jaro)).clamp(0.0, 1.0)
}

fn normalized_damerau_levenshtein(a: &str, b: &str) -> f32 {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let la = a_chars.len();
    let lb = b_chars.len();
    let max_len = la.max(lb);
    if max_len == 0 {
        return 1.0;
    }

    let mut d = vec![vec![0usize; lb + 1]; la + 1];
    for (i, row) in d.iter_mut().enumerate().take(la + 1) {
        row[0] = i;
    }
    for (j, cell) in d[0].iter_mut().enumerate().take(lb + 1) {
        *cell = j;
    }

    for i in 1..=la {
        for j in 1..=lb {
            let cost = usize::from(a_chars[i - 1] != b_chars[j - 1]);
            let mut best = (d[i - 1][j] + 1)
                .min(d[i][j - 1] + 1)
                .min(d[i - 1][j - 1] + cost);
            if i > 1
                && j > 1
                && a_chars[i - 1] == b_chars[j - 2]
                && a_chars[i - 2] == b_chars[j - 1]
            {
                best = best.min(d[i - 2][j - 2] + 1);
            }
            d[i][j] = best;
        }
    }

    (1.0 - (d[la][lb] as f32 / max_len as f32)).clamp(0.0, 1.0)
}

fn frecency_boost(launch_count: u32, last_launched_unix: i64, now_unix: i64) -> f32 {
    if launch_count == 0 {
        return 0.0;
    }
    let age_secs = (now_unix - last_launched_unix).max(0) as f32;
    let recency_weight = if age_secs < 3_600.0 {
        1.0
    } else if age_secs < 86_400.0 {
        0.75
    } else if age_secs < 604_800.0 {
        0.45
    } else {
        0.2
    };
    let freq_term = ((launch_count as f32) + 1.0).ln() * 0.03;
    (freq_term * recency_weight).min(0.12)
}

fn contains_word_phrase(haystack: &str, phrase: &str) -> bool {
    if haystack == phrase {
        return true;
    }
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(phrase) {
        let abs = start + pos;
        let before_ok = abs == 0 || haystack.as_bytes()[abs - 1] == b' ';
        let after = abs + phrase.len();
        let after_ok = after == haystack.len() || haystack.as_bytes()[after] == b' ';
        if before_ok && after_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

/// Extracts a likely app name following an explicit Portuguese app-intent cue.
fn extract_app_candidate_from_sentence(norm: &str) -> Option<String> {
    let cues = [
        "abre o ",
        "abre a ",
        "abra o ",
        "abra a ",
        "abrir o ",
        "abrir a ",
        "abre ",
        "abra ",
        "abrir ",
        "inicia o ",
        "inicia a ",
        "inicia ",
        "vai pro ",
        "vai pra ",
        "vai para o ",
        "vai para a ",
        "muda pro ",
        "muda pra ",
        "muda para o ",
        "muda para a ",
        "foca no ",
        "foca na ",
        "mostra o ",
        "mostra a ",
        "fecha o ",
        "fecha a ",
        "feche o ",
        "feche a ",
        "fechar o ",
        "fechar a ",
        " no ",
        " na ",
    ];

    for cue in cues {
        if let Some(pos) = norm.find(cue) {
            // Ensure cue starts at beginning or word boundary
            if pos > 0 && !cue.starts_with(' ') && norm.as_bytes()[pos - 1] != b' ' {
                continue;
            }
            let after = norm[pos + cue.len()..].trim();
            let clause = cut_before_followup(after);
            let cleaned = strip_leading_articles(clause);
            if !cleaned.is_empty() && cleaned.split_whitespace().count() <= 4 {
                return Some(cleaned.to_string());
            }
        }
    }
    None
}

pub fn cut_before_followup(text: &str) -> &str {
    let delimiters = [
        " e ",
        " para ",
        " pra ",
        " com ",
        " onde ",
        " pesquis",
        " busc",
        " escrev",
        " digit",
        " toc",
        " coloc",
        " mand",
        " envi",
    ];
    let mut end = text.len();
    for delim in delimiters {
        if let Some(idx) = text.find(delim)
            && idx < end
        {
            end = idx;
        }
    }
    text[..end].trim()
}

pub fn strip_leading_articles(text: &str) -> &str {
    let mut s = text.trim();
    loop {
        let before = s;
        for prefix in [
            "o site do ",
            "o site da ",
            "o site de ",
            "site do ",
            "site da ",
            "site de ",
            "a pagina do ",
            "a pagina da ",
            "pagina do ",
            "pagina da ",
            "o aplicativo do ",
            "o aplicativo da ",
            "o aplicativo ",
            "aplicativo do ",
            "aplicativo da ",
            "aplicativo ",
            "o app do ",
            "o app da ",
            "o app ",
            "app do ",
            "app da ",
            "app ",
            "o programa do ",
            "o programa da ",
            "o programa ",
            "programa ",
            "o meu ",
            "a minha ",
            "meu ",
            "minha ",
            "um novo ",
            "uma nova ",
            "novo ",
            "nova ",
            "o ",
            "a ",
            "os ",
            "as ",
            "um ",
            "uma ",
        ] {
            if let Some(rest) = s.strip_prefix(prefix) {
                s = rest.trim();
            }
        }
        if s == before {
            break;
        }
    }
    s
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_apps() -> Vec<AppEntry> {
        vec![
            AppEntry {
                id: "visual studio code".into(),
                display_name: "Visual Studio Code".into(),
                target: AppLaunchTarget::Path(r"C:\VSCode\Code.exe".into()),
                process_hints: vec!["code".into()],
                aliases: vec!["vs code".into(), "vscode".into(), "vsc".into()],
                source: AppSource::StartMenu,
                launch_count: 5,
                last_launched_unix: now_unix(),
            },
            AppEntry {
                id: "spotify".into(),
                display_name: "Spotify".into(),
                target: AppLaunchTarget::Aumid("SpotifyAB.SpotifyMusic!Spotify".into()),
                process_hints: vec!["spotify".into()],
                aliases: vec!["espotifai".into()],
                source: AppSource::UwpAppsFolder,
                launch_count: 2,
                last_launched_unix: now_unix(),
            },
            AppEntry {
                id: "discord".into(),
                display_name: "Discord".into(),
                target: AppLaunchTarget::Path(r"C:\Discord\Discord.exe".into()),
                process_hints: vec!["discord".into()],
                aliases: vec![],
                source: AppSource::StartMenu,
                launch_count: 0,
                last_launched_unix: 0,
            },
            AppEntry {
                id: "whatsapp".into(),
                display_name: "WhatsApp".into(),
                target: AppLaunchTarget::Aumid("WhatsAppDesktop!App".into()),
                process_hints: vec!["whatsapp".into()],
                aliases: vec!["zap".into()],
                source: AppSource::UwpAppsFolder,
                launch_count: 8,
                last_launched_unix: now_unix(),
            },
        ]
    }

    #[test]
    fn fuzzy_and_phonetic_matching_resolves_ptbr_whisper_typos() {
        let apps = sample_apps();
        let aliases = HashMap::new();

        let m1 = find_best_match_in(&apps, &aliases, "espotifai", 0.72).expect("spotify");
        assert_eq!(m1.display_name, "Spotify");

        let m2 = find_best_match_in(&apps, &aliases, "discórdi", 0.72).expect("discord");
        assert_eq!(m2.display_name, "Discord");

        let m3 = find_best_match_in(&apps, &aliases, "vé ésse code", 0.72).expect("vscode");
        assert_eq!(m3.display_name, "Visual Studio Code");

        let m4 = find_best_match_in(&apps, &aliases, "zap", 0.72).expect("whatsapp");
        assert_eq!(m4.display_name, "WhatsApp");
    }

    #[test]
    fn frecency_breaks_ties_for_frequently_used_apps() {
        let now = now_unix();
        let mut apps = vec![
            AppEntry {
                id: "codeblocks".into(),
                display_name: "CodeBlocks".into(),
                target: AppLaunchTarget::Path("cb.exe".into()),
                process_hints: vec!["codeblocks".into()],
                aliases: vec!["code".into()],
                source: AppSource::StartMenu,
                launch_count: 0,
                last_launched_unix: 0,
            },
            AppEntry {
                id: "visual studio code".into(),
                display_name: "Visual Studio Code".into(),
                target: AppLaunchTarget::Path("code.exe".into()),
                process_hints: vec!["code".into()],
                aliases: vec!["code".into()],
                source: AppSource::StartMenu,
                launch_count: 15,
                last_launched_unix: now,
            },
        ];
        let m = find_best_match_in(&apps, &HashMap::new(), "code", 0.72).expect("code match");
        assert_eq!(m.display_name, "Visual Studio Code");

        // Flip frecency: CodeBlocks becomes preferred automatically
        apps[0].launch_count = 40;
        apps[0].last_launched_unix = now;
        apps[1].launch_count = 0;
        let m2 = find_best_match_in(&apps, &HashMap::new(), "code", 0.72).expect("cb match");
        assert_eq!(m2.display_name, "CodeBlocks");
    }

    #[test]
    fn user_alias_overrides_resolution() {
        let apps = sample_apps();
        let mut aliases = HashMap::new();
        aliases.insert("editorzinho".into(), "Visual Studio Code".into());

        let m = find_best_match_in(&apps, &aliases, "editorzinho", 0.72).expect("alias match");
        assert_eq!(m.display_name, "Visual Studio Code");
    }

    #[test]
    fn merge_prefers_native_uwp_over_web_fallback() {
        let mut base = builtin_apps();
        let uwp_whatsapp = AppEntry {
            id: "whatsapp".into(),
            display_name: "WhatsApp".into(),
            target: AppLaunchTarget::Aumid("5319275A.WhatsAppDesktop!App".into()),
            process_hints: vec!["whatsapp".into()],
            aliases: vec![],
            source: AppSource::UwpAppsFolder,
            launch_count: 0,
            last_launched_unix: 0,
        };
        merge_entries(&mut base, vec![uwp_whatsapp]);
        let wa = base.iter().find(|a| a.id == "whatsapp").expect("whatsapp");
        assert!(matches!(wa.target, AppLaunchTarget::Aumid(_)));
        assert!(wa.aliases.contains(&"zap".to_string()));
    }

    #[test]
    fn noise_shortcuts_are_filtered_out() {
        assert!(is_noise_shortcut("Uninstall Discord"));
        assert!(is_noise_shortcut("Desinstalar OBS Studio"));
        assert!(is_noise_shortcut("Readme"));
        assert!(!is_noise_shortcut("Visual Studio Code"));
        assert!(!is_noise_shortcut("OBS Studio (64bit)"));
    }
}
