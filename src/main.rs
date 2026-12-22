#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod agent;
mod capture;
mod control;
mod fast_commands;
mod providers;
mod safety;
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

fn main() -> eframe::Result<()> {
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

    if let Some(ref manager) = hotkey_manager {
        let toggle_hk = HotKey::new(Some(Modifiers::ALT), Code::Space);
        if manager.register(toggle_hk).is_ok() {
            toggle_id = Some(toggle_hk.id());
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
            )))
        }),
    )
}
