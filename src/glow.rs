//! Siri-style edge glow on the monitor that just received the cursor.
//!
//! A click-through, focus-stealing-free layered window covers only that
//! monitor. The centre stays transparent. The thread sleeps until a crossing
//! happens, then paints for about a second and a half and hides again.

use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject,
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, DIB_RGB_COLORS,
    HBITMAP, HDC, HGDIOBJ,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, PeekMessageW, RegisterClassW,
    SetWindowPos, ShowWindow, TranslateMessage, UpdateLayeredWindow, HWND_TOPMOST, MSG, PM_REMOVE,
    SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA, WM_QUIT, WNDCLASSW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::config::{Edge, GlowStyle};
use crate::screen::ScreenRect;

#[derive(Clone, Copy, Debug)]
pub struct GlowOpts {
    pub duration_ms: u32,
    pub spread_px: u32,
    pub strength: f32,
    pub style: GlowStyle,
    pub react: bool,
}

impl GlowOpts {
    pub fn from_config(
        duration_ms: u32,
        spread_px: u32,
        strength: f32,
        style: GlowStyle,
        react: bool,
    ) -> Self {
        Self {
            duration_ms: duration_ms.clamp(400, 6_000),
            spread_px: spread_px.clamp(24, 280),
            strength: strength.clamp(0.15, 1.0),
            style,
            react,
        }
    }
}

enum Cmd {
    Pulse { rect: ScreenRect, opts: GlowOpts },
    Pressure {
        rect: ScreenRect,
        edge: Edge,
        ratio: f32,
        pressure: f32,
        opts: GlowOpts,
    },
}

/// Fire-and-forget handle. Dropping it ends the glow thread.
pub struct Glow {
    tx: Option<Sender<Cmd>>,
}

impl Glow {
    pub fn start() -> Self {
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new().name("mc-glow".into()).spawn(move || thread_main(rx));
        if let Err(e) = spawned {
            tracing::warn!("edge glow unavailable: {e}");
            return Self { tx: None };
        }
        Self { tx: Some(tx) }
    }

    pub fn pulse(&self, rect: ScreenRect, opts: GlowOpts) {
        if rect.width() < 2 || rect.height() < 2 {
            return;
        }
        if let Some(tx) = &self.tx {
            let _ = tx.send(Cmd::Pulse { rect, opts });
        }
    }

    pub fn pressure(&self, rect: ScreenRect, edge: Edge, ratio: f32, pressure: f32, opts: GlowOpts) {
        if rect.width() < 2 || rect.height() < 2 {
            return;
        }
        if let Some(tx) = &self.tx {
            let _ = tx.send(Cmd::Pressure {
                rect,
                edge,
                ratio,
                pressure: pressure.clamp(0.0, 1.0),
                opts,
            });
        }
    }
}

fn drain_pending(rx: &Receiver<Cmd>) -> Vec<Cmd> {
    let mut out = Vec::new();
    while let Ok(next) = rx.try_recv() {
        out.push(next);
    }
    out
}

fn thread_main(rx: Receiver<Cmd>) {
    let mut overlay: Option<Overlay> = None;
    let mut anim: Option<Anim> = None;
    loop {
        let incoming = if anim.is_some() {
            match rx.recv_timeout(Duration::from_millis(16)) {
                Ok(cmd) => Some(cmd),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(cmd) => Some(cmd),
                Err(_) => break,
            }
        };
        if let Some(cmd) = incoming {
            let mut cmds = vec![cmd];
            cmds.extend(drain_pending(&rx));
            if overlay.is_none() {
                overlay = Overlay::create();
            }
            if overlay.is_some() {
                for cmd in cmds {
                    match cmd {
                        Cmd::Pulse { rect, opts } => {
                            if let Some(current) = anim.as_mut() {
                                current.restart(rect, opts);
                            } else {
                                anim = Some(Anim::pulse(rect, opts));
                            }
                        }
                        Cmd::Pressure { rect, edge, ratio, pressure, opts } => {
                            if let Some(current) = anim.as_mut() {
                                current.apply_pressure(rect, edge, ratio, pressure, opts);
                            } else if pressure > 0.0 {
                                anim = Some(Anim::live(rect, edge, ratio, pressure, opts));
                            }
                        }
                    }
                }
            }
        }
        if let Some(current) = anim.as_mut() {
            current.tick();
        }
        pump_messages();
        let finished = anim.as_ref().is_some_and(Anim::done);
        if finished {
            if let Some(surface) = overlay.as_mut() {
                surface.hide();
            }
            anim = None;
        } else {
            let mut failed = false;
            if let (Some(surface), Some(current)) = (overlay.as_mut(), anim.as_ref()) {
                if let Err(e) = surface.present(current) {
                    tracing::warn!("edge glow frame failed: {e}");
                    surface.hide();
                    failed = true;
                }
            }
            if failed {
                anim = None;
            }
        }
    }
    if let Some(surface) = overlay {
        surface.destroy();
    }
}

struct Live {
    edge: Edge,
    ratio: f32,
    pressure: f32,
    flash: f32,
    finish: f32,
    centre: f32,
    updated: Instant,
}

struct Anim {
    rect: ScreenRect,
    opts: GlowOpts,
    started: Instant,
    last_tick: Instant,
    live: Option<Live>,
}

impl Anim {
    fn pulse(rect: ScreenRect, opts: GlowOpts) -> Self {
        let now = Instant::now();
        Self { rect, opts, started: now, last_tick: now, live: None }
    }

    fn live(rect: ScreenRect, edge: Edge, ratio: f32, pressure: f32, opts: GlowOpts) -> Self {
        let now = Instant::now();
        Self {
            rect,
            opts,
            started: now,
            last_tick: now,
            live: Some(Live {
                edge,
                ratio,
                pressure,
                flash: if pressure >= 1.0 { 0.14 } else { 0.0 },
                finish: 0.6,
                centre: edge_centre(edge, ratio),
                updated: now,
            }),
        }
    }

    fn restart(&mut self, rect: ScreenRect, opts: GlowOpts) {
        self.rect = rect;
        self.opts = opts;
        self.started = Instant::now();
        self.last_tick = self.started;
        self.live = None;
    }

    fn apply_pressure(&mut self, rect: ScreenRect, edge: Edge, ratio: f32, pressure: f32, opts: GlowOpts) {
        if !opts.react {
            return;
        }
        self.rect = rect;
        self.opts = opts;
        let now = Instant::now();
        match self.live.as_mut() {
            Some(live) => {
                if pressure >= 1.0 && live.pressure < 1.0 {
                    live.flash = 0.14;
                }
                live.edge = edge;
                live.ratio = ratio;
                live.pressure = pressure;
                live.updated = now;
                if pressure <= 0.0 && live.finish <= 0.0 {
                    live.finish = 0.6;
                }
                if pressure > 0.0 {
                    live.finish = 0.6;
                }
            }
            None => {
                if pressure > 0.0 {
                    *self = Self::live(rect, edge, ratio, pressure, opts);
                }
            }
        }
    }

    fn tick(&mut self) {
        let now = Instant::now();
        let dt = now.saturating_duration_since(self.last_tick).as_secs_f32();
        self.last_tick = now;
        let Some(live) = self.live.as_mut() else { return };
        if now.saturating_duration_since(live.updated).as_millis() >= 80 && live.pressure > 0.0 && live.pressure < 1.0 {
            live.pressure = (live.pressure - dt / 0.4).max(0.0);
        }
        live.centre = (live.centre + dt / traverse_seconds(live.pressure)).rem_euclid(1.0);
        if live.flash > 0.0 {
            live.flash = (live.flash - dt).max(0.0);
        }
        if live.pressure <= 0.0 {
            live.finish = (live.finish - dt).max(0.0);
        }
    }

    fn done(&self) -> bool {
        if let Some(live) = &self.live {
            live.pressure <= 0.0 && live.flash <= 0.0 && live.finish <= 0.0
        } else {
            self.started.elapsed() >= Duration::from_millis(self.opts.duration_ms as u64)
        }
    }

    fn progress(&self) -> f32 {
        let ms = self.started.elapsed().as_secs_f32() * 1000.0;
        (ms / self.opts.duration_ms.max(1) as f32).clamp(0.0, 1.0)
    }
}

fn traverse_seconds(pressure: f32) -> f32 {
    2.4 - 1.6 * pressure.clamp(0.0, 1.0)
}

fn edge_centre(edge: Edge, ratio: f32) -> f32 {
    let r = ratio.clamp(0.0, 1.0);
    match edge {
        Edge::Top => 0.25 * r,
        Edge::Right => 0.25 + 0.25 * r,
        Edge::Bottom => 0.5 + 0.25 * (1.0 - r),
        Edge::Left => 0.75 + 0.25 * (1.0 - r),
    }
}

struct Overlay {
    hwnd: HWND,
    screen_dc: HDC,
    mem_dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    w: i32,
    h: i32,
    origin: (i32, i32),
    visible: bool,
}

impl Overlay {
    fn create() -> Option<Self> {
        match Self::try_create() {
            Ok(s) => Some(s),
            Err(e) => {
                tracing::warn!("edge glow window unavailable: {e}");
                None
            }
        }
    }

    fn try_create() -> Result<Self, String> {
        ensure_class()?;
        let ex = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP;
        let hwnd = unsafe {
            CreateWindowExW(
                ex,
                class_name().as_ptr(),
                class_name().as_ptr(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()),
                std::ptr::null(),
            )
        };
        if hwnd.is_null() {
            return Err("CreateWindowExW failed".into());
        }
        let screen_dc = unsafe { GetDC(std::ptr::null_mut()) };
        if screen_dc.is_null() {
            unsafe { DestroyWindow(hwnd) };
            return Err("GetDC failed".into());
        }
        let mem_dc = unsafe { CreateCompatibleDC(screen_dc) };
        if mem_dc.is_null() {
            unsafe {
                ReleaseDC(std::ptr::null_mut(), screen_dc);
                DestroyWindow(hwnd);
            }
            return Err("CreateCompatibleDC failed".into());
        }
        Ok(Self {
            hwnd,
            screen_dc,
            mem_dc,
            bmp: std::ptr::null_mut(),
            old: std::ptr::null_mut(),
            bits: std::ptr::null_mut(),
            w: 0,
            h: 0,
            origin: (0, 0),
            visible: false,
        })
    }

    fn present(&mut self, anim: &Anim) -> Result<(), String> {
        self.ensure_buffer(anim.rect)?;
        paint(self.bits, self.w, self.h, anim);
        let dst = POINT { x: self.origin.0, y: self.origin.1 };
        let src = POINT { x: 0, y: 0 };
        let size = windows_sys::Win32::Foundation::SIZE { cx: self.w, cy: self.h };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let ok = unsafe {
            UpdateLayeredWindow(
                self.hwnd,
                self.screen_dc,
                &dst,
                &size,
                self.mem_dc,
                &src,
                0 as COLORREF,
                &blend,
                ULW_ALPHA,
            )
        };
        if ok == 0 {
            return Err("UpdateLayeredWindow failed".into());
        }
        if !self.visible {
            unsafe {
                ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                SetWindowPos(
                    self.hwnd,
                    HWND_TOPMOST,
                    self.origin.0,
                    self.origin.1,
                    self.w,
                    self.h,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            }
            self.visible = true;
        }
        Ok(())
    }

    fn ensure_buffer(&mut self, rect: ScreenRect) -> Result<(), String> {
        let w = rect.width();
        let h = rect.height();
        if self.bmp.is_null() || self.w != w || self.h != h || self.origin != (rect.left, rect.top) {
            self.alloc(rect.left, rect.top, w, h)?;
            unsafe {
                SetWindowPos(self.hwnd, HWND_TOPMOST, rect.left, rect.top, w, h, SWP_NOACTIVATE);
            }
        }
        Ok(())
    }

    fn alloc(&mut self, x: i32, y: i32, w: i32, h: i32) -> Result<(), String> {
        self.free_bitmap();
        let mut info: BITMAPINFO = unsafe { std::mem::zeroed() };
        info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = w;
        info.bmiHeader.biHeight = -h;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB as u32;
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let bmp = unsafe {
            CreateDIBSection(
                self.mem_dc,
                &info,
                DIB_RGB_COLORS,
                &mut bits,
                std::ptr::null_mut(),
                0,
            )
        };
        if bmp.is_null() || bits.is_null() {
            return Err("CreateDIBSection failed".into());
        }
        let old = unsafe { SelectObject(self.mem_dc, bmp as HGDIOBJ) };
        self.bmp = bmp;
        self.old = old;
        self.bits = bits.cast();
        self.w = w;
        self.h = h;
        self.origin = (x, y);
        Ok(())
    }

    fn hide(&mut self) {
        if self.visible {
            unsafe { ShowWindow(self.hwnd, SW_HIDE) };
            self.visible = false;
        }
    }

    fn free_bitmap(&mut self) {
        if !self.bmp.is_null() {
            unsafe {
                if !self.old.is_null() {
                    SelectObject(self.mem_dc, self.old);
                }
                DeleteObject(self.bmp as HGDIOBJ);
            }
            self.bmp = std::ptr::null_mut();
            self.old = std::ptr::null_mut();
            self.bits = std::ptr::null_mut();
            self.w = 0;
            self.h = 0;
        }
    }

    fn destroy(mut self) {
        self.hide();
        self.free_bitmap();
        unsafe {
            DeleteDC(self.mem_dc);
            ReleaseDC(std::ptr::null_mut(), self.screen_dc);
            DestroyWindow(self.hwnd);
        }
    }
}

fn paint(bits: *mut u8, w: i32, h: i32, anim: &Anim) {
    if bits.is_null() || w < 2 || h < 2 {
        return;
    }
    let stride = w as usize * 4;
    let len = stride * h as usize;
    let buf = unsafe { std::slice::from_raw_parts_mut(bits, len) };
    buf.fill(0);

    let wf = w as f32;
    let hf = h as f32;
    let opts = &anim.opts;
    let band = (opts.spread_px as f32).clamp(24.0, (wf.min(hf) * 0.22).max(24.0));
    let band_i = (band.ceil() as i32).clamp(1, w.min(h) / 2);
    let (env, phase, comet, flash) = if let Some(live) = &anim.live {
        let fade = if live.pressure <= 0.0 { (live.finish / 0.6).clamp(0.0, 1.0) } else { 1.0 };
        let env = (0.22 + 0.78 * live.pressure).clamp(0.0, 1.0) * fade;
        let flash = (live.flash / 0.14).clamp(0.0, 1.0);
        (env, 0.0, Some(live.centre), flash)
    } else {
        (envelope(anim.progress()), anim.progress() * 0.42, None, 0.0)
    };
    if env < 0.004 && flash < 0.004 {
        return;
    }

    for y in 0..h {
        let edge_y = y < band_i || y >= h - band_i;
        let x_to = if edge_y { w } else { band_i };
        paint_span(buf, stride, 0, x_to, y, wf, hf, band, env, phase, comet, flash, opts);
        if !edge_y {
            let x2 = (w - band_i).max(band_i);
            paint_span(buf, stride, x2, w, y, wf, hf, band, env, phase, comet, flash, opts);
        }
    }
}

fn paint_span(
    buf: &mut [u8],
    stride: usize,
    x0: i32,
    x1: i32,
    y: i32,
    wf: f32,
    hf: f32,
    band: f32,
    env: f32,
    phase: f32,
    comet: Option<f32>,
    flash: f32,
    opts: &GlowOpts,
) {
    for x in x0..x1 {
        let (dist, u, u2, mix) = edge_sample(x as f32, y as f32, wf, hf);
        if dist >= band {
            continue;
        }
        let n = dist / band;
        let rise = 0.42 + 0.58 * smoothstep((dist / 12.0).clamp(0.0, 1.0));
        let bloom = (-(n * 2.15) * (n * 2.15)).exp();
        let travel = 0.62 + 0.38 * (0.5 + 0.5 * ((u * 3.0 - phase * 2.4) * std::f32::consts::TAU).sin());
        let mut alpha = rise * bloom * env * travel * opts.strength;
        if let Some(centre) = comet {
            alpha += comet_alpha(u, centre) * bloom * opts.strength;
        }
        if flash > 0.0 {
            alpha += flash * bloom * 0.45 * opts.strength;
        }
        let alpha = alpha.clamp(0.0, 0.92);
        if alpha < 0.004 {
            continue;
        }
        let c0 = palette(opts.style, u - phase);
        let c1 = palette(opts.style, u2 - phase * 0.65 + 0.17);
        let c = lerp3(c0, c1, mix);
        let i = y as usize * stride + x as usize * 4;
        buf[i] = (c[2] * alpha * 255.0) as u8;
        buf[i + 1] = (c[1] * alpha * 255.0) as u8;
        buf[i + 2] = (c[0] * alpha * 255.0) as u8;
        buf[i + 3] = (alpha * 255.0) as u8;
    }
}

fn comet_alpha(u: f32, centre: f32) -> f32 {
    let behind = (centre - u).rem_euclid(1.0);
    if behind > 0.3 {
        0.0
    } else {
        let t = 1.0 - behind / 0.3;
        t * t * 0.2
    }
}

/// Distance to the frame and a 0..1 position around it. Near a corner the two
/// meeting edges are mixed so the colour does not snap.
fn edge_sample(x: f32, y: f32, w: f32, h: f32) -> (f32, f32, f32, f32) {
    let dl = x;
    let dr = w - 1.0 - x;
    let dt = y;
    let db = h - 1.0 - y;
    let ut = 0.25 * (x / w.max(1.0));
    let ur = 0.25 + 0.25 * (y / h.max(1.0));
    let ub = 0.5 + 0.25 * (1.0 - x / w.max(1.0));
    let ul = 0.75 + 0.25 * (1.0 - y / h.max(1.0));
    let mut best_d = dt;
    let mut best_u = ut;
    let mut second_d = dr;
    let mut second_u = ur;
    for (d, u) in [(dr, ur), (db, ub), (dl, ul)] {
        if d < best_d {
            second_d = best_d;
            second_u = best_u;
            best_d = d;
            best_u = u;
        } else if d < second_d {
            second_d = d;
            second_u = u;
        }
    }
    let mix = if second_d - best_d < 40.0 {
        0.5 * (1.0 - ((second_d - best_d) / 40.0).clamp(0.0, 1.0))
    } else {
        0.0
    };
    (best_d, best_u, second_u, mix)
}

fn envelope(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let fade_in = smoothstep(t / 0.16);
    let fade_out = 1.0 - smoothstep(((t - 0.58) / 0.42).clamp(0.0, 1.0));
    fade_in * fade_out
}

fn palette(style: GlowStyle, u: f32) -> [f32; 3] {
    let stops = palette_stops(style);
    let x = u.rem_euclid(1.0) * stops.len() as f32;
    let i = x.floor() as usize % stops.len();
    let f = smoothstep(x - x.floor());
    lerp3(stops[i], stops[(i + 1) % stops.len()], f)
}

fn palette_stops(style: GlowStyle) -> &'static [[f32; 3]] {
    const SIRI: [[f32; 3]; 6] = [
        [0.20, 0.48, 1.00],
        [0.55, 0.28, 1.00],
        [0.95, 0.28, 0.72],
        [1.00, 0.48, 0.28],
        [1.00, 0.72, 0.32],
        [0.25, 0.82, 1.00],
    ];
    const COLOURFUL: [[f32; 3]; 8] = [
        hex(0xff3264),
        hex(0xff7828),
        hex(0xf032b4),
        hex(0xb428f0),
        hex(0x6446ff),
        hex(0x288cff),
        hex(0x1eb9aa),
        hex(0x32c850),
    ];
    const OCEAN: [[f32; 3]; 4] = [hex(0x288cff), hex(0x6446ff), hex(0x1eb9aa), hex(0x3c6eff)];
    const SUNSET: [[f32; 3]; 4] = [hex(0xff7828), hex(0xff3264), hex(0xffb43c), hex(0xf03278)];
    const MONO: [[f32; 3]; 3] = [hex(0xebebeb), hex(0x969696), hex(0xebebeb)];
    const AURORA: [[f32; 3]; 3] = [hex(0x53dc91), hex(0x9572eb), hex(0x43c5b4)];
    match style {
        GlowStyle::Siri => &SIRI,
        GlowStyle::Colourful => &COLOURFUL,
        GlowStyle::Ocean => &OCEAN,
        GlowStyle::Sunset => &SUNSET,
        GlowStyle::Mono => &MONO,
        GlowStyle::Aurora => &AURORA,
    }
}

const fn hex(c: u32) -> [f32; 3] {
    [
        ((c >> 16) & 0xff) as f32 / 255.0,
        ((c >> 8) & 0xff) as f32 / 255.0,
        (c & 0xff) as f32 / 255.0,
    ]
}

fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn pump_messages() {
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            if msg.message == WM_QUIT {
                break;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn class_name() -> &'static [u16] {
    static NAME: std::sync::OnceLock<Vec<u16>> = std::sync::OnceLock::new();
    NAME.get_or_init(|| "MouseCrossGlow\0".encode_utf16().collect())
}

fn ensure_class() -> Result<(), String> {
    static REGISTERED: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
    REGISTERED
        .get_or_init(|| {
            let mut wc: WNDCLASSW = unsafe { std::mem::zeroed() };
            wc.lpfnWndProc = Some(wnd_proc);
            wc.hInstance = unsafe { GetModuleHandleW(std::ptr::null()) };
            wc.lpszClassName = class_name().as_ptr();
            if unsafe { RegisterClassW(&wc) } == 0 {
                Err("RegisterClassW failed".into())
            } else {
                Ok(())
            }
        })
        .clone()
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_fades_in_and_out() {
        assert!(envelope(0.0) < 0.02);
        assert!(envelope(0.4) > 0.7);
        assert!(envelope(1.0) < 0.02);
    }

    #[test]
    fn centre_is_outside_the_band_and_corners_meet() {
        let (dist, u, u2, mix) = edge_sample(960.0, 540.0, 1920.0, 1080.0);
        assert!(dist > 200.0);
        let (cd, cu, cu2, cmix) = edge_sample(0.0, 0.0, 1920.0, 1080.0);
        assert!(cd < 1.0);
        assert!(cmix > 0.4, "corner should blend both edges, mix={cmix} u={cu} u2={cu2}");
        let _ = (u, u2, mix);
        let a = palette(GlowStyle::Siri, 0.0);
        let b = palette(GlowStyle::Siri, 1.0);
        for i in 0..3 {
            assert!((a[i] - b[i]).abs() < 0.05, "palette should wrap");
        }
        let ocean = palette_stops(GlowStyle::Ocean);
        assert_eq!(ocean.len(), 4);
        assert!((traverse_seconds(0.0) - 2.4).abs() < 0.01);
        assert!((traverse_seconds(1.0) - 0.8).abs() < 0.01);
    }
}
