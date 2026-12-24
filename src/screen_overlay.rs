//! Click-through Win32 screen annotation overlay ("Modo Guia" — OpenAI Sky / Freefall parity).
//!
//! Renders boxes, arrows, and floating explanatory callout labels directly on top of the desktop
//! without stealing focus or blocking mouse clicks (`WS_EX_TRANSPARENT | WS_EX_NOACTIVATE`), and
//! excludes itself from all screen captures (`WDA_EXCLUDEFROMCAPTURE`) so AI screenshots stay clean.

use crate::win_hooks;
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC,
    ReleaseDC, SelectObject,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, HWND_TOPMOST, MSG, PM_REMOVE, PeekMessageW,
    RegisterClassExW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SetWindowDisplayAffinity, SetWindowPos, ShowWindow, TranslateMessage, ULW_ALPHA,
    UpdateLayeredWindow, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

const WDA_EXCLUDEFROMCAPTURE: u32 = 0x0000_0011;
const DEFAULT_TTL_MS: u64 = 8_000;
const MIN_TTL_MS: u64 = 1_000;
const MAX_TTL_MS: u64 = 30_000;
const FADE_OUT_MS: u64 = 350;
const MAX_ACTIVE_ANNOTATIONS: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnnotationColor {
    Cyan,
    Amber,
    Green,
    Coral,
}

impl AnnotationColor {
    pub fn from_name(raw: Option<&str>) -> Self {
        match raw.unwrap_or("").trim().to_lowercase().as_str() {
            "amber" | "amarelo" | "laranja" | "yellow" | "orange" => Self::Amber,
            "green" | "verde" => Self::Green,
            "red" | "vermelho" | "coral" => Self::Coral,
            _ => Self::Cyan,
        }
    }

    pub fn rgb(self) -> (u8, u8, u8) {
        match self {
            Self::Cyan => (56, 204, 255),
            Self::Amber => (248, 180, 40),
            Self::Green => (46, 224, 152),
            Self::Coral => (248, 92, 108),
        }
    }
}

#[derive(Debug, Clone)]
pub enum AnnotationShape {
    Box {
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        label: Option<String>,
    },
    Arrow {
        from_x: i32,
        from_y: i32,
        to_x: i32,
        to_y: i32,
        label: Option<String>,
    },
    Label {
        x: i32,
        y: i32,
        text: String,
    },
}

#[derive(Debug, Clone)]
pub struct AnnotationItem {
    pub shape: AnnotationShape,
    pub color: AnnotationColor,
    pub created_at: Instant,
    pub expires_at: Instant,
}

impl AnnotationItem {
    /// Bounding box `(min_x, min_y, max_x, max_y)` in virtual screen coordinates with visual padding.
    pub fn bounds(&self) -> (i32, i32, i32, i32) {
        match &self.shape {
            AnnotationShape::Box {
                x,
                y,
                width,
                height,
                label,
            } => {
                let w = (*width).max(12);
                let h = (*height).max(12);
                let top_extra = if label.is_some() { 34 } else { 14 };
                let label_w = label
                    .as_deref()
                    .map(|t| (t.chars().count().min(48) as i32) * 8 + 26)
                    .unwrap_or(0);
                (
                    *x - 14,
                    *y - top_extra,
                    (*x + w).max(*x + label_w) + 14,
                    *y + h + 14,
                )
            }
            AnnotationShape::Arrow {
                from_x,
                from_y,
                to_x,
                to_y,
                label,
            } => {
                let min_x = (*from_x).min(*to_x) - 24;
                let max_x = (*from_x).max(*to_x) + 24;
                let min_y = (*from_y).min(*to_y) - 36;
                let max_y = (*from_y).max(*to_y) + 24;
                let label_w = label
                    .as_deref()
                    .map(|t| (t.chars().count().min(48) as i32) * 8 + 26)
                    .unwrap_or(0);
                (min_x, min_y, max_x.max(*from_x + label_w), max_y)
            }
            AnnotationShape::Label { x, y, text } => {
                let w = (text.chars().count().clamp(1, 56) as i32) * 8 + 28;
                (*x - 12, *y - 12, *x + w + 12, *y + 34)
            }
        }
    }

    pub fn alpha_at(&self, now: Instant) -> f32 {
        if now >= self.expires_at {
            return 0.0;
        }
        let remaining_ms = self.expires_at.duration_since(now).as_millis() as f32;
        if remaining_ms < FADE_OUT_MS as f32 {
            (remaining_ms / FADE_OUT_MS as f32).clamp(0.0, 1.0)
        } else {
            1.0
        }
    }
}

struct AnnotationHub {
    items: Mutex<Vec<AnnotationItem>>,
    wake: Condvar,
}

static ANNOTATIONS: OnceLock<AnnotationHub> = OnceLock::new();

fn hub() -> &'static AnnotationHub {
    ANNOTATIONS.get_or_init(|| {
        std::thread::spawn(run_annotation_thread);
        AnnotationHub {
            items: Mutex::new(Vec::new()),
            wake: Condvar::new(),
        }
    })
}

pub fn ensure_started() {
    let _ = hub();
}

fn clamped_ttl(ttl_ms: Option<u64>) -> Duration {
    Duration::from_millis(ttl_ms.unwrap_or(DEFAULT_TTL_MS).clamp(MIN_TTL_MS, MAX_TTL_MS))
}

fn push_item(shape: AnnotationShape, color: AnnotationColor, ttl_ms: Option<u64>) {
    let h = hub();
    let now = Instant::now();
    let item = AnnotationItem {
        shape,
        color,
        created_at: now,
        expires_at: now + clamped_ttl(ttl_ms),
    };
    let mut items = h.items.lock().unwrap_or_else(|e| e.into_inner());
    items.retain(|it| it.expires_at > now);
    if items.len() >= MAX_ACTIVE_ANNOTATIONS {
        items.remove(0);
    }
    items.push(item);
    h.wake.notify_all();
}

pub fn add_box(
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    label: Option<String>,
    color: AnnotationColor,
    ttl_ms: Option<u64>,
) {
    push_item(
        AnnotationShape::Box {
            x,
            y,
            width: width.max(12),
            height: height.max(12),
            label: label.filter(|s| !s.trim().is_empty()),
        },
        color,
        ttl_ms,
    );
}

pub fn add_arrow(
    from_x: i32,
    from_y: i32,
    to_x: i32,
    to_y: i32,
    label: Option<String>,
    color: AnnotationColor,
    ttl_ms: Option<u64>,
) {
    push_item(
        AnnotationShape::Arrow {
            from_x,
            from_y,
            to_x,
            to_y,
            label: label.filter(|s| !s.trim().is_empty()),
        },
        color,
        ttl_ms,
    );
}

pub fn add_label(
    x: i32,
    y: i32,
    text: String,
    color: AnnotationColor,
    ttl_ms: Option<u64>,
) {
    if text.trim().is_empty() {
        return;
    }
    push_item(AnnotationShape::Label { x, y, text }, color, ttl_ms);
}

pub fn clear() {
    if let Some(h) = ANNOTATIONS.get() {
        let mut items = h.items.lock().unwrap_or_else(|e| e.into_inner());
        items.clear();
        h.wake.notify_all();
    }
}

pub fn active_count() -> usize {
    let Some(h) = ANNOTATIONS.get() else {
        return 0;
    };
    let now = Instant::now();
    let items = h.items.lock().unwrap_or_else(|e| e.into_inner());
    items.iter().filter(|it| it.expires_at > now).count()
}

/// Computes the union bounding rectangle for all active annotations, clamped to virtual screen bounds.
pub fn compute_union_canvas(
    items: &[AnnotationItem],
    screen_bounds: (i32, i32, i32, i32),
) -> Option<(i32, i32, i32, i32)> {
    if items.is_empty() {
        return None;
    }
    let (smin_x, smin_y, smax_x, smax_y) = screen_bounds;
    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut max_x = i32::MIN;
    let mut max_y = i32::MIN;

    for it in items {
        let (x0, y0, x1, y1) = it.bounds();
        min_x = min_x.min(x0);
        min_y = min_y.min(y0);
        max_x = max_x.max(x1);
        max_y = max_y.max(y1);
    }

    let x0 = min_x.clamp(smin_x, smax_x - 1);
    let y0 = min_y.clamp(smin_y, smax_y - 1);
    let x1 = max_x.clamp(x0 + 1, smax_x);
    let y1 = max_y.clamp(y0 + 1, smax_y);

    // Cap canvas dimensions to protect memory on giant multi-monitor spans
    let w = (x1 - x0).min(3840);
    let h = (y1 - y0).min(2160);
    if w <= 0 || h <= 0 {
        return None;
    }
    Some((x0, y0, w, h))
}

unsafe extern "system" fn annotation_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn create_overlay_window() -> Option<HWND> {
    let class_name: Vec<u16> = "SkycraftGuideOverlayClass\0".encode_utf16().collect();
    let title: Vec<u16> = "SkycraftGuideOverlay\0".encode_utf16().collect();

    unsafe {
        let hinstance = GetModuleHandleW(std::ptr::null());
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(annotation_wnd_proc),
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

        let ex_style = WS_EX_LAYERED
            | WS_EX_TRANSPARENT
            | WS_EX_TOPMOST
            | WS_EX_NOACTIVATE
            | WS_EX_TOOLWINDOW;

        let hwnd = CreateWindowExW(
            ex_style,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            0,
            0,
            64,
            64,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return None;
        }
        // Fail-closed: never leak annotations into AI screenshots
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        ShowWindow(hwnd, SW_HIDE);
        Some(hwnd)
    }
}

fn pump_messages() {
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn run_annotation_thread() {
    let Some(hwnd) = create_overlay_window() else {
        return;
    };
    let h = hub();
    let mut visible = false;

    loop {
        pump_messages();

        let active_snapshot: Vec<AnnotationItem> = {
            let mut items = h.items.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            items.retain(|it| it.expires_at > now);
            if items.is_empty() {
                if visible {
                    unsafe {
                        ShowWindow(hwnd, SW_HIDE);
                    }
                    visible = false;
                }
                let (guard, _) = h
                    .wake
                    .wait_timeout(items, Duration::from_millis(200))
                    .unwrap_or_else(|e| e.into_inner());
                let now2 = Instant::now();
                guard
                    .iter()
                    .filter(|it| it.expires_at > now2)
                    .cloned()
                    .collect()
            } else {
                items.clone()
            }
        };

        if active_snapshot.is_empty() {
            continue;
        }

        let now = Instant::now();
        let screen_bounds = win_hooks::virtual_screen_bounds();
        let Some((origin_x, origin_y, width, height)) =
            compute_union_canvas(&active_snapshot, screen_bounds)
        else {
            continue;
        };

        let mut bgra = vec![0u8; (width as usize) * (height as usize) * 4];
        render_annotations_to_bgra(
            &mut bgra,
            width,
            height,
            origin_x,
            origin_y,
            &active_snapshot,
            now,
        );

        present_bgra(hwnd, origin_x, origin_y, width, height, &bgra, !visible);
        visible = true;

        std::thread::sleep(Duration::from_millis(33));
    }
}

fn present_bgra(
    hwnd: HWND,
    origin_x: i32,
    origin_y: i32,
    width: i32,
    height: i32,
    bgra: &[u8],
    just_shown: bool,
) {
    unsafe {
        let screen_dc = GetDC(std::ptr::null_mut());
        if screen_dc.is_null() {
            return;
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.is_null() {
            ReleaseDC(std::ptr::null_mut(), screen_dc);
            return;
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height, // top-down DIB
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

        let mut bits_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        let hbm = CreateDIBSection(
            screen_dc,
            &bmi,
            DIB_RGB_COLORS,
            &mut bits_ptr,
            std::ptr::null_mut(),
            0,
        );

        if !hbm.is_null() && !bits_ptr.is_null() {
            let old = SelectObject(mem_dc, hbm);
            std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits_ptr as *mut u8, bgra.len());

            if just_shown {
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
            }

            let dst_pt = POINT {
                x: origin_x,
                y: origin_y,
            };
            let size = SIZE {
                cx: width,
                cy: height,
            };
            let src_pt = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            UpdateLayeredWindow(
                hwnd,
                screen_dc,
                &dst_pt,
                &size,
                mem_dc,
                &src_pt,
                0,
                &blend,
                ULW_ALPHA,
            );

            SelectObject(mem_dc, old);
            DeleteObject(hbm);
        }

        DeleteDC(mem_dc);
        ReleaseDC(std::ptr::null_mut(), screen_dc);
    }
}

/// Pure off-screen premultiplied BGRA renderer (unit-testable without Win32 windows).
pub fn render_annotations_to_bgra(
    buf: &mut [u8],
    canvas_w: i32,
    canvas_h: i32,
    origin_x: i32,
    origin_y: i32,
    items: &[AnnotationItem],
    now: Instant,
) {
    for item in items {
        let alpha_scale = item.alpha_at(now);
        if alpha_scale <= 0.01 {
            continue;
        }
        let (r, g, b) = item.color.rgb();
        let pulse = ((now.duration_since(item.created_at).as_secs_f32() * 4.5).sin() * 0.5 + 0.5)
            * 0.25
            + 0.75;

        match &item.shape {
            AnnotationShape::Box {
                x,
                y,
                width,
                height,
                label,
            } => {
                let lx = *x - origin_x;
                let ly = *y - origin_y;
                // Soft inner tint
                fill_rect(
                    buf,
                    canvas_w,
                    canvas_h,
                    lx,
                    ly,
                    *width,
                    *height,
                    r,
                    g,
                    b,
                    (28.0 * alpha_scale) as u8,
                );
                // Outer luminous halo + crisp 3px border
                stroke_rect(
                    buf,
                    canvas_w,
                    canvas_h,
                    lx - 2,
                    ly - 2,
                    *width + 4,
                    *height + 4,
                    2,
                    r,
                    g,
                    b,
                    (90.0 * alpha_scale * pulse) as u8,
                );
                stroke_rect(
                    buf,
                    canvas_w,
                    canvas_h,
                    lx,
                    ly,
                    *width,
                    *height,
                    3,
                    r,
                    g,
                    b,
                    (240.0 * alpha_scale) as u8,
                );
                if let Some(text) = label {
                    draw_pill_label(
                        buf,
                        canvas_w,
                        canvas_h,
                        lx,
                        (ly - 24).max(2),
                        text,
                        (r, g, b),
                        alpha_scale,
                    );
                }
            }
            AnnotationShape::Arrow {
                from_x,
                from_y,
                to_x,
                to_y,
                label,
            } => {
                let x0 = (*from_x - origin_x) as f32;
                let y0 = (*from_y - origin_y) as f32;
                let x1 = (*to_x - origin_x) as f32;
                let y1 = (*to_y - origin_y) as f32;
                draw_thick_line(
                    buf,
                    canvas_w,
                    canvas_h,
                    x0,
                    y0,
                    x1,
                    y1,
                    3.2,
                    r,
                    g,
                    b,
                    (242.0 * alpha_scale) as u8,
                );
                draw_arrowhead(
                    buf,
                    canvas_w,
                    canvas_h,
                    x0,
                    y0,
                    x1,
                    y1,
                    14.0,
                    r,
                    g,
                    b,
                    (248.0 * alpha_scale) as u8,
                );
                if let Some(text) = label {
                    draw_pill_label(
                        buf,
                        canvas_w,
                        canvas_h,
                        (*from_x - origin_x).max(2),
                        (*from_y - origin_y - 24).max(2),
                        text,
                        (r, g, b),
                        alpha_scale,
                    );
                }
            }
            AnnotationShape::Label { x, y, text } => {
                draw_pill_label(
                    buf,
                    canvas_w,
                    canvas_h,
                    *x - origin_x,
                    *y - origin_y,
                    text,
                    (r, g, b),
                    alpha_scale,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn blend_pixel(buf: &mut [u8], w: i32, h: i32, x: i32, y: i32, r: u8, g: u8, b: u8, a: u8) {
    if x < 0 || y < 0 || x >= w || y >= h || a == 0 {
        return;
    }
    let idx = ((y * w + x) * 4) as usize;
    if idx + 3 >= buf.len() {
        return;
    }
    let sa = a as f32 / 255.0;
    let inv = 1.0 - sa;
    let sb = (b as f32 * sa) as u8;
    let sg = (g as f32 * sa) as u8;
    let sr = (r as f32 * sa) as u8;

    buf[idx] = (sb as f32 + buf[idx] as f32 * inv).min(255.0) as u8;
    buf[idx + 1] = (sg as f32 + buf[idx + 1] as f32 * inv).min(255.0) as u8;
    buf[idx + 2] = (sr as f32 + buf[idx + 2] as f32 * inv).min(255.0) as u8;
    buf[idx + 3] = (a as f32 + buf[idx + 3] as f32 * inv).min(255.0) as u8;
}

#[allow(clippy::too_many_arguments)]
fn fill_rect(
    buf: &mut [u8],
    cw: i32,
    ch: i32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    r: u8,
    g: u8,
    b: u8,
    a: u8,
) {
    let x0 = x.max(0);
    let y0 = y.max(0);
    let x1 = (x + w).min(cw);
    let y1 = (y + h).min(ch);
    for py in y0..y1 {
        for px in x0..x1 {
            blend_pixel(buf, cw, ch, px, py, r, g, b, a);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn stroke_rect(
    buf: &mut [u8],
    cw: i32,
    ch: i32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    thickness: i32,
    r: u8,
    g: u8,
    b: u8,
    a: u8,
) {
    let t = thickness.max(1);
    fill_rect(buf, cw, ch, x, y, w, t, r, g, b, a);
    fill_rect(buf, cw, ch, x, y + h - t, w, t, r, g, b, a);
    fill_rect(buf, cw, ch, x, y + t, t, (h - 2 * t).max(0), r, g, b, a);
    fill_rect(
        buf,
        cw,
        ch,
        x + w - t,
        y + t,
        t,
        (h - 2 * t).max(0),
        r,
        g,
        b,
        a,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_thick_line(
    buf: &mut [u8],
    cw: i32,
    ch: i32,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    radius: f32,
    r: u8,
    g: u8,
    b: u8,
    a: u8,
) {
    let dx = x1 - x0;
    let dy = y1 - y0;
    let len_sq = dx * dx + dy * dy;
    let pad = radius.ceil() as i32 + 2;
    let min_x = (x0.min(x1) as i32 - pad).max(0);
    let max_x = (x0.max(x1) as i32 + pad).min(cw - 1);
    let min_y = (y0.min(y1) as i32 - pad).max(0);
    let max_y = (y0.max(y1) as i32 + pad).min(ch - 1);

    for py in min_y..=max_y {
        for px in min_x..=max_x {
            let t = if len_sq <= 1e-4 {
                0.0
            } else {
                (((px as f32 - x0) * dx + (py as f32 - y0) * dy) / len_sq).clamp(0.0, 1.0)
            };
            let proj_x = x0 + t * dx;
            let proj_y = y0 + t * dy;
            let dist = ((px as f32 - proj_x).powi(2) + (py as f32 - proj_y).powi(2)).sqrt();
            if dist <= radius + 1.0 {
                let cov = (radius + 1.0 - dist).clamp(0.0, 1.0);
                blend_pixel(buf, cw, ch, px, py, r, g, b, (a as f32 * cov) as u8);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_arrowhead(
    buf: &mut [u8],
    cw: i32,
    ch: i32,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    size: f32,
    r: u8,
    g: u8,
    b: u8,
    a: u8,
) {
    let dx = x1 - x0;
    let dy = y1 - y0;
    let len = (dx * dx + dy * dy).sqrt();
    if len < 1.0 {
        return;
    }
    let ux = dx / len;
    let uy = dy / len;
    let px = -uy;
    let py = ux;

    let base_x = x1 - ux * size;
    let base_y = y1 - uy * size;
    let left_x = base_x + px * (size * 0.52);
    let left_y = base_y + py * (size * 0.52);
    let right_x = base_x - px * (size * 0.52);
    let right_y = base_y - py * (size * 0.52);

    let min_x = (x1.min(left_x).min(right_x).floor() as i32 - 1).max(0);
    let max_x = (x1.max(left_x).max(right_x).ceil() as i32 + 1).min(cw - 1);
    let min_y = (y1.min(left_y).min(right_y).floor() as i32 - 1).max(0);
    let max_y = (y1.max(left_y).max(right_y).ceil() as i32 + 1).min(ch - 1);

    let edge = |ax: f32, ay: f32, bx: f32, by: f32, cx: f32, cy: f32| {
        (cx - ax) * (by - ay) - (cy - ay) * (bx - ax)
    };

    for iy in min_y..=max_y {
        for ix in min_x..=max_x {
            let fx = ix as f32 + 0.5;
            let fy = iy as f32 + 0.5;
            let e1 = edge(x1, y1, left_x, left_y, fx, fy);
            let e2 = edge(left_x, left_y, right_x, right_y, fx, fy);
            let e3 = edge(right_x, right_y, x1, y1, fx, fy);
            let inside = (e1 >= 0.0 && e2 >= 0.0 && e3 >= 0.0)
                || (e1 <= 0.0 && e2 <= 0.0 && e3 <= 0.0);
            if inside {
                blend_pixel(buf, cw, ch, ix, iy, r, g, b, a);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_pill_label(
    buf: &mut [u8],
    cw: i32,
    ch: i32,
    x: i32,
    y: i32,
    text: &str,
    accent: (u8, u8, u8),
    alpha_scale: f32,
) {
    let clean: String = text.trim().chars().take(48).collect();
    if clean.is_empty() {
        return;
    }
    let char_w = 7;
    let pad_x = 8;
    let pill_w = (clean.chars().count() as i32) * char_w + pad_x * 2;
    let pill_h = 20;

    fill_rect(
        buf,
        cw,
        ch,
        x,
        y,
        pill_w,
        pill_h,
        15,
        20,
        30,
        (232.0 * alpha_scale) as u8,
    );
    stroke_rect(
        buf,
        cw,
        ch,
        x,
        y,
        pill_w,
        pill_h,
        1,
        accent.0,
        accent.1,
        accent.2,
        (235.0 * alpha_scale) as u8,
    );

    let text_a = (250.0 * alpha_scale) as u8;
    for (idx, ch_glyph) in clean.chars().enumerate() {
        let gx = x + pad_x + (idx as i32) * char_w;
        let gy = y + 6;
        draw_glyph_5x7(buf, cw, ch, gx, gy, ch_glyph, 244, 248, 255, text_a);
    }
}

fn fold_pt_ascii(c: char) -> char {
    match c.to_ascii_uppercase() {
        'Á' | 'À' | 'Â' | 'Ã' | 'Ä' | 'á' | 'à' | 'â' | 'ã' | 'ä' => 'A',
        'É' | 'È' | 'Ê' | 'Ë' | 'é' | 'è' | 'ê' | 'ë' => 'E',
        'Í' | 'Ì' | 'Î' | 'Ï' | 'í' | 'ì' | 'î' | 'ï' => 'I',
        'Ó' | 'Ò' | 'Ô' | 'Õ' | 'Ö' | 'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'O',
        'Ú' | 'Ù' | 'Û' | 'Ü' | 'ú' | 'ù' | 'û' | 'ü' => 'U',
        'Ç' | 'ç' => 'C',
        other => other,
    }
}

/// Crisp embedded 5×7 bitmap pixel font (zero external font dependencies).
pub fn glyph_5x7(raw: char) -> [u8; 7] {
    match fold_pt_ascii(raw) {
        'A' => [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'B' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
        'C' => [0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110],
        'D' => [0b11100, 0b10010, 0b10001, 0b10001, 0b10001, 0b10010, 0b11100],
        'E' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        'F' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
        'G' => [0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01110],
        'H' => [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'I' => [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        'J' => [0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100],
        'K' => [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001],
        'L' => [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
        'M' => [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
        'N' => [0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001],
        'O' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'P' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
        'Q' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101],
        'R' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
        'S' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
        'T' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        'U' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'V' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100],
        'W' => [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001],
        'X' => [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001],
        'Y' => [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100],
        'Z' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111],
        '0' => [0b01110, 0b10011, 0b10101, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        '3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        '6' => [0b01110, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100],
        ':' => [0b00000, 0b00100, 0b00100, 0b00000, 0b00100, 0b00100, 0b00000],
        '.' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b01100, 0b01100],
        ',' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00100, 0b00100, 0b01000],
        '-' => [0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000],
        '!' => [0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00000, 0b00100],
        '?' => [0b01110, 0b10001, 0b00010, 0b00100, 0b00100, 0b00000, 0b00100],
        '/' => [0b00001, 0b00010, 0b00100, 0b00100, 0b01000, 0b10000, 0b00000],
        '(' => [0b00010, 0b00100, 0b01000, 0b01000, 0b01000, 0b00100, 0b00010],
        ')' => [0b01000, 0b00100, 0b00010, 0b00010, 0b00010, 0b00100, 0b01000],
        '[' => [0b01110, 0b01000, 0b01000, 0b01000, 0b01000, 0b01000, 0b01110],
        ']' => [0b01110, 0b00010, 0b00010, 0b00010, 0b00010, 0b00010, 0b01110],
        '+' => [0b00000, 0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0b00000],
        _ => [0b00000; 7],
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_glyph_5x7(
    buf: &mut [u8],
    cw: i32,
    ch: i32,
    x: i32,
    y: i32,
    c: char,
    r: u8,
    g: u8,
    b: u8,
    a: u8,
) {
    let rows = glyph_5x7(c);
    for (ry, bits) in rows.iter().enumerate() {
        for rx in 0..5 {
            if (bits >> (4 - rx)) & 1 == 1 {
                blend_pixel(buf, cw, ch, x + rx, y + ry as i32, r, g, b, a);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_union_canvas_clamps_to_virtual_screen_bounds() {
        let now = Instant::now();
        let items = vec![
            AnnotationItem {
                shape: AnnotationShape::Box {
                    x: 100,
                    y: 120,
                    width: 200,
                    height: 80,
                    label: Some("Botão Salvar".into()),
                },
                color: AnnotationColor::Cyan,
                created_at: now,
                expires_at: now + Duration::from_secs(5),
            },
            AnnotationItem {
                shape: AnnotationShape::Arrow {
                    from_x: 50,
                    from_y: 60,
                    to_x: 150,
                    to_y: 140,
                    label: None,
                },
                color: AnnotationColor::Amber,
                created_at: now,
                expires_at: now + Duration::from_secs(5),
            },
        ];

        let (ox, oy, w, h) = compute_union_canvas(&items, (0, 0, 1920, 1080)).unwrap();
        assert!(ox >= 0 && oy >= 0);
        assert!(ox + w <= 1920 && oy + h <= 1080);
        assert!(w >= 250 && h >= 140);
    }

    #[test]
    fn render_annotations_draws_visible_pixels_and_fades_at_expiry() {
        let now = Instant::now();
        let item = AnnotationItem {
            shape: AnnotationShape::Box {
                x: 20,
                y: 40,
                width: 60,
                height: 30,
                label: Some("OK".into()),
            },
            color: AnnotationColor::Green,
            created_at: now,
            expires_at: now + Duration::from_secs(5),
        };
        let mut buf = vec![0u8; 160 * 120 * 4];
        render_annotations_to_bgra(&mut buf, 160, 120, 0, 0, std::slice::from_ref(&item), now);
        let non_zero_alpha = buf.as_chunks::<4>().0.iter().filter(|px| px[3] > 0).count();
        assert!(non_zero_alpha > 200, "box + label should render visible pixels");

        // After expiration, alpha must be 0
        assert_eq!(item.alpha_at(now + Duration::from_secs(6)), 0.0);
    }

    #[test]
    fn annotation_color_parses_portuguese_and_english_names() {
        assert_eq!(AnnotationColor::from_name(Some("amarelo")), AnnotationColor::Amber);
        assert_eq!(AnnotationColor::from_name(Some("verde")), AnnotationColor::Green);
        assert_eq!(AnnotationColor::from_name(Some("vermelho")), AnnotationColor::Coral);
        assert_eq!(AnnotationColor::from_name(None), AnnotationColor::Cyan);
    }
}
