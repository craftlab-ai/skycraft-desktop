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
    let monitor_x = monitor.x().unwrap_or(0);
    let monitor_y = monitor.y().unwrap_or(0);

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

    // Fail-closed privacy: subtract monitor origin so multi-monitor offsets align accurately,
    // then paint solid black (+6px safety padding) over every detected password field.
    let relative_rects: Vec<(i32, i32, i32, i32)> = password_rects
        .iter()
        .map(|&(l, t, r, b)| (l - monitor_x, t - monitor_y, r - monitor_x, b - monitor_y))
        .collect();
    mask_password_rects(&mut rgb, screen_width, screen_height, &relative_rects);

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

/// Captures ONLY the in-memory 256x160 luminance grid for post-action visual verification.
/// Never writes to disk so masked screenshots in `%TEMP%\skycraft_frame.jpg` are never overwritten.
pub fn capture_luma_grid_only() -> Result<Vec<u8>> {
    let monitors = Monitor::all().context("Falha ao listar monitores")?;
    let monitor = monitors
        .into_iter()
        .find(|m| m.is_primary().unwrap_or(false))
        .or_else(|| Monitor::all().ok().and_then(|mut v| v.pop()))
        .ok_or_else(|| anyhow!("Nenhum monitor encontrado"))?;

    let rgba = monitor
        .capture_image()
        .context("Falha ao capturar imagem da tela")?;
    let dyn_img = image::DynamicImage::ImageRgba8(rgba);
    Ok(dyn_img
        .resize_exact(GRID_W, GRID_H, FilterType::Nearest)
        .to_luma8()
        .into_raw())
}

/// Paints solid black (+6px safety padding) over every detected password field rectangle.
pub fn mask_password_rects(
    rgb: &mut image::RgbImage,
    screen_width: u32,
    screen_height: u32,
    password_rects: &[(i32, i32, i32, i32)],
) {
    if password_rects.is_empty() {
        return;
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_changed_ignores_minor_noise_and_detects_real_diff() {
        let base = vec![100u8; 64];
        let mut tiny_noise = base.clone();
        tiny_noise[0] = 108;
        tiny_noise[1] = 95;
        assert!(!frame_changed(&base, &tiny_noise));

        let mut changed = base.clone();
        for px in changed.iter_mut().take(4) {
            *px = 140;
        }
        assert!(frame_changed(&base, &changed));
    }

    #[test]
    fn mask_password_rects_paints_black_with_safety_padding() {
        let mut img = image::RgbImage::from_pixel(100, 100, Rgb([255, 255, 255]));
        mask_password_rects(&mut img, 100, 100, &[(20, 20, 40, 30)]);
        // Inside rect and within +6px padding must be pure black
        assert_eq!(*img.get_pixel(30, 25), Rgb([0, 0, 0]));
        assert_eq!(*img.get_pixel(15, 15), Rgb([0, 0, 0]));
        assert_eq!(*img.get_pixel(45, 35), Rgb([0, 0, 0]));
        // Far outside must remain untouched
        assert_eq!(*img.get_pixel(90, 90), Rgb([255, 255, 255]));
    }
}
