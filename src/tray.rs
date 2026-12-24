//! Pure-Win32 Windows System Tray icon (`Shell_NotifyIconW`) + Start-with-Windows registry toggle.
//!
//! Zero extra crate dependencies: creates an in-memory glowing orb `HICON`, handles right-click
//! native popup menu and left-click restore/toggle, and safely manages `HKCU\...\Run\SkycraftDesktop`.

use anyhow::{Result, anyhow};
use std::path::Path;
use std::sync::{
    Mutex, OnceLock,
    mpsc::{self, Receiver, Sender},
};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
    DeleteObject, GetDC, ReleaseDC,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW,
    RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW, HICON, ICONINFO,
    MF_CHECKED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, PostMessageW, PostQuitMessage,
    RegisterClassExW, SetForegroundWindow, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD,
    TrackPopupMenu, TranslateMessage, WM_APP, WM_CLOSE, WM_DESTROY, WM_LBUTTONDBLCLK,
    WM_LBUTTONUP, WM_RBUTTONUP, WNDCLASSEXW,
};

const WM_TRAY_CALLBACK: u32 = WM_APP + 101;
const TRAY_UID: u32 = 0x534B_5931; // "SKY1"

const CMD_TOGGLE_VISIBLE: usize = 1001;
const CMD_TOGGLE_MUTE: usize = 1002;
const CMD_OPEN_TEXT_BAR: usize = 1003;
const CMD_CLEAR_ANNOTATIONS: usize = 1004;
const CMD_TOGGLE_AUTOSTART: usize = 1005;
const CMD_QUIT: usize = 1006;

const RUN_KEY_PATH: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_VALUE_NAME: &str = "SkycraftDesktop";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    ToggleVisible,
    ToggleMute,
    OpenTextBar,
    ClearAnnotations,
    AutoStartChanged(bool),
    Quit,
}

struct TrayGlobal {
    tx: Sender<TrayCommand>,
    hwnd: Mutex<isize>,
}

static TRAY_STATE: OnceLock<TrayGlobal> = OnceLock::new();

pub struct SystemTray {
    rx: Receiver<TrayCommand>,
}

impl SystemTray {
    /// Starts the native Win32 System Tray icon on a dedicated message-loop thread.
    pub fn start() -> Self {
        let (tx, rx) = mpsc::channel();
        if TRAY_STATE
            .set(TrayGlobal {
                tx,
                hwnd: Mutex::new(0),
            })
            .is_ok()
        {
            std::thread::spawn(run_tray_thread);
        }
        Self { rx }
    }

    pub fn try_recv(&self) -> Option<TrayCommand> {
        self.rx.try_recv().ok()
    }

    pub fn shutdown(&self) {
        if let Some(state) = TRAY_STATE.get() {
            let raw_hwnd = *state.hwnd.lock().unwrap_or_else(|e| e.into_inner());
            if raw_hwnd != 0 {
                unsafe {
                    PostMessageW(raw_hwnd as HWND, WM_CLOSE, 0, 0);
                }
            }
        }
    }
}

/// Formats the Windows `Run` registry value command line for a given executable path.
pub fn format_autostart_command(exe_path: &Path) -> String {
    format!("\"{}\"", exe_path.display())
}

/// Checks if `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\SkycraftDesktop` is enabled.
pub fn is_autostart_enabled() -> bool {
    let subkey = wide_null(RUN_KEY_PATH);
    let val_name = wide_null(RUN_VALUE_NAME);
    unsafe {
        let mut hkey: HKEY = std::ptr::null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return false;
        }
        let mut size: u32 = 0;
        let status = RegQueryValueExW(
            hkey,
            val_name.as_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut size,
        );
        RegCloseKey(hkey);
        status == 0 && size > 2
    }
}

/// Enables or disables starting Skycraft automatically on Windows sign-in (`HKCU\...\Run`).
pub fn set_autostart_enabled(enabled: bool) -> Result<()> {
    let exe = std::env::current_exe().map_err(|e| anyhow!("Falha ao localizar executável: {e}"))?;
    set_autostart_for_path(&exe, enabled)
}

fn set_autostart_for_path(exe_path: &Path, enabled: bool) -> Result<()> {
    let subkey = wide_null(RUN_KEY_PATH);
    let val_name = wide_null(RUN_VALUE_NAME);

    unsafe {
        let mut hkey: HKEY = std::ptr::null_mut();
        let open_res = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            KEY_SET_VALUE,
            &mut hkey,
        );
        if open_res != 0 {
            return Err(anyhow!(
                "Não foi possível abrir chave Run no Registro (código {open_res})"
            ));
        }

        let res = if enabled {
            let cmd = wide_null(&format_autostart_command(exe_path));
            let byte_len = (cmd.len() * std::mem::size_of::<u16>()) as u32;
            RegSetValueExW(
                hkey,
                val_name.as_ptr(),
                0,
                REG_SZ,
                cmd.as_ptr() as *const u8,
                byte_len,
            )
        } else {
            let del = RegDeleteValueW(hkey, val_name.as_ptr());
            // ERROR_FILE_NOT_FOUND (2) is fine when already disabled
            if del == 2 { 0 } else { del }
        };

        RegCloseKey(hkey);
        if res != 0 {
            return Err(anyhow!(
                "Falha ao atualizar auto-start no Registro (código {res})"
            ));
        }
    }
    Ok(())
}

fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn create_orb_icon() -> HICON {
    let size = 16i32;
    let mut bgra = vec![0u8; (size * size * 4) as usize];
    let center = 7.5_f32;

    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();
            let idx = ((y * size + x) * 4) as usize;
            if dist <= 6.8 {
                let edge_alpha = ((6.8 - dist) * 2.2).clamp(0.0, 1.0);
                // Cyan-to-indigo glossy sphere highlight
                let hl = (((dx + 2.2).powi(2) + (dy + 2.2).powi(2)).sqrt() / 7.5).clamp(0.0, 1.0);
                let r = (180.0 * (1.0 - hl) + 38.0 * hl) as u8;
                let g = (238.0 * (1.0 - hl) + 150.0 * hl) as u8;
                let b = (255.0 * (1.0 - hl) + 250.0 * hl) as u8;
                let a = (255.0 * edge_alpha) as u8;
                bgra[idx] = b;
                bgra[idx + 1] = g;
                bgra[idx + 2] = r;
                bgra[idx + 3] = a;
            }
        }
    }

    unsafe {
        let hdc = GetDC(std::ptr::null_mut());
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size,
                biHeight: -size,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [std::mem::zeroed(); 1],
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let hbm_color = CreateDIBSection(
            hdc,
            &bmi,
            DIB_RGB_COLORS,
            &mut bits,
            std::ptr::null_mut(),
            0,
        );
        if !hbm_color.is_null() && !bits.is_null() {
            std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits as *mut u8, bgra.len());
        }
        ReleaseDC(std::ptr::null_mut(), hdc);

        let mask_bytes = vec![0u8; (size * size / 8) as usize];
        let hbm_mask = CreateBitmap(size, size, 1, 1, mask_bytes.as_ptr() as *const _);

        let info = ICONINFO {
            fIcon: 1,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: hbm_mask,
            hbmColor: hbm_color,
        };
        let hicon = CreateIconIndirect(&info);
        if !hbm_color.is_null() {
            DeleteObject(hbm_color);
        }
        if !hbm_mask.is_null() {
            DeleteObject(hbm_mask);
        }
        hicon
    }
}

fn show_context_menu(hwnd: HWND) {
    let autostart = is_autostart_enabled();
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        let s_show = wide_null("Mostrar / Ocultar Bolinha");
        let s_mute = wide_null("Pausar / Retomar Microfone");
        let s_text = wide_null("Barra de Comando (Alt+Shift+Space)");
        let s_clear = wide_null("Limpar Anotações da Tela");
        let s_auto = wide_null("Iniciar com o Windows");
        let s_quit = wide_null("Sair do Skycraft");

        AppendMenuW(menu, MF_STRING, CMD_TOGGLE_VISIBLE, s_show.as_ptr());
        AppendMenuW(menu, MF_STRING, CMD_TOGGLE_MUTE, s_mute.as_ptr());
        AppendMenuW(menu, MF_STRING, CMD_OPEN_TEXT_BAR, s_text.as_ptr());
        AppendMenuW(menu, MF_STRING, CMD_CLEAR_ANNOTATIONS, s_clear.as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        let auto_flags = MF_STRING | if autostart { MF_CHECKED } else { MF_UNCHECKED };
        AppendMenuW(menu, auto_flags, CMD_TOGGLE_AUTOSTART, s_auto.as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(menu, MF_STRING, CMD_QUIT, s_quit.as_ptr());

        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        SetForegroundWindow(hwnd);

        let selected = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RETURNCMD,
            pt.x,
            pt.y,
            0,
            hwnd,
            std::ptr::null(),
        ) as usize;
        DestroyMenu(menu);

        if let Some(state) = TRAY_STATE.get() {
            match selected {
                CMD_TOGGLE_VISIBLE => {
                    let _ = state.tx.send(TrayCommand::ToggleVisible);
                }
                CMD_TOGGLE_MUTE => {
                    let _ = state.tx.send(TrayCommand::ToggleMute);
                }
                CMD_OPEN_TEXT_BAR => {
                    let _ = state.tx.send(TrayCommand::OpenTextBar);
                }
                CMD_CLEAR_ANNOTATIONS => {
                    let _ = state.tx.send(TrayCommand::ClearAnnotations);
                }
                CMD_TOGGLE_AUTOSTART => {
                    let target = !autostart;
                    if set_autostart_enabled(target).is_ok() {
                        let _ = state.tx.send(TrayCommand::AutoStartChanged(target));
                    }
                }
                CMD_QUIT => {
                    let _ = state.tx.send(TrayCommand::Quit);
                }
                _ => {}
            }
        }
    }
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TRAY_CALLBACK => {
            let ev = (lparam as u32) & 0xFFFF;
            if ev == WM_RBUTTONUP {
                show_context_menu(hwnd);
                return 0;
            }
            if (ev == WM_LBUTTONUP || ev == WM_LBUTTONDBLCLK)
                && let Some(state) = TRAY_STATE.get()
            {
                let _ = state.tx.send(TrayCommand::ToggleVisible);
                return 0;
            }
            0
        }
        WM_CLOSE => {
            unsafe {
                DestroyWindow(hwnd);
            }
            0
        }
        WM_DESTROY => {
            unsafe {
                PostQuitMessage(0);
            }
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn run_tray_thread() {
    let class_name = wide_null("SkycraftSystemTrayClass");
    let title = wide_null("SkycraftTray");

    unsafe {
        let hinstance = GetModuleHandleW(std::ptr::null());
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(tray_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class_name.as_ptr(),
            hIconSm: std::ptr::null_mut(),
        };
        RegisterClassExW(&wc);

        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return;
        }

        if let Some(state) = TRAY_STATE.get() {
            *state.hwnd.lock().unwrap_or_else(|e| e.into_inner()) = hwnd as isize;
        }

        let hicon = create_orb_icon();
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = TRAY_UID;
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY_CALLBACK;
        nid.hIcon = hicon;

        let tip: Vec<u16> = "Skycraft Desktop — Assistente por Voz"
            .encode_utf16()
            .collect();
        let copy_len = tip.len().min(nid.szTip.len() - 1);
        nid.szTip[..copy_len].copy_from_slice(&tip[..copy_len]);

        Shell_NotifyIconW(NIM_ADD, &nid);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        Shell_NotifyIconW(NIM_DELETE, &nid);
        if !hicon.is_null() {
            DestroyIcon(hicon);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_autostart_command_quotes_paths_with_spaces() {
        let p = Path::new(r"C:\Users\marlo\App Files\skycraft.exe");
        assert_eq!(
            format_autostart_command(p),
            r#""C:\Users\marlo\App Files\skycraft.exe""#
        );
    }
}
