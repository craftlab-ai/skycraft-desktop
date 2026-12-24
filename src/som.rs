//! Visual Set-of-Marks (SoM) overlay for Web & Electron apps (Chrome, Edge, Discord, WhatsApp, Figma, VS Code).
//!
//! Draws compact, high-contrast numbered badges (`[1]`, `[2]`, ...) onto the temporary masked
//! screenshot buffer sent to the AI — NEVER onto the user's real screen and NEVER overlapping
//! `IsPassword` rectangles (fail-closed privacy).

use crate::screen_overlay::glyph_5x7;
use crate::ui_tree::UiNode;
use image::{Rgb, RgbImage};
use serde::Serialize;

const MAX_SOM_MARKS: usize = 36;

#[derive(Debug, Clone, Serialize)]
pub struct SomMark {
    pub id: usize,
    pub x: i32,
    pub y: i32,
    pub name: String,
    pub control_type: String,
}

#[derive(Debug, Clone, Default)]
pub struct SomOverlayResult {
    pub marks: Vec<SomMark>,
}

impl SomOverlayResult {
    pub fn resolve(&self, id: usize) -> Option<&SomMark> {
        self.marks.iter().find(|m| m.id == id)
    }

    pub fn prompt_table(&self) -> String {
        if self.marks.is_empty() {
            return String::new();
        }
        self.marks
            .iter()
            .map(|m| format!("[{}] {} ({}) em ({}, {})", m.id, m.name, m.control_type, m.x, m.y))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Returns true when the foreground window is a Web browser or Electron app where
/// UI Automation names alone can be incomplete and visual Set-of-Marks boosts click accuracy.
pub fn is_web_or_electron_window(window_title: &str, process_name: &str) -> bool {
    let title = window_title.to_lowercase();
    let proc_lower = process_name.to_lowercase();
    let web_procs = [
        "chrome",
        "msedge",
        "firefox",
        "brave",
        "opera",
        "vivaldi",
        "arc",
        "discord",
        "whatsapp",
        "slack",
        "teams",
        "ms-teams",
        "figma",
        "code",
        "notion",
        "spotify",
        "electron",
        "obsidian",
        "cursor",
    ];
    if web_procs.iter().any(|p| proc_lower.contains(p)) {
        return true;
    }
    let title_hints = [
        "google chrome",
        "microsoft edge",
        "mozilla firefox",
        "brave",
        "whatsapp",
        "discord",
        "figma",
        "visual studio code",
        "slack",
        "microsoft teams",
        "notion",
        "spotify",
    ];
    title_hints.iter().any(|h| title.contains(h))
}

/// Draws numbered Set-of-Marks tags onto `rgb` (already resized and password-masked).
/// Coordinates in `elements` and `password_rects` must be relative to the captured monitor origin.
pub fn apply_set_of_marks(
    rgb: &mut RgbImage,
    screen_width: u32,
    screen_height: u32,
    monitor_x: i32,
    monitor_y: i32,
    elements: &[UiNode],
    relative_password_rects: &[(i32, i32, i32, i32)],
) -> SomOverlayResult {
    if elements.is_empty() || screen_width == 0 || screen_height == 0 {
        return SomOverlayResult::default();
    }

    let sx = rgb.width() as f32 / screen_width as f32;
    let sy = rgb.height() as f32 / screen_height as f32;
    let mut marks = Vec::new();
    let mut occupied_boxes: Vec<(i32, i32, i32, i32)> = Vec::new();

    for node in elements {
        if marks.len() >= MAX_SOM_MARKS {
            break;
        }
        let rel_x = node.x - monitor_x;
        let rel_y = node.y - monitor_y;
        if rel_x < 0
            || rel_y < 0
            || rel_x >= screen_width as i32
            || rel_y >= screen_height as i32
        {
            continue;
        }

        // Fail-closed privacy: NEVER place a SoM tag on or near a password field (+14px margin)
        if relative_password_rects
            .iter()
            .any(|&(l, t, r, b)| rel_x >= l - 14 && rel_x <= r + 14 && rel_y >= t - 14 && rel_y <= b + 14)
        {
            continue;
        }

        let px = ((rel_x as f32) * sx).round() as i32;
        let py = ((rel_y as f32) * sy).round() as i32;

        let id = marks.len() + 1;
        let tag_text = id.to_string();
        let tag_w = (tag_text.len() as i32) * 6 + 6;
        let tag_h = 11;

        let bx0 = (px - tag_w / 2).clamp(1, (rgb.width() as i32 - tag_w - 1).max(1));
        let by0 = (py - tag_h / 2).clamp(1, (rgb.height() as i32 - tag_h - 1).max(1));
        let bx1 = bx0 + tag_w;
        let by1 = by0 + tag_h;

        // Avoid illegible overlapping tags within the same pixel neighborhood
        if occupied_boxes
            .iter()
            .any(|&(ox0, oy0, ox1, oy1)| bx0 < ox1 && bx1 > ox0 && by0 < oy1 && by1 > oy0)
        {
            continue;
        }

        draw_som_badge(rgb, bx0, by0, tag_w, tag_h, &tag_text);
        occupied_boxes.push((bx0, by0, bx1, by1));
        marks.push(SomMark {
            id,
            x: node.x,
            y: node.y,
            name: node.name.clone(),
            control_type: node.control_type.clone(),
        });
    }

    SomOverlayResult { marks }
}

fn draw_som_badge(rgb: &mut RgbImage, x0: i32, y0: i32, w: i32, h: i32, text: &str) {
    let img_w = rgb.width() as i32;
    let img_h = rgb.height() as i32;

    // High-contrast crimson/amber badge with white border and white 5×7 digits
    let bg = Rgb([218, 42, 68]);
    let border = Rgb([255, 255, 255]);
    let fg = Rgb([255, 255, 255]);

    for dy in 0..h {
        for dx in 0..w {
            let x = x0 + dx;
            let y = y0 + dy;
            if x >= 0 && y >= 0 && x < img_w && y < img_h {
                let is_edge = dx == 0 || dy == 0 || dx == w - 1 || dy == h - 1;
                rgb.put_pixel(x as u32, y as u32, if is_edge { border } else { bg });
            }
        }
    }

    for (idx, ch) in text.chars().enumerate() {
        let gx = x0 + 3 + (idx as i32) * 6;
        let gy = y0 + 2;
        let rows = glyph_5x7(ch);
        for (ry, bits) in rows.iter().enumerate() {
            for rx in 0..5 {
                if (bits >> (4 - rx)) & 1 == 1 {
                    let px = gx + rx;
                    let py = gy + ry as i32;
                    if px >= 0 && py >= 0 && px < img_w && py < img_h {
                        rgb.put_pixel(px as u32, py as u32, fg);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_web_and_electron_windows() {
        assert!(is_web_or_electron_window("GitHub - Google Chrome", "chrome.exe"));
        assert!(is_web_or_electron_window("WhatsApp", "WhatsApp.exe"));
        assert!(is_web_or_electron_window("skycraft - Visual Studio Code", "Code.exe"));
        assert!(!is_web_or_electron_window("Sem título - Bloco de Notas", "notepad.exe"));
    }

    #[test]
    fn apply_set_of_marks_skips_password_fields_and_draws_badges() {
        let mut img = RgbImage::from_pixel(200, 120, Rgb([20, 20, 20]));
        let nodes = vec![
            UiNode {
                name: "Senha".into(),
                control_type: "Edit".into(),
                x: 40,
                y: 40,
            },
            UiNode {
                name: "Entrar".into(),
                control_type: "Button".into(),
                x: 120,
                y: 80,
            },
        ];
        // Password rect covers (30,30)-(70,50) -> node "Senha" must be excluded
        let res = apply_set_of_marks(&mut img, 200, 120, 0, 0, &nodes, &[(30, 30, 70, 50)]);
        assert_eq!(res.marks.len(), 1);
        assert_eq!(res.marks[0].id, 1);
        assert_eq!(res.marks[0].name, "Entrar");
        assert_eq!(res.resolve(1).unwrap().x, 120);
        // Badge pixel around (120, 80) must differ from dark background
        let changed = (112..128)
            .flat_map(|x| (74..86).map(move |y| (x, y)))
            .filter(|&(x, y)| *img.get_pixel(x, y) != Rgb([20, 20, 20]))
            .count();
        assert!(changed > 25);
        // Password area must remain untouched
        assert_eq!(*img.get_pixel(40, 40), Rgb([20, 20, 20]));
    }
}
