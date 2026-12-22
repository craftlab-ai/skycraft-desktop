use anyhow::{Context, Result, anyhow};
use image::{Rgb, imageops::FilterType};
use std::path::PathBuf;
use xcap::Monitor;

pub const GRID_W: u32 = 256;
pub const GRID_H: u32 = 160;
const MAX_EDGE: u32 = 1280;

#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub path: PathBuf,
    pub screen_width: u32,
    pub screen_height: u32,
    /// Dense 256x160 luminance fingerprint for post-action change detection (catches even 1 typed char).
    pub luma_grid: Vec<u8>,
}

/// Captures the primary monitor, masks any detected password field rectangles in solid black
/// (fail-closed privacy), computes a dense 256x160 luminance grid, and saves JPEG to %TEMP%.
pub fn capture_primary_screen(password_rects: &[(i32, i32, i32, i32)]) -> Result<CapturedFrame> {
    let monitors = Monitor::all().context("Falha ao listar monitores")?;
    let monitor = monitors
        .into_iter()
        .find(|m| m.is_primary().unwrap_or(false))
        .or_else(|| Monitor::all().ok().and_then(|mut v| v.pop()))
        .ok_or_else(|| anyhow!("Nenhum monitor encontrado"))?;

    let screen_width = monitor.width().context("Falha ao ler largura do monitor")?;
    let screen_height = monitor.height().context("Falha ao ler altura do monitor")?;

    let rgba = monitor
        .capture_image()
        .context("Falha ao capturar imagem da tela")?;

    let dyn_img = image::DynamicImage::ImageRgba8(rgba);

    // Dense 256x160 luminance grid sampled before JPEG compression
    let luma_grid = dyn_img
        .resize_exact(GRID_W, GRID_H, FilterType::Nearest)
        .to_luma8()
        .into_raw();

    // Limit the LONGEST edge (not only width) so portrait monitors keep aspect accuracy
    let longest = screen_width.max(screen_height);
    let resized = if longest > MAX_EDGE {
        let scale = MAX_EDGE as f32 / longest as f32;
        let tw = ((screen_width as f32) * scale).round().max(1.0) as u32;
        let th = ((screen_height as f32) * scale).round().max(1.0) as u32;
        dyn_img.resize_exact(tw, th, FilterType::Triangle)
    } else {
        dyn_img
    };

    let mut rgb = resized.to_rgb8();

    // Fail-closed privacy: paint solid black (+6px safety padding) over every detected password field
    if !password_rects.is_empty() {
        let sx = rgb.width() as f32 / screen_width.max(1) as f32;
        let sy = rgb.height() as f32 / screen_height.max(1) as f32;
        for &(l, t, r, b) in password_rects {
            let x0 = (((l - 6) as f32 * sx).floor().max(0.0) as u32).min(rgb.width());
            let y0 = (((t - 6) as f32 * sy).floor().max(0.0) as u32).min(rgb.height());
            let x1 = (((r + 6) as f32 * sx).ceil().max(0.0) as u32).min(rgb.width());
            let y1 = (((b + 6) as f32 * sy).ceil().max(0.0) as u32).min(rgb.height());
            for py in y0..y1 {
                for px in x0..x1 {
                    rgb.put_pixel(px, py, Rgb([0, 0, 0]));
                }
            }
        }
    }

    let path = std::env::temp_dir().join("skycraft_frame.jpg");
    rgb.save_with_format(&path, image::ImageFormat::Jpeg)
        .with_context(|| format!("Falha ao salvar frame em {}", path.display()))?;

    Ok(CapturedFrame {
        path,
        screen_width,
        screen_height,
        luma_grid,
    })
}

/// Returns true if the dense 256x160 luminance grid shows real visual change between two frames.
pub fn frame_changed(prev: &[u8], curr: &[u8]) -> bool {
    if prev.len() != curr.len() || prev.is_empty() {
        return true;
    }
    let mut changed_cells = 0usize;
    for (&a, &b) in prev.iter().zip(curr.iter()) {
        if a.abs_diff(b) > 12 {
            changed_cells += 1;
            if changed_cells >= 4 {
                return true;
            }
        }
    }
    false
}
