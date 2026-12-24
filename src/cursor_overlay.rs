use crate::safety::SafetyGuard;
use anyhow::{Result, anyhow};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, GetDC, ReleaseDC,
    SelectObject,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, HWND_TOPMOST, MSG, PM_REMOVE, PeekMessageW,
    RegisterClassExW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SetWindowDisplayAffinity, SetWindowPos, ShowWindow, TranslateMessage, ULW_ALPHA,
    UpdateLayeredWindow, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

const CANVAS_W: i32 = 264;
const CANVAS_H: i32 = 132;
const HOTSPOT_X: i32 = 56;
const HOTSPOT_Y: i32 = 56;
const WDA_EXCLUDEFROMCAPTURE: u32 = 0x0000_0011;
const IDLE_HIDE_MS: u64 = 1200;
const FADE_OUT_MS: u64 = 260;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClickVisual {
    Left,
    Double,
    Right,
}

#[derive(Debug, Clone)]
struct OverlayState {
    active: bool,
    x: i32,
    y: i32,
    show_arrow: bool,
    typing: bool,
    click_kind: Option<ClickVisual>,
    click_at: Option<Instant>,
    last_activity: Instant,
}

impl Default for OverlayState {
    fn default() -> Self {
        Self {
            active: false,
            x: 0,
            y: 0,
            show_arrow: false,
            typing: false,
            click_kind: None,
            click_at: None,
            last_activity: Instant::now(),
        }
    }
}

struct OverlayHub {
    state: Mutex<OverlayState>,
    wake: Condvar,
}

static OVERLAY: OnceLock<OverlayHub> = OnceLock::new();

fn hub() -> &'static OverlayHub {
    OVERLAY.get_or_init(|| {
        std::thread::spawn(run_overlay_thread);
        OverlayHub {
            state: Mutex::new(OverlayState::default()),
            wake: Condvar::new(),
        }
    })
}

/// Ensures the background overlay Win32 window thread is initialized.
pub fn ensure_started() {
    let _ = hub();
}

/// Positions the click-through badge/halo next to the real Windows cursor (no duplicate arrow).
pub fn follow_real_cursor(x: i32, y: i32) {
    let h = hub();
    let mut s = h.state.lock().unwrap_or_else(|e| e.into_inner());
    s.active = true;
    s.x = x;
    s.y = y;
    s.show_arrow = false;
    s.typing = false;
    s.last_activity = Instant::now();
    h.wake.notify_all();
}

/// Triggers an expanding click ripple around the real Windows cursor at `(x, y)`.
pub fn trigger_real_click(x: i32, y: i32, kind: ClickVisual) {
    let h = hub();
    let mut s = h.state.lock().unwrap_or_else(|e| e.into_inner());
    s.active = true;
    s.x = x;
    s.y = y;
    s.show_arrow = false;
    s.typing = false;
    s.click_kind = Some(kind);
    s.click_at = Some(Instant::now());
    s.last_activity = Instant::now();
    h.wake.notify_all();
}

/// Displays the `"Digitando..."` bubble at `(x, y)`.
pub fn show_typing_at(x: i32, y: i32, show_arrow: bool) {
    let h = hub();
    let mut s = h.state.lock().unwrap_or_else(|e| e.into_inner());
    s.active = true;
    s.x = x;
    s.y = y;
    s.show_arrow = show_arrow;
    s.typing = true;
    s.last_activity = Instant::now();
    h.wake.notify_all();
}

/// Stops the typing indicator while letting the overlay fade out smoothly.
pub fn clear_typing() {
    if let Some(h) = OVERLAY.get() {
        let mut s = h.state.lock().unwrap_or_else(|e| e.into_inner());
        s.typing = false;
        s.last_activity = Instant::now();
        h.wake.notify_all();
    }
}

/// Immediately hides the overlay (e.g. on kill-switch abort or app exit).
pub fn hide() {
    if let Some(h) = OVERLAY.get() {
        let mut s = h.state.lock().unwrap_or_else(|e| e.into_inner());
        s.active = false;
        s.typing = false;
        s.click_at = None;
        h.wake.notify_all();
    }
}

/// Smoothly glides the custom Skycraft arrow (used by mouse-free UI Automation `UiClick`/`UiType`)
/// from its previous location to `(target_x, target_y)` along an ease-out cubic curve without
/// moving the user's real Windows mouse.
pub fn glide_virtual_arrow(
    target_x: i32,
    target_y: i32,
    guard: &SafetyGuard,
    click: Option<ClickVisual>,
    typing: bool,
) -> Result<()> {
    let h = hub();
    let (start_x, start_y) = {
        let s = h.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.active {
            (s.x, s.y)
        } else {
            crate::win_hooks::get_cursor_pos().unwrap_or((target_x - 60, target_y - 40))
        }
    };

    let dx = (target_x - start_x) as f32;
    let dy = (target_y - start_y) as f32;
    let dist = (dx * dx + dy * dy).sqrt();
    let total_ms = (dist / 5.5).clamp(150.0, 250.0) as u64;
    let steps = ((total_ms / 14) as usize).clamp(8, 18);

    for i in 1..=steps {
        if guard.is_killed() {
            hide();
            return Err(anyhow!("Execução interrompida pelo Kill Switch"));
        }
        let t = i as f32 / steps as f32;
        let eased = ease_out_cubic(t);
        let ix = (start_x as f32 + dx * eased).round() as i32;
        let iy = (start_y as f32 + dy * eased).round() as i32;
        {
            let mut s = h.state.lock().unwrap_or_else(|e| e.into_inner());
            s.active = true;
            s.x = ix;
            s.y = iy;
            s.show_arrow = true;
            s.typing = false;
            s.last_activity = Instant::now();
        }
        h.wake.notify_all();
        std::thread::sleep(Duration::from_millis(total_ms / steps as u64));
    }

    {
        let mut s = h.state.lock().unwrap_or_else(|e| e.into_inner());
        s.active = true;
        s.x = target_x;
        s.y = target_y;
        s.show_arrow = true;
        s.typing = typing;
        if let Some(kind) = click {
            s.click_kind = Some(kind);
            s.click_at = Some(Instant::now());
        }
        s.last_activity = Instant::now();
    }
    h.wake.notify_all();
    Ok(())
}

/// Smooth ease-out cubic curve (`1 - (1 - t)^3`) shared by both overlay and real mouse glides.
pub fn ease_out_cubic(t: f32) -> f32 {
    let clamped = t.clamp(0.0, 1.0);
    let inv = 1.0 - clamped;
    1.0 - inv * inv * inv
}

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn run_overlay_thread() {
    let h = hub();
    unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        let class_name: Vec<u16> = "SkycraftCursorOverlayClass\0".encode_utf16().collect();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(overlay_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class_name.as_ptr(),
            hIconSm: std::ptr::null_mut(),
        };
        let _ = RegisterClassExW(&wc);

        let ex_style = WS_EX_LAYERED
            | WS_EX_TRANSPARENT
            | WS_EX_TOPMOST
            | WS_EX_TOOLWINDOW
            | WS_EX_NOACTIVATE;
        let hwnd = CreateWindowExW(
            ex_style,
            class_name.as_ptr(),
            std::ptr::null(),
            WS_POPUP,
            0,
            0,
            CANVAS_W,
            CANVAS_H,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return;
        }

        // Hide overlay from screen capture (xcap / AI vision) while staying visible on monitor
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);

        let screen_dc = GetDC(std::ptr::null_mut());
        let mem_dc = CreateCompatibleDC(screen_dc);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: CANVAS_W,
                biHeight: -CANVAS_H, // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [std::mem::zeroed()],
        };

        let mut bits_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
        let dib = CreateDIBSection(
            mem_dc,
            &bmi,
            DIB_RGB_COLORS,
            &mut bits_ptr,
            std::ptr::null_mut(),
            0,
        );
        if dib.is_null() || bits_ptr.is_null() {
            DeleteDC(mem_dc);
            ReleaseDC(std::ptr::null_mut(), screen_dc);
            return;
        }
        let _old_obj = SelectObject(mem_dc, dib);

        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let win_size = SIZE {
            cx: CANVAS_W,
            cy: CANVAS_H,
        };
        let pt_src = POINT { x: 0, y: 0 };

        let mut is_shown = false;
        let start_epoch = Instant::now();

        loop {
            // Drain Win32 message queue so Windows never marks the window unresponsive
            let mut msg: MSG = std::mem::zeroed();
            while PeekMessageW(&mut msg, hwnd, 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            let snap = {
                let mut guard = h.state.lock().unwrap_or_else(|e| e.into_inner());
                if !guard.active {
                    if is_shown {
                        ShowWindow(hwnd, SW_HIDE);
                        is_shown = false;
                    }
                    let (g, _) = h
                        .wake
                        .wait_timeout(guard, Duration::from_millis(250))
                        .unwrap_or_else(|e| e.into_inner());
                    guard = g;
                }
                guard.clone()
            };

            if !snap.active {
                continue;
            }

            let now = Instant::now();
            let idle_ms = now.duration_since(snap.last_activity).as_millis() as u64;
            let global_alpha = if snap.typing || idle_ms <= IDLE_HIDE_MS {
                1.0
            } else if idle_ms < IDLE_HIDE_MS + FADE_OUT_MS {
                1.0 - (idle_ms - IDLE_HIDE_MS) as f32 / FADE_OUT_MS as f32
            } else {
                // Auto-hide after fade-out completes (0% CPU when idle)
                let mut s = h.state.lock().unwrap_or_else(|e| e.into_inner());
                if now.duration_since(s.last_activity).as_millis() as u64
                    >= IDLE_HIDE_MS + FADE_OUT_MS
                    && !s.typing
                {
                    s.active = false;
                }
                if is_shown {
                    ShowWindow(hwnd, SW_HIDE);
                    is_shown = false;
                }
                continue;
            };

            let pixels = std::slice::from_raw_parts_mut(
                bits_ptr as *mut u8,
                (CANVAS_W * CANVAS_H * 4) as usize,
            );
            render_overlay_frame(
                pixels,
                CANVAS_W as usize,
                CANVAS_H as usize,
                &snap,
                now,
                start_epoch.elapsed().as_secs_f32(),
                global_alpha,
            );

            let pt_dst = POINT {
                x: snap.x - HOTSPOT_X,
                y: snap.y - HOTSPOT_Y,
            };

            if !is_shown {
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
                is_shown = true;
            }

            UpdateLayeredWindow(
                hwnd,
                screen_dc,
                &pt_dst,
                &win_size,
                mem_dc,
                &pt_src,
                0,
                &blend,
                ULW_ALPHA,
            );

            std::thread::sleep(Duration::from_millis(16));
        }
    }
}

fn render_overlay_frame(
    buf: &mut [u8],
    w: usize,
    h: usize,
    state: &OverlayState,
    now: Instant,
    time_s: f32,
    global_alpha: f32,
) {
    buf.fill(0);
    let hx = HOTSPOT_X as f32;
    let hy = HOTSPOT_Y as f32;

    // 1. Expanding click ripple (primary + secondary wave for double-click)
    if let (Some(kind), Some(click_at)) = (state.click_kind, state.click_at) {
        let elapsed = now.duration_since(click_at).as_secs_f32();
        let (r_col, g_col, b_col) = match kind {
            ClickVisual::Right => (250u8, 175u8, 45u8),
            ClickVisual::Left | ClickVisual::Double => (56u8, 196u8, 255u8),
        };
        if elapsed < 0.44 {
            let p = ease_out_cubic(elapsed / 0.44);
            let radius = 6.0 + p * 38.0;
            let alpha = (1.0 - p).powf(1.3) * 0.90 * global_alpha;
            draw_ring(buf, w, h, hx, hy, radius, 2.8, r_col, g_col, b_col, alpha);
            // Soft inner flash on impact
            if elapsed < 0.14 {
                let flash = (1.0 - elapsed / 0.14) * 0.32 * global_alpha;
                draw_filled_circle(buf, w, h, hx, hy, 10.0 + p * 8.0, r_col, g_col, b_col, flash);
            }
        }
        if kind == ClickVisual::Double && elapsed > 0.10 && elapsed < 0.54 {
            let p2 = ease_out_cubic((elapsed - 0.10) / 0.44);
            let radius2 = 5.0 + p2 * 34.0;
            let alpha2 = (1.0 - p2).powf(1.3) * 0.85 * global_alpha;
            draw_ring(buf, w, h, hx, hy, radius2, 2.4, 150, 225, 255, alpha2);
        }
    }

    // 2. Cursor indicator: custom Skycraft arrow (UIA mode) OR subtle halo around real cursor
    if state.show_arrow {
        draw_skycraft_arrow(buf, w, h, hx, hy, global_alpha);
    } else {
        let pulse = 0.5 + 0.5 * (time_s * 5.0).sin();
        draw_ring(
            buf,
            w,
            h,
            hx,
            hy,
            11.0 + pulse * 1.8,
            1.8,
            56,
            196,
            255,
            0.65 * global_alpha,
        );
    }

    // 3. Floating glassmorphic pill badge ("Skycraft" or "Digitando • • •")
    let pill_x = 76.0_f32;
    let pill_y = 66.0_f32;
    let pill_h = 28.0_f32;
    let (label, pill_w, dot_rgb) = if state.typing {
        ("Digitando", 174.0_f32, (52u8, 211u8, 153u8))
    } else {
        ("Skycraft", 132.0_f32, (56u8, 196u8, 255u8))
    };

    // Pill shadow + dark glass body + crisp cyan/emerald rim
    draw_rounded_rect(
        buf,
        w,
        h,
        pill_x + 1.5,
        pill_y + 2.5,
        pill_w,
        pill_h,
        14.0,
        0,
        0,
        0,
        0.35 * global_alpha,
    );
    draw_rounded_rect(
        buf,
        w,
        h,
        pill_x,
        pill_y,
        pill_w,
        pill_h,
        14.0,
        14,
        20,
        32,
        0.90 * global_alpha,
    );
    draw_rounded_rect_border(
        buf,
        w,
        h,
        pill_x,
        pill_y,
        pill_w,
        pill_h,
        14.0,
        1.4,
        dot_rgb.0,
        dot_rgb.1,
        dot_rgb.2,
        0.75 * global_alpha,
    );

    // Status LED dot inside pill
    let dot_pulse = 0.72 + 0.28 * (time_s * 6.5).sin();
    draw_filled_circle(
        buf,
        w,
        h,
        pill_x + 14.0,
        pill_y + pill_h * 0.5,
        4.0,
        dot_rgb.0,
        dot_rgb.1,
        dot_rgb.2,
        dot_pulse * global_alpha,
    );

    // Crisp 2x pixel text inside pill
    draw_text_2x(
        buf,
        w,
        h,
        (pill_x + 25.0) as i32,
        (pill_y + 7.0) as i32,
        label,
        242,
        248,
        255,
        global_alpha,
    );

    // Animated bouncing dots when typing
    if state.typing {
        let base_x = pill_x + 138.0;
        let base_y = pill_y + 16.0;
        for i in 0..3 {
            let phase = (time_s * 7.5 - i as f32 * 0.65).sin().max(0.0);
            let dy = -phase * 4.0;
            draw_filled_circle(
                buf,
                w,
                h,
                base_x + i as f32 * 9.5,
                base_y + dy,
                2.4,
                110,
                240,
                195,
                (0.55 + 0.45 * phase) * global_alpha,
            );
        }
    }
}

fn draw_skycraft_arrow(buf: &mut [u8], w: usize, h: usize, hx: f32, hy: f32, alpha: f32) {
    // Sleek custom Skycraft arrow polygon with tip at (hx, hy)
    let poly: [(f32, f32); 7] = [
        (hx, hy),
        (hx, hy + 23.0),
        (hx + 5.6, hy + 17.2),
        (hx + 10.2, hy + 26.2),
        (hx + 13.8, hy + 24.4),
        (hx + 9.2, hy + 15.6),
        (hx + 17.4, hy + 15.0),
    ];

    let min_x = ((hx - 6.0).floor().max(0.0) as usize).min(w);
    let max_x = ((hx + 24.0).ceil().max(0.0) as usize).min(w);
    let min_y = ((hy - 6.0).floor().max(0.0) as usize).min(h);
    let max_y = ((hy + 32.0).ceil().max(0.0) as usize).min(h);

    for py in min_y..max_y {
        for px in min_x..max_x {
            let fx = px as f32 + 0.5;
            let fy = py as f32 + 0.5;

            // Soft drop shadow
            let sd_shadow = polygon_sdf(fx - 1.5, fy - 2.2, &poly);
            if sd_shadow < 3.5 {
                let sa = ((3.5 - sd_shadow) / 4.5).clamp(0.0, 1.0) * 0.35 * alpha;
                blend_pixel(buf, w, px, py, 0, 0, 0, sa);
            }

            // Crisp white outline (2.0px outside polygon)
            let sd = polygon_sdf(fx, fy, &poly);
            if sd < 2.2 {
                let border_cov = (2.2 - sd).clamp(0.0, 1.0);
                blend_pixel(buf, w, px, py, 255, 255, 255, border_cov * alpha);
            }

            // Vibrant Skycraft sky-cyan gradient fill inside polygon
            if sd < 0.6 {
                let fill_cov = (0.6 - sd).clamp(0.0, 1.0);
                let grad = ((fy - hy) / 26.0).clamp(0.0, 1.0);
                let r = (38.0 * (1.0 - grad) + 20.0 * grad) as u8;
                let g = (195.0 * (1.0 - grad) + 145.0 * grad) as u8;
                let b = (255.0 * (1.0 - grad) + 245.0 * grad) as u8;
                blend_pixel(buf, w, px, py, r, g, b, fill_cov * alpha);
            }
        }
    }
}

/// Signed distance to a closed polygon (< 0 inside, > 0 outside).
fn polygon_sdf(px: f32, py: f32, poly: &[(f32, f32)]) -> f32 {
    let n = poly.len();
    let mut min_dist_sq = f32::MAX;
    let mut inside = false;
    let mut j = n - 1;
    for i in 0..n {
        let (ax, ay) = poly[i];
        let (bx, by) = poly[j];

        // Segment distance
        let ex = bx - ax;
        let ey = by - ay;
        let wx = px - ax;
        let wy = py - ay;
        let denom = ex * ex + ey * ey;
        let t = if denom > 1e-6 {
            ((wx * ex + wy * ey) / denom).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let dx = wx - ex * t;
        let dy = wy - ey * t;
        let d2 = dx * dx + dy * dy;
        if d2 < min_dist_sq {
            min_dist_sq = d2;
        }

        // Ray-cast parity
        if ((ay > py) != (by > py)) && (px < (bx - ax) * (py - ay) / (by - ay) + ax) {
            inside = !inside;
        }
        j = i;
    }
    let dist = min_dist_sq.sqrt();
    if inside { -dist } else { dist }
}

#[allow(clippy::too_many_arguments)]
fn draw_ring(
    buf: &mut [u8],
    w: usize,
    h: usize,
    cx: f32,
    cy: f32,
    radius: f32,
    thickness: f32,
    r: u8,
    g: u8,
    b: u8,
    alpha: f32,
) {
    if alpha <= 0.004 {
        return;
    }
    let pad = radius + thickness + 2.0;
    let x0 = ((cx - pad).floor().max(0.0) as usize).min(w);
    let x1 = ((cx + pad).ceil().max(0.0) as usize).min(w);
    let y0 = ((cy - pad).floor().max(0.0) as usize).min(h);
    let y1 = ((cy + pad).ceil().max(0.0) as usize).min(h);
    let half = thickness * 0.5;

    for py in y0..y1 {
        for px in x0..x1 {
            let dx = px as f32 + 0.5 - cx;
            let dy = py as f32 + 0.5 - cy;
            let dist = (dx * dx + dy * dy).sqrt();
            let edge = (dist - radius).abs() - half;
            if edge < 1.2 {
                let cov = (1.2 - edge).clamp(0.0, 1.0);
                blend_pixel(buf, w, px, py, r, g, b, cov * alpha);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_filled_circle(
    buf: &mut [u8],
    w: usize,
    h: usize,
    cx: f32,
    cy: f32,
    radius: f32,
    r: u8,
    g: u8,
    b: u8,
    alpha: f32,
) {
    if alpha <= 0.004 {
        return;
    }
    let pad = radius + 2.0;
    let x0 = ((cx - pad).floor().max(0.0) as usize).min(w);
    let x1 = ((cx + pad).ceil().max(0.0) as usize).min(w);
    let y0 = ((cy - pad).floor().max(0.0) as usize).min(h);
    let y1 = ((cy + pad).ceil().max(0.0) as usize).min(h);

    for py in y0..y1 {
        for px in x0..x1 {
            let dx = px as f32 + 0.5 - cx;
            let dy = py as f32 + 0.5 - cy;
            let sd = (dx * dx + dy * dy).sqrt() - radius;
            if sd < 1.0 {
                let cov = (1.0 - sd).clamp(0.0, 1.0);
                blend_pixel(buf, w, px, py, r, g, b, cov * alpha);
            }
        }
    }
}

fn rounded_rect_sdf(px: f32, py: f32, rx: f32, ry: f32, rw: f32, rh: f32, rad: f32) -> f32 {
    let cx = rx + rw * 0.5;
    let cy = ry + rh * 0.5;
    let hx = rw * 0.5 - rad;
    let hy = rh * 0.5 - rad;
    let dx = (px - cx).abs() - hx;
    let dy = (py - cy).abs() - hy;
    let outside = (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt();
    let inside = dx.max(dy).min(0.0);
    outside + inside - rad
}

#[allow(clippy::too_many_arguments)]
fn draw_rounded_rect(
    buf: &mut [u8],
    w: usize,
    h: usize,
    rx: f32,
    ry: f32,
    rw: f32,
    rh: f32,
    rad: f32,
    r: u8,
    g: u8,
    b: u8,
    alpha: f32,
) {
    let x0 = ((rx - 2.0).floor().max(0.0) as usize).min(w);
    let x1 = ((rx + rw + 2.0).ceil().max(0.0) as usize).min(w);
    let y0 = ((ry - 2.0).floor().max(0.0) as usize).min(h);
    let y1 = ((ry + rh + 2.0).ceil().max(0.0) as usize).min(h);

    for py in y0..y1 {
        for px in x0..x1 {
            let sd = rounded_rect_sdf(px as f32 + 0.5, py as f32 + 0.5, rx, ry, rw, rh, rad);
            if sd < 1.0 {
                let cov = (1.0 - sd).clamp(0.0, 1.0);
                blend_pixel(buf, w, px, py, r, g, b, cov * alpha);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_rounded_rect_border(
    buf: &mut [u8],
    w: usize,
    h: usize,
    rx: f32,
    ry: f32,
    rw: f32,
    rh: f32,
    rad: f32,
    thickness: f32,
    r: u8,
    g: u8,
    b: u8,
    alpha: f32,
) {
    let x0 = ((rx - 3.0).floor().max(0.0) as usize).min(w);
    let x1 = ((rx + rw + 3.0).ceil().max(0.0) as usize).min(w);
    let y0 = ((ry - 3.0).floor().max(0.0) as usize).min(h);
    let y1 = ((ry + rh + 3.0).ceil().max(0.0) as usize).min(h);
    let half = thickness * 0.5;

    for py in y0..y1 {
        for px in x0..x1 {
            let sd = rounded_rect_sdf(px as f32 + 0.5, py as f32 + 0.5, rx, ry, rw, rh, rad);
            let edge = sd.abs() - half;
            if edge < 1.0 {
                let cov = (1.0 - edge).clamp(0.0, 1.0);
                blend_pixel(buf, w, px, py, r, g, b, cov * alpha);
            }
        }
    }
}

/// Premultiplied BGRA alpha-over blending (required by Win32 `UpdateLayeredWindow`).
#[allow(clippy::too_many_arguments)]
fn blend_pixel(buf: &mut [u8], w: usize, x: usize, y: usize, r: u8, g: u8, b: u8, alpha: f32) {
    let sa = alpha.clamp(0.0, 1.0);
    if sa <= 0.001 {
        return;
    }
    let idx = (y * w + x) * 4;
    let db = buf[idx] as f32 / 255.0;
    let dg = buf[idx + 1] as f32 / 255.0;
    let dr = buf[idx + 2] as f32 / 255.0;
    let da = buf[idx + 3] as f32 / 255.0;

    let inv = 1.0 - sa;
    let out_b = (b as f32 / 255.0) * sa + db * inv;
    let out_g = (g as f32 / 255.0) * sa + dg * inv;
    let out_r = (r as f32 / 255.0) * sa + dr * inv;
    let out_a = sa + da * inv;

    buf[idx] = (out_b.clamp(0.0, 1.0) * 255.0).round() as u8;
    buf[idx + 1] = (out_g.clamp(0.0, 1.0) * 255.0).round() as u8;
    buf[idx + 2] = (out_r.clamp(0.0, 1.0) * 255.0).round() as u8;
    buf[idx + 3] = (out_a.clamp(0.0, 1.0) * 255.0).round() as u8;
}

/// Crisp 5x7 bitmap glyphs scaled 2x for `"Skycraft"` and `"Digitando"`.
#[allow(clippy::too_many_arguments)]
fn draw_text_2x(
    buf: &mut [u8],
    w: usize,
    h: usize,
    mut x: i32,
    y: i32,
    text: &str,
    r: u8,
    g: u8,
    b: u8,
    alpha: f32,
) {
    for ch in text.chars() {
        let glyph = glyph_5x7(ch);
        for (row, &bits) in glyph.iter().enumerate() {
            for col in 0..5 {
                if (bits & (1 << (4 - col))) != 0 {
                    for sy in 0..2 {
                        for sx in 0..2 {
                            let px = x + col * 2 + sx;
                            let py = y + (row as i32) * 2 + sy;
                            if px >= 0 && py >= 0 && (px as usize) < w && (py as usize) < h {
                                blend_pixel(buf, w, px as usize, py as usize, r, g, b, alpha);
                            }
                        }
                    }
                }
            }
        }
        x += 12;
    }
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        'S' => [0b01110, 0b10001, 0b10000, 0b01110, 0b00001, 0b10001, 0b01110],
        'D' => [0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110],
        'a' => [0b00000, 0b00000, 0b01110, 0b00001, 0b01111, 0b10001, 0b01111],
        'c' => [0b00000, 0b00000, 0b01110, 0b10000, 0b10000, 0b10001, 0b01110],
        'd' => [0b00001, 0b00001, 0b01111, 0b10001, 0b10001, 0b10001, 0b01111],
        'f' => [0b00110, 0b01001, 0b01000, 0b11100, 0b01000, 0b01000, 0b01000],
        'g' => [0b00000, 0b01111, 0b10001, 0b10001, 0b01111, 0b00001, 0b01110],
        'i' => [0b00100, 0b00000, 0b01100, 0b00100, 0b00100, 0b00100, 0b01110],
        'k' => [0b10000, 0b10000, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010],
        'n' => [0b00000, 0b00000, 0b10110, 0b11001, 0b10001, 0b10001, 0b10001],
        'o' => [0b00000, 0b00000, 0b01110, 0b10001, 0b10001, 0b10001, 0b01110],
        'r' => [0b00000, 0b00000, 0b10110, 0b11001, 0b10000, 0b10000, 0b10000],
        't' => [0b01000, 0b01000, 0b11100, 0b01000, 0b01000, 0b01001, 0b00110],
        'y' => [0b00000, 0b00000, 0b10001, 0b10001, 0b01111, 0b00001, 0b01110],
        _ => [0; 7],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ease_out_cubic_bounds_and_monotonic() {
        assert_eq!(ease_out_cubic(0.0), 0.0);
        assert_eq!(ease_out_cubic(1.0), 1.0);
        assert!(ease_out_cubic(0.5) > 0.5);
        assert!(ease_out_cubic(0.25) < ease_out_cubic(0.75));
    }

    #[test]
    fn render_overlay_frame_draws_arrow_and_badge_without_panic() {
        let mut buf = vec![0u8; (CANVAS_W * CANVAS_H * 4) as usize];
        let now = Instant::now();
        let state = OverlayState {
            active: true,
            x: 200,
            y: 200,
            show_arrow: true,
            typing: true,
            click_kind: Some(ClickVisual::Double),
            click_at: Some(now),
            last_activity: now,
        };
        render_overlay_frame(&mut buf, CANVAS_W as usize, CANVAS_H as usize, &state, now, 0.2, 1.0);
        // Must have non-zero premultiplied alpha pixels
        let non_zero = buf.as_chunks::<4>().0.iter().filter(|px| px[3] > 0).count();
        assert!(non_zero > 500);
    }
}
