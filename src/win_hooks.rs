use crate::safety::SafetyGuard;
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering},
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT, SendInput, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN,
    VK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetMessageW, GetSystemMetrics, KBDLLHOOKSTRUCT, MSG, MSLLHOOKSTRUCT,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_MOUSEMOVE, WM_RBUTTONDOWN, WM_SYSKEYDOWN,
};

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
        if ms.dwExtraInfo != EVENT_TAG {
            let msg = wparam as u32;
            if msg == WM_LBUTTONDOWN || msg == WM_RBUTTONDOWN {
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
    }
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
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

/// Moves the mouse using native Win32 `SendInput` stamped with `EVENT_TAG`.
pub fn send_tagged_move(x: i32, y: i32) {
    let (nx, ny) = to_abs_virtual_coords(x, y);
    let input = make_mouse_input(nx, ny, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK);
    unsafe {
        SendInput(1, &input, std::mem::size_of::<INPUT>() as i32);
    }
}

/// Clicks the mouse using native Win32 `SendInput` stamped with `EVENT_TAG`.
/// Inserts a 35ms pause between double-click taps so Electron/Chrome apps register reliably.
pub fn send_tagged_click(x: i32, y: i32, right: bool, double: bool) {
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

    unsafe {
        SendInput(
            first_click.len() as u32,
            first_click.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        );
    }

    if double {
        std::thread::sleep(Duration::from_millis(35));
        let second_click = [
            make_mouse_input(nx, ny, down | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK),
            make_mouse_input(nx, ny, up | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK),
        ];
        unsafe {
            SendInput(
                second_click.len() as u32,
                second_click.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            );
        }
    }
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
