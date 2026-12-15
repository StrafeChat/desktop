//! Strafe's own screen-share picker on Windows.
//!
//! WebView2's getDisplayMedia always shows the browser's "Choose what to share" dialog, and
//! nothing in WebView2 lets the app pick the source instead. So the picker is drawn by the
//! page from `screen_capture_sources` (screens and windows with previews), and the share
//! itself is captured here with Windows Graphics Capture: each frame is copied into a WebView2
//! shared buffer and posted to the page (`sharedbufferreceived`), which turns the frames into a
//! video track (MediaStreamTrackGenerator) and publishes it like any other screen share - so it
//! is end-to-end encrypted exactly the same way. Frames only ever go to the webview that asked.
//!
//! Elsewhere (macOS) the commands answer "unsupported" and the page keeps the system picker.

use serde::Serialize;
use std::sync::Mutex;

/// One thing that can be shared, for the page's picker.
#[derive(Serialize, Clone, Debug)]
pub struct CaptureSource {
    /// `monitor:<HMONITOR>` or `window:<HWND>`, handed back to `screen_capture_start`.
    pub id: String,
    pub name: String,
    /// `screen` or `window`.
    pub kind: &'static str,
    /// A small preview as a `data:image/bmp` URL; empty when Windows gave none.
    pub thumbnail: String,
}

/// The running capture, if any: how to stop it.
#[derive(Default)]
pub struct ScreenCapture(Mutex<Option<Box<dyn FnOnce() + Send>>>);

impl ScreenCapture {
    fn stop(&self) {
        let stop = self.0.lock().unwrap().take();
        if let Some(stop) = stop {
            stop();
        }
    }
}

/// Screens, then windows, with previews.
#[tauri::command]
pub async fn screen_capture_sources() -> Result<Vec<CaptureSource>, String> {
    #[cfg(windows)]
    {
        tauri::async_runtime::spawn_blocking(win::sources)
            .await
            .map_err(|e| e.to_string())?
    }
    #[cfg(not(windows))]
    {
        Err("unsupported".into())
    }
}

/// Start sharing `id` (from `screen_capture_sources`) to the calling webview, at most `fps`
/// frames a second and, when `max_height` is set, shrunk by whole steps toward it.
#[tauri::command]
pub async fn screen_capture_start(
    webview: tauri::Webview,
    state: tauri::State<'_, ScreenCapture>,
    id: String,
    fps: u32,
    max_height: u32,
) -> Result<(), String> {
    state.stop();
    #[cfg(windows)]
    {
        let stop = win::start(webview, &id, fps.clamp(1, 60), max_height)?;
        *state.0.lock().unwrap() = Some(stop);
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (webview, id, fps, max_height);
        Err("unsupported".into())
    }
}

/// Stop sharing. Harmless when nothing is being shared.
#[tauri::command]
pub async fn screen_capture_stop(state: tauri::State<'_, ScreenCapture>) -> Result<(), String> {
    state.stop();
    Ok(())
}

#[cfg(windows)]
mod win {
    use super::CaptureSource;
    use base64::Engine;
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use tauri::Emitter;
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2Environment12, ICoreWebView2SharedBuffer, ICoreWebView2_17,
        COREWEBVIEW2_SHARED_BUFFER_ACCESS_READ_ONLY,
    };
    use windows::core::{Interface, HSTRING};
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject,
        GdiFlush, GetDC, GetMonitorInfoW, ReleaseDC, SelectObject, SetStretchBltMode, StretchBlt,
        BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HALFTONE, HDC, HGDIOBJ, HMONITOR,
        MONITORINFO, SRCCOPY,
    };
    use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsIconic, IsWindow};
    use windows_capture::capture::{Context, GraphicsCaptureApiHandler};
    use windows_capture::frame::Frame;
    use windows_capture::graphics_capture_api::{GraphicsCaptureApi, InternalCaptureControl};
    use windows_capture::monitor::Monitor;
    use windows_capture::settings::{
        ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
        MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
    };
    use windows_capture::window::Window;

    const THUMB_W: i32 = 320;
    const THUMB_H: i32 = 180;
    /// Renders DirectComposition content (Chromium, UWP) instead of a black rectangle.
    const PW_RENDERFULLCONTENT: u32 = 2;
    /// Frames posted but not yet handled by the page; beyond this, frames are dropped rather
    /// than queued, so a busy page never falls behind the screen.
    const MAX_IN_FLIGHT: usize = 2;
    /// Shared buffers rotated through, so a frame is not overwritten while the page reads it.
    const POOL: usize = 3;

    pub fn sources() -> Result<Vec<CaptureSource>, String> {
        let own_pid = std::process::id();
        let mut out = Vec::new();
        let monitors = Monitor::enumerate().map_err(|e| e.to_string())?;
        for (i, m) in monitors.iter().enumerate() {
            let handle = m.as_raw_hmonitor();
            let name = m
                .name()
                .ok()
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| format!("Screen {}", i + 1));
            let thumbnail = unsafe { monitor_thumbnail(HMONITOR(handle)) }.unwrap_or_default();
            out.push(CaptureSource { id: format!("monitor:{}", handle as usize), name, kind: "screen", thumbnail });
        }
        for w in Window::enumerate().map_err(|e| e.to_string())? {
            let hwnd = HWND(w.as_raw_hwnd());
            if !w.is_valid() || unsafe { IsIconic(hwnd) }.as_bool() || cloaked(hwnd) {
                continue;
            }
            // Never offer Strafe's own windows: sharing the call into itself is a mirror.
            if w.process_id().map(|p| p == own_pid).unwrap_or(false) {
                continue;
            }
            let title = match w.title() {
                Ok(t) if !t.trim().is_empty() => t,
                _ => continue,
            };
            let thumbnail = unsafe { window_thumbnail(hwnd) }.unwrap_or_default();
            out.push(CaptureSource { id: format!("window:{}", hwnd.0 as usize), name: title, kind: "window", thumbnail });
        }
        Ok(out)
    }

    /// Windows hidden by the shell (suspended Store apps, other virtual desktops) still
    /// enumerate as visible; they capture as nothing.
    fn cloaked(hwnd: HWND) -> bool {
        let mut value: u32 = 0;
        let ok = unsafe {
            DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut value as *mut u32 as *mut c_void, std::mem::size_of::<u32>() as u32)
        };
        ok.is_ok() && value != 0
    }

    fn fit(w: i32, h: i32) -> (i32, i32) {
        if w <= 0 || h <= 0 {
            return (THUMB_W, THUMB_H);
        }
        let scale = f64::min(THUMB_W as f64 / w as f64, THUMB_H as f64 / h as f64).min(1.0);
        (((w as f64 * scale).round() as i32).max(1), ((h as f64 * scale).round() as i32).max(1))
    }

    /// Shrink a region of `src` into a small preview and encode it.
    unsafe fn shrink(src: HDC, x: i32, y: i32, w: i32, h: i32) -> Option<String> {
        let (tw, th) = fit(w, h);
        let mem = CreateCompatibleDC(Some(src));
        if mem.is_invalid() {
            return None;
        }
        let mut info = BITMAPINFO::default();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: tw,
            biHeight: -th,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let dib = match CreateDIBSection(Some(mem), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(d) => d,
            Err(_) => {
                let _ = DeleteDC(mem);
                return None;
            }
        };
        let old = SelectObject(mem, HGDIOBJ(dib.0));
        SetStretchBltMode(mem, HALFTONE);
        let drawn = StretchBlt(mem, 0, 0, tw, th, Some(src), x, y, w, h, SRCCOPY).as_bool();
        let _ = GdiFlush();
        let result = if drawn && !bits.is_null() {
            let pixels = std::slice::from_raw_parts(bits as *const u8, (tw * th * 4) as usize);
            Some(bmp_data_url(pixels, tw as usize, th as usize))
        } else {
            None
        };
        SelectObject(mem, old);
        let _ = DeleteObject(HGDIOBJ(dib.0));
        let _ = DeleteDC(mem);
        result
    }

    unsafe fn monitor_thumbnail(monitor: HMONITOR) -> Option<String> {
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        let r = info.rcMonitor;
        let screen = GetDC(None);
        let out = shrink(screen, r.left, r.top, r.right - r.left, r.bottom - r.top);
        ReleaseDC(None, screen);
        out
    }

    unsafe fn window_thumbnail(hwnd: HWND) -> Option<String> {
        let mut r = RECT::default();
        GetWindowRect(hwnd, &mut r).ok()?;
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        if w <= 0 || h <= 0 {
            return None;
        }
        let screen = GetDC(None);
        let full = CreateCompatibleDC(Some(screen));
        let bitmap = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(full, HGDIOBJ(bitmap.0));
        let printed = PrintWindow(hwnd, full, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)).as_bool();
        let out = if printed { shrink(full, 0, 0, w, h) } else { None };
        SelectObject(full, old);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        let _ = DeleteDC(full);
        ReleaseDC(None, screen);
        out
    }

    /// A 24-bit top-down BMP (the page shows it as an <img>; no image codec needed here).
    fn bmp_data_url(bgra: &[u8], w: usize, h: usize) -> String {
        let row = (w * 3 + 3) & !3;
        let size = 54 + row * h;
        let mut b = Vec::with_capacity(size);
        b.extend_from_slice(b"BM");
        b.extend_from_slice(&(size as u32).to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&54u32.to_le_bytes());
        b.extend_from_slice(&40u32.to_le_bytes());
        b.extend_from_slice(&(w as i32).to_le_bytes());
        b.extend_from_slice(&(-(h as i32)).to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&24u16.to_le_bytes());
        b.extend_from_slice(&[0u8; 24]);
        for y in 0..h {
            let start = b.len();
            for x in 0..w {
                let p = (y * w + x) * 4;
                b.extend_from_slice(&bgra[p..p + 3]);
            }
            b.resize(start + row, 0);
        }
        format!("data:image/bmp;base64,{}", base64::engine::general_purpose::STANDARD.encode(&b))
    }

    pub struct Flags {
        webview: tauri::Webview,
        fps: u32,
        max_height: u32,
    }

    struct Streamer {
        webview: tauri::Webview,
        interval: Duration,
        max_height: u32,
        last: Option<Instant>,
        scratch: Vec<u8>,
        seq: u64,
        in_flight: Arc<AtomicUsize>,
    }

    type BoxError = Box<dyn std::error::Error + Send + Sync>;

    impl GraphicsCaptureApiHandler for Streamer {
        type Flags = Flags;
        type Error = BoxError;

        fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
            Ok(Self {
                webview: ctx.flags.webview,
                interval: Duration::from_micros(1_000_000 / u64::from(ctx.flags.fps.max(1))),
                max_height: ctx.flags.max_height,
                last: None,
                scratch: Vec::new(),
                seq: 0,
                in_flight: Arc::new(AtomicUsize::new(0)),
            })
        }

        fn on_frame_arrived(&mut self, frame: &mut Frame, _control: InternalCaptureControl) -> Result<(), Self::Error> {
            let now = Instant::now();
            if let Some(last) = self.last {
                if now.duration_since(last) < self.interval {
                    return Ok(());
                }
            }
            if self.in_flight.load(Ordering::Acquire) >= MAX_IN_FLIGHT {
                return Ok(());
            }
            self.last = Some(now);
            let (w, h) = (frame.width() as usize, frame.height() as usize);
            let max_height = self.max_height as usize;
            let buffer = frame.buffer()?;
            let pixels = buffer.as_nopadding_buffer(&mut self.scratch);
            let (out, ow, oh) = shrink_frame(pixels, w, h, max_height);
            if ow == 0 || oh == 0 {
                return Ok(());
            }
            self.seq += 1;
            let seq = self.seq;
            let in_flight = self.in_flight.clone();
            in_flight.fetch_add(1, Ordering::AcqRel);
            let posted = self.webview.with_webview(move |pw| {
                if let Err(e) = unsafe { post_frame(&pw, &out, ow, oh, seq) } {
                    eprintln!("[screen-capture] post failed: {e}");
                }
                in_flight.fetch_sub(1, Ordering::AcqRel);
            });
            if let Err(e) = posted {
                self.in_flight.fetch_sub(1, Ordering::AcqRel);
                return Err(e.to_string().into());
            }
            Ok(())
        }

        fn on_closed(&mut self) -> Result<(), Self::Error> {
            // The window was closed or the screen went away: the page ends the share.
            let _ = self.webview.emit("screen-capture-ended", ());
            Ok(())
        }
    }

    /// BGRA in, BGRA out: even dimensions (video encoders need them), and when the source is
    /// at least twice `max_height`, an exact k-by-k average - sharp for text, unlike a
    /// nearest-pixel pick.
    fn shrink_frame(src: &[u8], w: usize, h: usize, max_height: usize) -> (Vec<u8>, usize, usize) {
        let k = if max_height > 0 { (h / max_height).max(1) } else { 1 };
        let (ow, oh) = ((w / k) & !1, (h / k) & !1);
        let mut out = vec![0u8; ow * oh * 4];
        if k == 1 {
            for y in 0..oh {
                let s = y * w * 4;
                out[y * ow * 4..(y + 1) * ow * 4].copy_from_slice(&src[s..s + ow * 4]);
            }
            return (out, ow, oh);
        }
        let area = (k * k) as u32;
        for y in 0..oh {
            for x in 0..ow {
                let mut acc = [0u32; 4];
                for dy in 0..k {
                    let row = (y * k + dy) * w * 4;
                    for dx in 0..k {
                        let p = row + (x * k + dx) * 4;
                        acc[0] += u32::from(src[p]);
                        acc[1] += u32::from(src[p + 1]);
                        acc[2] += u32::from(src[p + 2]);
                        acc[3] += u32::from(src[p + 3]);
                    }
                }
                let o = (y * ow + x) * 4;
                for c in 0..4 {
                    out[o + c] = (acc[c] / area) as u8;
                }
            }
        }
        (out, ow, oh)
    }

    thread_local! {
        /// Shared buffers on the main thread (WebView2 objects never leave it): (next, slots).
        static BUFFERS: RefCell<(usize, Vec<Option<(ICoreWebView2SharedBuffer, usize)>>)> =
            RefCell::new((0, vec![None, None, None]));
    }

    unsafe fn post_frame(pw: &tauri::webview::PlatformWebview, data: &[u8], w: usize, h: usize, seq: u64) -> windows::core::Result<()> {
        let core = pw.controller().CoreWebView2()?;
        let core17: ICoreWebView2_17 = core.cast()?;
        let env: ICoreWebView2Environment12 = pw.environment().cast()?;
        let buffer = BUFFERS.with(|cell| -> windows::core::Result<ICoreWebView2SharedBuffer> {
            let mut pool = cell.borrow_mut();
            let slot = pool.0 % POOL;
            pool.0 = pool.0.wrapping_add(1);
            if let Some((buf, size)) = &pool.1[slot] {
                if *size == data.len() {
                    return Ok(buf.clone());
                }
            }
            let buf = env.CreateSharedBuffer(data.len() as u64)?;
            pool.1[slot] = Some((buf.clone(), data.len()));
            Ok(buf)
        })?;
        let mut ptr: *mut u8 = std::ptr::null_mut();
        buffer.Buffer(&mut ptr)?;
        if ptr.is_null() {
            return Ok(());
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
        let meta = HSTRING::from(format!(r#"{{"strafeScreenFrame":1,"w":{w},"h":{h},"seq":{seq}}}"#));
        core17.PostSharedBufferToScript(&buffer, COREWEBVIEW2_SHARED_BUFFER_ACCESS_READ_ONLY, &meta)
    }

    fn parse_handle(id: &str, prefix: &str) -> Option<usize> {
        id.strip_prefix(prefix)?.parse::<usize>().ok().filter(|v| *v != 0)
    }

    pub fn start(webview: tauri::Webview, id: &str, fps: u32, max_height: u32) -> Result<Box<dyn FnOnce() + Send>, String> {
        let border = if GraphicsCaptureApi::is_border_settings_supported().unwrap_or(false) {
            DrawBorderSettings::WithoutBorder
        } else {
            DrawBorderSettings::Default
        };
        let flags = Flags { webview, fps, max_height };
        // Only something the picker offered can be captured: the handle must still be a
        // monitor or window Windows lists right now.
        if let Some(handle) = parse_handle(id, "monitor:") {
            let monitor = Monitor::enumerate()
                .map_err(|e| e.to_string())?
                .into_iter()
                .find(|m| m.as_raw_hmonitor() as usize == handle)
                .ok_or("That screen is no longer connected.")?;
            let settings = Settings::new(
                monitor,
                CursorCaptureSettings::Default,
                border,
                SecondaryWindowSettings::Default,
                MinimumUpdateIntervalSettings::Default,
                DirtyRegionSettings::Default,
                ColorFormat::Bgra8,
                flags,
            );
            let control = Streamer::start_free_threaded(settings).map_err(|e| e.to_string())?;
            return Ok(Box::new(move || {
                let _ = control.stop();
            }));
        }
        if let Some(handle) = parse_handle(id, "window:") {
            let hwnd = HWND(handle as *mut c_void);
            if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                return Err("That window has closed.".into());
            }
            let window = Window::from_raw_hwnd(handle as *mut c_void);
            if !window.is_valid() {
                return Err("That window can no longer be shared.".into());
            }
            let settings = Settings::new(
                window,
                CursorCaptureSettings::Default,
                border,
                SecondaryWindowSettings::Default,
                MinimumUpdateIntervalSettings::Default,
                DirtyRegionSettings::Default,
                ColorFormat::Bgra8,
                flags,
            );
            let control = Streamer::start_free_threaded(settings).map_err(|e| e.to_string())?;
            return Ok(Box::new(move || {
                let _ = control.stop();
            }));
        }
        Err("That is not a source from the list.".into())
    }
}
