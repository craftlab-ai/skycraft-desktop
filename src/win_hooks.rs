use crate::cursor_overlay;
use crate::safety::SafetyGuard;
use anyhow::{Result, anyhow};
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering},
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows_sys::Win32::Foundation::{
    BOOL, CloseHandle, GlobalFree, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT, SendInput, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN,
    VK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, EnumWindows, GetCursorPos, GetForegroundWindow, GetMessageW, GetSystemMetrics,
    GetWindowDisplayAffinity, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible,
    KBDLLHOOKSTRUCT, MSG, MSLLHOOKSTRUCT, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SetWindowDisplayAffinity, SetWindowsHookExW,
    UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_LBUTTONDOWN, WM_MOUSEMOVE,
    WM_RBUTTONDOWN, WM_SYSKEYDOWN,
};

const WDA_EXCLUDEFROMCAPTURE: u32 = 0x0000_0011;
const CF_UNICODETEXT: u32 = 13;

/// Unique signature stamped into `dwExtraInfo` of every agent-injected Win32 input event,
/// allowing our global low-level hooks to distinguish agent actions from real human input.
pub const EVENT_TAG: usize = 0x05C7_D1FE;

struct HookState {
    agent_acting: Arc<AtomicBool>,
    guard: SafetyGuard,
    anchor_x: AtomicI32,
    anchor_y: AtomicI32,
    move_window_ms: AtomicU64,
}

static HOOK_STATE: OnceLock<HookState> = OnceLock::new();

/// Starts a dedicated Win32 thread running `WH_KEYBOARD_LL` + `WH_MOUSE_LL` hooks.
/// Whenever `agent_acting` is true, any real human key press, mouse click, or deliberate
/// mouse movement (>= 25 px displacement within 250ms) immediately triggers `guard.trigger_kill()`.
pub fn start_human_interrupt_hooks(agent_acting: Arc<AtomicBool>, guard: SafetyGuard) {
    let _ = HOOK_STATE.set(HookState {
        agent_acting,
        guard,
        anchor_x: AtomicI32::new(0),
        anchor_y: AtomicI32::new(0),
        move_window_ms: AtomicU64::new(0),
    });

    std::thread::spawn(|| unsafe {
        let kb_hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(kb_proc), std::ptr::null_mut(), 0);
        let ms_hook = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), std::ptr::null_mut(), 0);
        if kb_hook.is_null() {
            eprintln!("Aviso: falha ao instalar hook Win32 WH_KEYBOARD_LL");
        }
        if ms_hook.is_null() {
            eprintln!("Aviso: falha ao instalar hook Win32 WH_MOUSE_LL");
        }

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {}

        if !kb_hook.is_null() {
            UnhookWindowsHookEx(kb_hook);
        }
        if !ms_hook.is_null() {
            UnhookWindowsHookEx(ms_hook);
        }
    });
}

/// Updates the mouse-interrupt anchor to match an agent-initiated cursor move,
/// preventing false kill-switch triggers from 1px optical jitter right after agent moves.
pub fn sync_mouse_anchor(x: i32, y: i32) {
    if let Some(state) = HOOK_STATE.get() {
        state.anchor_x.store(x, Ordering::Relaxed);
        state.anchor_y.store(y, Ordering::Relaxed);
        state.move_window_ms.store(now_epoch_ms(), Ordering::Relaxed);
    }
}

unsafe extern "system" fn kb_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0
        && (wparam as u32 == WM_KEYDOWN || wparam as u32 == WM_SYSKEYDOWN)
        && let Some(state) = HOOK_STATE.get()
        && state.agent_acting.load(Ordering::Relaxed)
    {
        let kb = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
        if kb.dwExtraInfo != EVENT_TAG {
            state.guard.trigger_kill();
        }
    }
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0
        && let Some(state) = HOOK_STATE.get()
        && state.agent_acting.load(Ordering::Relaxed)
    {
        let ms = unsafe { &*(lparam as *const MSLLHOOKSTRUCT) };
        let msg = wparam as u32;
        if ms.dwExtraInfo == EVENT_TAG {
            // Keep anchor aligned with agent moves so optical jitter after a glide never false-kills
            if msg == WM_MOUSEMOVE {
                state.anchor_x.store(ms.pt.x, Ordering::Relaxed);
                state.anchor_y.store(ms.pt.y, Ordering::Relaxed);
                state.move_window_ms.store(now_epoch_ms(), Ordering::Relaxed);
            }
        } else if msg == WM_LBUTTONDOWN || msg == WM_RBUTTONDOWN {
            state.guard.trigger_kill();
        } else if msg == WM_MOUSEMOVE {
            let now_ms = now_epoch_ms();
            let prev_ms = state.move_window_ms.load(Ordering::Relaxed);
            let px = ms.pt.x;
            let py = ms.pt.y;
            if now_ms.saturating_sub(prev_ms) > 250 {
                state.move_window_ms.store(now_ms, Ordering::Relaxed);
                state.anchor_x.store(px, Ordering::Relaxed);
                state.anchor_y.store(py, Ordering::Relaxed);
            } else {
                let dx = (px - state.anchor_x.load(Ordering::Relaxed)).abs();
                let dy = (py - state.anchor_y.load(Ordering::Relaxed)).abs();
                // Require >= 25 px displacement to avoid false aborts from 1000Hz optical jitter
                if dx + dy >= 25 {
                    state.guard.trigger_kill();
                }
            }
        }
    }
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Returns the current real Windows cursor coordinates `(x, y)` in virtual desktop space.
pub fn get_cursor_pos() -> Option<(i32, i32)> {
    let mut pt = POINT { x: 0, y: 0 };
    let ok = unsafe { GetCursorPos(&mut pt) };
    if ok != 0 { Some((pt.x, pt.y)) } else { None }
}

/// Returns true if the human user is currently holding Ctrl, Alt, Shift, or Win.
/// Prevents agent typing from accidentally turning into destructive shortcuts.
pub fn human_holding_modifier() -> bool {
    unsafe {
        let keys = [VK_CONTROL, VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN];
        keys.iter()
            .any(|&vk| (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0)
    }
}

/// Reads the foreground window title via native Win32 (works even for elevated UIPI windows).
pub fn foreground_window_title() -> Option<String> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return None;
        }
        window_title(hwnd)
    }
}

/// Reads the executable filename (e.g. `"chrome.exe"`, `"Code.exe"`) of the foreground window.
pub fn foreground_process_name() -> Option<String> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return None;
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 {
            return None;
        }
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(handle);
        if ok == 0 || len == 0 {
            return None;
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        std::path::Path::new(&full)
            .file_name()
            .and_then(|n| n.to_str())
            .map(|s| s.to_string())
    }
}

/// Lists titles of all visible non-empty top-level windows currently on screen (skipping Skycraft).
pub fn visible_window_titles() -> Vec<String> {
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        unsafe {
            if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
                return 1;
            }
            let mut rect: RECT = std::mem::zeroed();
            if GetWindowRect(hwnd, &mut rect) == 0 {
                return 1;
            }
            if (rect.right - rect.left) <= 100 || (rect.bottom - rect.top) <= 60 {
                return 1;
            }
            if let Some(title) = window_title(hwnd) {
                let trimmed = title.trim();
                if !trimmed.is_empty()
                    && !trimmed.eq_ignore_ascii_case("skycraft")
                    && !trimmed.eq_ignore_ascii_case("program manager")
                {
                    let list = &mut *(lparam as *mut Vec<String>);
                    list.push(trimmed.to_string());
                }
            }
        }
        1
    }

    let mut titles: Vec<String> = Vec::new();
    unsafe {
        EnumWindows(Some(enum_proc), (&mut titles as *mut Vec<String>) as LPARAM);
    }
    titles
}

unsafe fn window_title(hwnd: HWND) -> Option<String> {
    let mut buf = [0u16; 256];
    let len = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    if len <= 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}

/// Moves the mouse using native Win32 `SendInput` stamped with `EVENT_TAG`.
pub fn send_tagged_move(x: i32, y: i32) -> Result<()> {
    sync_mouse_anchor(x, y);
    let (nx, ny) = to_abs_virtual_coords(x, y);
    let input = make_mouse_input(
        nx,
        ny,
        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
    );
    let sent = unsafe { SendInput(1, &input, std::mem::size_of::<INPUT>() as i32) };
    if sent != 1 {
        return Err(anyhow!(
            "SendInput (mover mouse) bloqueado pelo Windows (possível janela elevada/UIPI)"
        ));
    }
    Ok(())
}

/// Smoothly interpolates the real Windows cursor from its current position to `(target_x, target_y)`
/// using an ease-out cubic curve stamped with `EVENT_TAG`. Any human mouse/keyboard input aborts
/// immediately on the next interpolation step, while the Skycraft badge follows seamlessly.
pub fn send_tagged_smooth_move(target_x: i32, target_y: i32, guard: &SafetyGuard) -> Result<()> {
    let (start_x, start_y) = get_cursor_pos().unwrap_or((target_x, target_y));
    let dx = (target_x - start_x) as f32;
    let dy = (target_y - start_y) as f32;
    let dist = (dx * dx + dy * dy).sqrt();

    if dist <= 6.0 {
        cursor_overlay::follow_real_cursor(target_x, target_y);
        return send_tagged_move(target_x, target_y);
    }

    let total_ms = (dist / 6.0).clamp(150.0, 240.0) as u64;
    let steps = ((total_ms / 13) as usize).clamp(10, 18);
    let step_delay = Duration::from_millis((total_ms / steps as u64).max(8));

    for i in 1..=steps {
        if guard.is_killed() {
            cursor_overlay::hide();
            return Err(anyhow!("Execução interrompida pelo Kill Switch"));
        }
        let t = i as f32 / steps as f32;
        let eased = cursor_overlay::ease_out_cubic(t);
        let ix = (start_x as f32 + dx * eased).round() as i32;
        let iy = (start_y as f32 + dy * eased).round() as i32;
        send_tagged_move(ix, iy)?;
        cursor_overlay::follow_real_cursor(ix, iy);
        std::thread::sleep(step_delay);
    }

    Ok(())
}

/// Clicks the mouse using native Win32 `SendInput` stamped with `EVENT_TAG`.
/// Inserts a 35ms pause between double-click taps so Electron/Chrome apps register reliably.
pub fn send_tagged_click(x: i32, y: i32, right: bool, double: bool) -> Result<()> {
    sync_mouse_anchor(x, y);
    let (nx, ny) = to_abs_virtual_coords(x, y);
    let (down, up) = if right {
        (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP)
    } else {
        (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP)
    };

    let first_click = [
        make_mouse_input(
            nx,
            ny,
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
        ),
        make_mouse_input(nx, ny, down | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK),
        make_mouse_input(nx, ny, up | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK),
    ];

    let sent = unsafe {
        SendInput(
            first_click.len() as u32,
            first_click.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        )
    };
    if sent != first_click.len() as u32 {
        return Err(anyhow!(
            "SendInput (clique) bloqueado pelo Windows (possível janela elevada/UIPI)"
        ));
    }

    if double {
        std::thread::sleep(Duration::from_millis(35));
        let second_click = [
            make_mouse_input(nx, ny, down | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK),
            make_mouse_input(nx, ny, up | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK),
        ];
        let sent2 = unsafe {
            SendInput(
                second_click.len() as u32,
                second_click.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            )
        };
        if sent2 != second_click.len() as u32 {
            return Err(anyhow!(
                "SendInput (duplo clique) bloqueado pelo Windows (possível janela elevada/UIPI)"
            ));
        }
    }
    Ok(())
}

fn make_mouse_input(dx: i32, dy: i32, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: EVENT_TAG,
            },
        },
    }
}

/// Returns the real Windows virtual desktop bounds `(min_x, min_y, max_x, max_y)`
/// covering all connected monitors (including monitors left/above primary).
pub fn virtual_screen_bounds() -> (i32, i32, i32, i32) {
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
        (vx, vy, vx + vw, vy + vh)
    }
}

fn to_abs_virtual_coords(x: i32, y: i32) -> (i32, i32) {
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);

        // Pixel-center normalization into Win32 0..65535 virtual desktop space
        let nx = ((((x - vx) as f64 + 0.5) * 65535.0) / vw as f64).round() as i32;
        let ny = ((((y - vy) as f64 + 0.5) * 65535.0) / vh as f64).round() as i32;
        (nx.clamp(0, 65535), ny.clamp(0, 65535))
    }
}

/// Marks all visible top-level windows belonging to the current Skycraft process with
/// `WDA_EXCLUDEFROMCAPTURE` so the floating orb never obscures buttons in AI screenshots.
/// Returns `true` ONLY when the real orb window (title `"Skycraft"`) is visible and its
/// affinity was verified via `GetWindowDisplayAffinity` — helper windows (e.g. winit's hidden
/// `Winit Thread Event Target`) never count, so callers keep retrying until the orb is covered.
pub fn exclude_own_windows_from_capture() -> bool {
    struct Ctx {
        pid: u32,
        orb_excluded: bool,
    }
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        unsafe {
            let ctx = &mut *(lparam as *mut Ctx);
            let mut win_pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, &mut win_pid);
            if win_pid != ctx.pid || IsWindowVisible(hwnd) == 0 {
                return 1;
            }
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
            let mut buf = [0u16; 64];
            let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
            let title = String::from_utf16_lossy(&buf[..len.max(0) as usize]);
            if title.trim().eq_ignore_ascii_case("skycraft") {
                let mut affinity: u32 = 0;
                if GetWindowDisplayAffinity(hwnd, &mut affinity) != 0
                    && affinity == WDA_EXCLUDEFROMCAPTURE
                {
                    ctx.orb_excluded = true;
                }
            }
        }
        1
    }

    let mut ctx = Ctx {
        pid: std::process::id(),
        orb_excluded: false,
    };
    unsafe {
        EnumWindows(Some(enum_proc), (&mut ctx as *mut Ctx) as LPARAM);
    }
    ctx.orb_excluded
}

/// Writes UTF-16 text into the Windows clipboard and returns the previous Unicode clipboard
/// string (if any) so callers can restore it right after pasting (`Ctrl+V`).
pub fn swap_clipboard_unicode(text: &str) -> Result<Option<String>> {
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return Err(anyhow!("Falha ao abrir clipboard do Windows"));
        }

        let prev = read_clipboard_unicode_locked();
        if EmptyClipboard() == 0 {
            CloseClipboard();
            return Err(anyhow!("Falha ao limpar clipboard do Windows"));
        }

        if let Err(e) = write_clipboard_unicode_locked(text) {
            CloseClipboard();
            return Err(e);
        }

        CloseClipboard();
        Ok(prev)
    }
}

/// Best-effort restoration of the user's previous clipboard text after an agent paste.
pub fn restore_clipboard_unicode(prev: Option<String>) {
    let Some(text) = prev else {
        return;
    };
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) != 0 {
            if EmptyClipboard() != 0 {
                let _ = write_clipboard_unicode_locked(&text);
            }
            CloseClipboard();
        }
    }
}

unsafe fn read_clipboard_unicode_locked() -> Option<String> {
    unsafe {
        let handle = GetClipboardData(CF_UNICODETEXT);
        if handle.is_null() {
            return None;
        }
        let ptr = GlobalLock(handle) as *const u16;
        if ptr.is_null() {
            return None;
        }
        let mut len = 0usize;
        while len < 1_000_000 && *ptr.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(ptr, len);
        let text = String::from_utf16_lossy(slice);
        GlobalUnlock(handle);
        Some(text)
    }
}

unsafe fn write_clipboard_unicode_locked(text: &str) -> Result<()> {
    unsafe {
        let utf16: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = utf16.len() * std::mem::size_of::<u16>();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if hmem.is_null() {
            return Err(anyhow!("Falha ao alocar memória para clipboard"));
        }
        let dst = GlobalLock(hmem) as *mut u16;
        if dst.is_null() {
            GlobalFree(hmem);
            return Err(anyhow!("Falha ao travar memória do clipboard"));
        }
        std::ptr::copy_nonoverlapping(utf16.as_ptr(), dst, utf16.len());
        GlobalUnlock(hmem);
        if SetClipboardData(CF_UNICODETEXT, hmem).is_null() {
            GlobalFree(hmem);
            return Err(anyhow!("Falha ao gravar texto Unicode no clipboard"));
        }
        Ok(())
    }
}
