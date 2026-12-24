use crate::safety::SafetyGuard;
use crate::som::{self, SomOverlayResult};
use crate::ui_tree::{self, UiNode};
use anyhow::{Context, Result, anyhow};
use image::{Rgb, imageops::FilterType};
use std::collections::VecDeque;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};
use xcap::Monitor;

pub const GRID_W: u32 = 256;
pub const GRID_H: u32 = 160;
const MAX_EDGE: u32 = 1280;

#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub path: PathBuf,
    pub screen_width: u32,
    pub screen_height: u32,
    /// Actual pixel dimensions of the saved JPEG (may be scaled down to `MAX_EDGE`).
    pub image_width: u32,
    pub image_height: u32,
    /// Virtual desktop origin of the captured monitor (can be non-zero in multi-monitor setups).
    pub monitor_x: i32,
    pub monitor_y: i32,
    /// Dense 256x160 luminance fingerprint for post-action change detection (catches even 1 typed char).
    pub luma_grid: Vec<u8>,
}

/// Captures the primary monitor with fail-closed `IsPassword` masking (+6px padding) and optional
/// Set-of-Marks (SoM) numeric tags drawn ONLY onto the temporary JPEG sent to the AI.
pub fn capture_primary_screen_with_som(
    password_rects: &[(i32, i32, i32, i32)],
    som_elements: Option<&[UiNode]>,
) -> Result<(CapturedFrame, SomOverlayResult)> {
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

    // Apply optional Set-of-Marks badges AFTER password masking (strictly skipping password rects)
    let som_result = if let Some(nodes) = som_elements {
        som::apply_set_of_marks(
            &mut rgb,
            screen_width,
            screen_height,
            monitor_x,
            monitor_y,
            nodes,
            &relative_rects,
        )
    } else {
        SomOverlayResult::default()
    };

    let image_width = rgb.width();
    let image_height = rgb.height();
    let path = std::env::temp_dir().join("skycraft_frame.jpg");
    rgb.save_with_format(&path, image::ImageFormat::Jpeg)
        .with_context(|| format!("Falha ao salvar frame em {}", path.display()))?;

    Ok((
        CapturedFrame {
            path,
            screen_width,
            screen_height,
            image_width,
            image_height,
            monitor_x,
            monitor_y,
            luma_grid,
        },
        som_result,
    ))
}

/// One masked, change-gated frame stored inside `ScreenRingBuffer`.
#[derive(Debug, Clone)]
pub struct RingFrame {
    pub captured_at: Instant,
    pub active_window: String,
    pub screen_width: u32,
    pub screen_height: u32,
    pub image_width: u32,
    pub image_height: u32,
    pub monitor_x: i32,
    pub monitor_y: i32,
    pub luma_grid: Vec<u8>,
    pub jpeg_bytes: Vec<u8>,
    pub masked_passwords: usize,
}

/// Thread-safe, change-gated, fail-closed ring buffer of recent masked desktop frames.
pub struct ScreenRingBuffer {
    capacity: usize,
    frames: Mutex<VecDeque<RingFrame>>,
}

impl ScreenRingBuffer {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            frames: Mutex::new(VecDeque::with_capacity(capacity.max(1))),
        }
    }

    /// Pushes a masked frame ONLY if the 256×160 luma grid changed meaningfully vs. the newest frame.
    /// Returns `true` if stored, `false` if skipped as static duplicate.
    pub fn push_if_changed(&self, frame: RingFrame) -> bool {
        let mut q = self.frames.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(last) = q.back()
            && !frame_changed(&last.luma_grid, &frame.luma_grid)
            && last.active_window == frame.active_window
        {
            return false;
        }
        while q.len() >= self.capacity {
            q.pop_front();
        }
        q.push_back(frame);
        true
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.frames.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn clear(&self) {
        self.frames.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// Materializes the newest in-memory masked ring frame to `%TEMP%\skycraft_frame.jpg`
    /// if it is still fresh (`<= max_age`) and matches the current foreground window, avoiding a
    /// redundant XCap capture on Step 1.
    pub fn materialize_if_fresh(
        &self,
        max_age: Duration,
        expected_window: &str,
    ) -> Option<CapturedFrame> {
        let path = std::env::temp_dir().join("skycraft_frame.jpg");
        self.materialize_if_fresh_to(max_age, expected_window, path)
    }

    fn materialize_if_fresh_to(
        &self,
        max_age: Duration,
        expected_window: &str,
        path: PathBuf,
    ) -> Option<CapturedFrame> {
        let frame = {
            let q = self.frames.lock().unwrap_or_else(|e| e.into_inner());
            let last = q.back()?;
            if last.captured_at.elapsed() > max_age || last.active_window != expected_window {
                return None;
            }
            last.clone()
        };
        std::fs::write(&path, &frame.jpeg_bytes).ok()?;
        Some(CapturedFrame {
            path,
            screen_width: frame.screen_width,
            screen_height: frame.screen_height,
            image_width: frame.image_width,
            image_height: frame.image_height,
            monitor_x: frame.monitor_x,
            monitor_y: frame.monitor_y,
            luma_grid: frame.luma_grid,
        })
    }

    /// Produces a compact Portuguese timeline of recent screen transitions for AI context
    /// (e.g. catching transient toast errors that vanished before the user finished speaking).
    pub fn recent_change_summary(&self) -> Option<String> {
        let q = self.frames.lock().unwrap_or_else(|e| e.into_inner());
        if q.is_empty() {
            return None;
        }
        let now = Instant::now();
        let parts: Vec<String> = q
            .iter()
            .rev()
            .take(3)
            .filter(|f| now.duration_since(f.captured_at) <= Duration::from_secs(20))
            .map(|f| {
                let secs = now.duration_since(f.captured_at).as_secs_f32();
                if f.masked_passwords > 0 {
                    format!(
                        "há {secs:.1}s em \"{}\" ({} senha mascarada)",
                        f.active_window, f.masked_passwords
                    )
                } else {
                    format!("há {secs:.1}s em \"{}\"", f.active_window)
                }
            })
            .collect();
        if parts.is_empty() {
            None
        } else {
            Some(format!(
                "Mudanças recentes (Ring Buffer): {} ({} frames em memória)",
                parts.join(" -> "),
                q.len()
            ))
        }
    }
}

/// Captures an in-memory masked JPEG + luma grid for the background ring buffer.
/// Strictly fail-closed: requires UIA password inspection to succeed and rejects sensitive windows.
/// Passes `max_elements = 0` so UIA skips interactive control traversal (cutting CPU & COM contention).
fn capture_masked_ring_frame(guard: &SafetyGuard) -> Option<RingFrame> {
    // Fast pre-check (< 1ms) before spawning a COM UIA session
    if let Some(fg) = crate::win_hooks::foreground_window_title()
        && guard.is_sensitive_window(&fg)
    {
        return None;
    }
    if crate::win_hooks::visible_window_titles()
        .iter()
        .any(|t| guard.is_sensitive_window(t))
    {
        return None;
    }

    let ui_snap = ui_tree::snapshot_active_ui(0).ok()?;
    if guard.is_sensitive_window(&ui_snap.active_window)
        || ui_snap
            .visible_windows
            .iter()
            .any(|t| guard.is_sensitive_window(t))
    {
        return None;
    }

    let monitors = Monitor::all().ok()?;
    let monitor = monitors
        .into_iter()
        .find(|m| m.is_primary().unwrap_or(false))
        .or_else(|| Monitor::all().ok().and_then(|mut v| v.pop()))?;

    let screen_width = monitor.width().ok()?;
    let screen_height = monitor.height().ok()?;
    let monitor_x = monitor.x().unwrap_or(0);
    let monitor_y = monitor.y().unwrap_or(0);
    let rgba = monitor.capture_image().ok()?;

    let dyn_img = image::DynamicImage::ImageRgba8(rgba);
    let luma_grid = dyn_img
        .resize_exact(GRID_W, GRID_H, FilterType::Nearest)
        .to_luma8()
        .into_raw();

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
    let relative_rects: Vec<(i32, i32, i32, i32)> = ui_snap
        .password_rects
        .iter()
        .map(|&(l, t, r, b)| (l - monitor_x, t - monitor_y, r - monitor_x, b - monitor_y))
        .collect();
    mask_password_rects(&mut rgb, screen_width, screen_height, &relative_rects);

    let image_width = rgb.width();
    let image_height = rgb.height();
    let mut jpeg_bytes = Vec::new();
    let dyn_masked = image::DynamicImage::ImageRgb8(rgb);
    if dyn_masked
        .write_to(&mut Cursor::new(&mut jpeg_bytes), image::ImageFormat::Jpeg)
        .is_err()
    {
        return None;
    }

    Some(RingFrame {
        captured_at: Instant::now(),
        active_window: ui_snap.active_window,
        screen_width,
        screen_height,
        image_width,
        image_height,
        monitor_x,
        monitor_y,
        luma_grid,
        jpeg_bytes,
        masked_passwords: ui_snap.password_rects.len(),
    })
}

/// Starts a lightweight background change-gated capture worker feeding a fail-closed `ScreenRingBuffer`.
/// Automatically pauses when `active` is false (e.g. orb muted / paused) to avoid burning CPU/COM in idle.
pub fn start_change_gated_watcher(
    guard: SafetyGuard,
    enabled: Arc<AtomicBool>,
    active: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
) -> Arc<ScreenRingBuffer> {
    let ring = Arc::new(ScreenRingBuffer::new(5));
    let ring_bg = ring.clone();
    std::thread::spawn(move || {
        while !shutdown.load(Ordering::Relaxed) {
            let is_running = enabled.load(Ordering::Relaxed) && active.load(Ordering::Relaxed);
            if is_running
                && let Some(frame) = capture_masked_ring_frame(&guard)
            {
                ring_bg.push_if_changed(frame);
            }
            let sleep_ticks = if is_running { 14 } else { 5 };
            for _ in 0..sleep_ticks {
                if shutdown.load(Ordering::Relaxed) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    });
    ring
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

    #[test]
    fn screen_ring_buffer_deduplicates_static_frames_and_bounds_capacity() {
        let ring = ScreenRingBuffer::new(2);
        let mk = |luma: u8, title: &str| RingFrame {
            captured_at: Instant::now(),
            active_window: title.into(),
            screen_width: 1920,
            screen_height: 1080,
            image_width: 1280,
            image_height: 720,
            monitor_x: 0,
            monitor_y: 0,
            luma_grid: vec![luma; 64],
            jpeg_bytes: vec![1, 2, 3],
            masked_passwords: 0,
        };
        assert!(ring.push_if_changed(mk(50, "Chrome")));
        // Identical static frame must be skipped
        assert!(!ring.push_if_changed(mk(52, "Chrome")));
        assert_eq!(ring.len(), 1);
        // Changed pixels stored
        assert!(ring.push_if_changed(mk(120, "Chrome")));
        assert!(ring.push_if_changed(mk(200, "VS Code")));
        // Capacity strictly bounded to 2
        assert_eq!(ring.len(), 2);
        assert!(ring.recent_change_summary().unwrap().contains("VS Code"));
        let test_path = std::env::temp_dir().join(format!(
            "skycraft_ring_test_{}.jpg",
            std::process::id()
        ));
        let materialized = ring
            .materialize_if_fresh_to(Duration::from_secs(5), "VS Code", test_path.clone())
            .expect("should materialize fresh matching frame");
        assert_eq!(materialized.image_width, 1280);
        assert_eq!(materialized.image_height, 720);
        let _ = std::fs::remove_file(&test_path);
        assert!(
            ring.materialize_if_fresh_to(Duration::from_secs(5), "Other", test_path)
                .is_none()
        );
    }
}
