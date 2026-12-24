#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod agent;
mod app_index;
mod browser_cdp;
mod capture;
mod control;
mod cursor_overlay;
mod fast_commands;
mod mcp;
mod providers;
mod safety;
mod screen_overlay;
mod som;
mod tray;
mod ui;
mod ui_tree;
mod voice;
mod win_hooks;

use eframe::egui;
use global_hotkey::GlobalHotKeyManager;
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use safety::SafetyGuard;
use std::sync::Arc;
use ui::SkycraftOrbApp;
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows_sys::Win32::System::Threading::CreateMutexW;

struct SingleInstanceGuard(HANDLE);

impl SingleInstanceGuard {
    fn acquire() -> Option<Self> {
        let name: Vec<u16> = "Local\\SkycraftDesktopSingleInstance\0"
            .encode_utf16()
            .collect();
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        if handle.is_null() {
            return None;
        }
        let err = unsafe { GetLastError() };
        if err == ERROR_ALREADY_EXISTS {
            unsafe {
                CloseHandle(handle);
            }
            return None;
        }
        Some(Self(handle))
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

fn main() -> eframe::Result<()> {
    // Headless native MCP stdio server mode (`skycraft mcp` / `skycraft --mcp`)
    if matches!(
        std::env::args().nth(1).as_deref(),
        Some("mcp") | Some("--mcp")
    ) {
        if let Err(e) = mcp::run_stdio_server() {
            eprintln!("Erro no servidor MCP Skycraft: {e}");
        }
        return Ok(());
    }

    // Prevent duplicate instances from colliding on mic, MCI `skytts`, temp files & hotkeys
    let Some(_instance_guard) = SingleInstanceGuard::acquire() else {
        return Ok(());
    };

    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("Falha ao inicializar Tokio runtime"),
    );

    let guard = SafetyGuard::default();

    let hotkey_manager = GlobalHotKeyManager::new().ok();
    let mut toggle_id = None;
    let mut kill_id = None;
    let mut abort_id = None;
    let mut text_bar_id = None;

    if let Some(ref manager) = hotkey_manager {
        let toggle_hk = HotKey::new(Some(Modifiers::ALT), Code::Space);
        if manager.register(toggle_hk).is_ok() {
            toggle_id = Some(toggle_hk.id());
        }

        let text_bar_hk = HotKey::new(Some(Modifiers::ALT | Modifiers::SHIFT), Code::Space);
        if manager.register(text_bar_hk).is_ok() {
            text_bar_id = Some(text_bar_hk.id());
        }

        let kill_hk = HotKey::new(
            Some(Modifiers::CONTROL | Modifiers::SHIFT),
            Code::Escape,
        );
        if manager.register(kill_hk).is_ok() {
            kill_id = Some(kill_hk.id());
        }

        let abort_hk = HotKey::new(Some(Modifiers::ALT), Code::Escape);
        if manager.register(abort_hk).is_ok() {
            abort_id = Some(abort_hk.id());
        }
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Skycraft")
            .with_inner_size([190.0, 155.0])
            .with_always_on_top()
            .with_decorations(false)
            .with_transparent(true),
        ..Default::default()
    };

    eframe::run_native(
        "Skycraft",
        options,
        Box::new(move |cc| {
            cc.egui_ctx.set_visuals(egui::Visuals::dark());
            Ok(Box::new(SkycraftOrbApp::new(
                cc.egui_ctx.clone(),
                rt,
                guard,
                hotkey_manager,
                toggle_id,
                kill_id,
                abort_id,
                text_bar_id,
            )))
        }),
    )
}
