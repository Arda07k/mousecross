use std::mem::size_of;

use windows_sys::Win32::Foundation::{LPARAM, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MonitorFromWindow, HDC, HMONITOR, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetForegroundWindow, GetSystemMetrics, GetWindowRect, SM_CXSCREEN, SM_CYSCREEN,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

use crate::config::Edge;

/// Bounding rectangle of the virtual desktop in physical pixels.
/// `right`/`bottom` are exclusive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScreenRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl ScreenRect {
    pub fn query() -> ScreenRect {
        // GetSystemMetrics is a cheap cached lookup inside user32.
        let (x, y, w, h) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
                GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
            )
        };
        ScreenRect { left: x, top: y, right: x + w, bottom: y + h }
    }

    /// Primary monitor. On Windows its origin is always (0, 0).
    pub fn primary() -> ScreenRect {
        let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN).max(1), GetSystemMetrics(SM_CYSCREEN).max(1)) };
        ScreenRect { left: 0, top: 0, right: w, bottom: h }
    }

    pub fn width(&self) -> i32 {
        self.right - self.left
    }

    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }

    pub fn center(&self) -> (i32, i32) {
        (self.left + self.width() / 2, self.top + self.height() / 2)
    }

    /// 0..=1 fractions of this rectangle (origin = top-left).
    pub fn frac_of(&self, x: i32, y: i32) -> (f32, f32) {
        (self.ratio_x(x), self.ratio_y(y))
    }

    /// Pixel for a 0..=1 fraction. `inset` keeps the point off the physical
    /// edge so a button landing cannot immediately bounce back.
    pub fn point_from_frac(&self, fx: f32, fy: f32, inset: i32) -> (i32, i32) {
        let inset = inset.max(0);
        let w = (self.width() - 1 - 2 * inset).max(1) as f32;
        let h = (self.height() - 1 - 2 * inset).max(1) as f32;
        let x = self.left + inset + (fx.clamp(0.0, 1.0) * w).round() as i32;
        let y = self.top + inset + (fy.clamp(0.0, 1.0) * h).round() as i32;
        self.clamp(x, y)
    }

    pub fn clamp(&self, x: i32, y: i32) -> (i32, i32) {
        (x.clamp(self.left, self.right - 1), y.clamp(self.top, self.bottom - 1))
    }

    pub fn contains_pixel(&self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }

    /// Returns the edge the point sits on (if any) and its 0..=1 ratio along it.
    pub fn edge_hit(&self, x: i32, y: i32) -> Option<(Edge, f32)> {
        if x <= self.left {
            Some((Edge::Left, self.ratio_y(y)))
        } else if x >= self.right - 1 {
            Some((Edge::Right, self.ratio_y(y)))
        } else if y <= self.top {
            Some((Edge::Top, self.ratio_x(x)))
        } else if y >= self.bottom - 1 {
            Some((Edge::Bottom, self.ratio_x(x)))
        } else {
            None
        }
    }

    /// Like `edge_hit`, but ignores `corner_px` at each end of the edge so the
    /// close-window / taskbar corners do not trigger a screen switch.
    pub fn edge_hit_filtered(&self, x: i32, y: i32, corner_px: u32) -> Option<(Edge, f32)> {
        let (edge, ratio) = self.edge_hit(x, y)?;
        let corner = corner_px as i32;
        if corner <= 0 {
            return Some((edge, ratio));
        }
        let along = match edge {
            Edge::Left | Edge::Right => y - self.top,
            Edge::Top | Edge::Bottom => x - self.left,
        };
        let span = match edge {
            Edge::Left | Edge::Right => self.height(),
            Edge::Top | Edge::Bottom => self.width(),
        };
        if along < corner || along > span - 1 - corner {
            return None;
        }
        Some((edge, ratio))
    }

    /// True once the point is strictly outside the rectangle through `edge`.
    pub fn crosses(&self, edge: Edge, x: i32, y: i32) -> bool {
        match edge {
            Edge::Left => x < self.left,
            Edge::Right => x > self.right - 1,
            Edge::Top => y < self.top,
            Edge::Bottom => y > self.bottom - 1,
        }
    }

    pub fn ratio_along(&self, edge: Edge, x: i32, y: i32) -> f32 {
        match edge {
            Edge::Left | Edge::Right => self.ratio_y(y),
            Edge::Top | Edge::Bottom => self.ratio_x(x),
        }
    }

    /// Point on `edge` at `ratio`, moved `inset` pixels inward.
    pub fn point_on_edge(&self, edge: Edge, ratio: f32, inset: i32) -> (i32, i32) {
        let r = ratio.clamp(0.0, 1.0);
        let along_y = self.top + (r * (self.height() - 1) as f32).round() as i32;
        let along_x = self.left + (r * (self.width() - 1) as f32).round() as i32;
        let p = match edge {
            Edge::Left => (self.left + inset, along_y),
            Edge::Right => (self.right - 1 - inset, along_y),
            Edge::Top => (along_x, self.top + inset),
            Edge::Bottom => (along_x, self.bottom - 1 - inset),
        };
        self.clamp(p.0, p.1)
    }

    fn ratio_y(&self, y: i32) -> f32 {
        ((y - self.top) as f32 / (self.height() - 1).max(1) as f32).clamp(0.0, 1.0)
    }

    fn ratio_x(&self, x: i32) -> f32 {
        ((x - self.left) as f32 / (self.width() - 1).max(1) as f32).clamp(0.0, 1.0)
    }
}

/// Where an injected cursor move landed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CursorStep {
    /// Still on some monitor, at this pixel.
    Stay(i32, i32),
    /// The move left the desktop through `edge`. `ratio` is 0..=1 along the
    /// virtual bounding box of that side.
    Leave { edge: Edge, ratio: f32 },
}

/// Every physical monitor. Edge hits use the real outer pixels of this union,
/// so an L-shaped layout does not treat the empty notch as a portal and does
/// not ignore the short monitor's outer side.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Desktop {
    monitors: Vec<ScreenRect>,
}

impl Desktop {
    pub fn from_monitors(monitors: Vec<ScreenRect>) -> Self {
        let monitors = monitors
            .into_iter()
            .filter(|m| m.width() > 0 && m.height() > 0)
            .collect();
        Self { monitors }
    }

    pub fn monitors(&self) -> &[ScreenRect] {
        &self.monitors
    }

    pub fn bounds(&self) -> ScreenRect {
        let Some(first) = self.monitors.first() else {
            return ScreenRect { left: 0, top: 0, right: 1, bottom: 1 };
        };
        let mut b = *first;
        for m in &self.monitors[1..] {
            b.left = b.left.min(m.left);
            b.top = b.top.min(m.top);
            b.right = b.right.max(m.right);
            b.bottom = b.bottom.max(m.bottom);
        }
        b
    }

    /// Cached for a fraction of a second; display changes are rare and this
    /// runs on every mouse move.
    pub fn query() -> Desktop {
        use std::sync::Mutex;
        use std::time::{Duration, Instant};
        struct Cache {
            at: Instant,
            desktop: Desktop,
        }
        static CACHE: Mutex<Option<Cache>> = Mutex::new(None);
        let mut slot = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = slot.as_ref() {
            if hit.at.elapsed() < Duration::from_millis(400) {
                return hit.desktop.clone();
            }
        }
        let found = enum_monitors();
        let desktop = if found.is_empty() {
            Desktop::from_monitors(vec![ScreenRect::query()])
        } else {
            Desktop::from_monitors(found)
        };
        *slot = Some(Cache { at: Instant::now(), desktop: desktop.clone() });
        desktop
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        self.monitors.iter().any(|m| m.contains_pixel(x, y))
    }

    /// Monitor that forms the outer `edge` of the union (the one a neighbour
    /// on that side sits next to). Ties go to the one nearest the middle.
    pub fn monitor_facing(&self, edge: Edge) -> Option<ScreenRect> {
        let b = self.bounds();
        let mid = |m: &ScreenRect| match edge {
            Edge::Left | Edge::Right => ((m.top + m.bottom) / 2 - (b.top + b.bottom) / 2).abs(),
            Edge::Top | Edge::Bottom => ((m.left + m.right) / 2 - (b.left + b.right) / 2).abs(),
        };
        self.monitors
            .iter()
            .copied()
            .filter(|m| match edge {
                Edge::Left => m.left == b.left,
                Edge::Right => m.right == b.right,
                Edge::Top => m.top == b.top,
                Edge::Bottom => m.bottom == b.bottom,
            })
            .min_by_key(mid)
    }

    pub fn monitor_at(&self, x: i32, y: i32) -> Option<ScreenRect> {
        self.monitors.iter().copied().find(|m| m.contains_pixel(x, y))
    }

    /// Nearest pixel that actually sits on a monitor.
    pub fn clamp_into(&self, x: i32, y: i32) -> (i32, i32) {
        if let Some(_m) = self.monitor_at(x, y) {
            return (x, y);
        }
        let mut best = (x, y);
        let mut best_d = i64::MAX;
        for m in &self.monitors {
            let (cx, cy) = m.clamp(x, y);
            let d = (cx as i64 - x as i64).pow(2) + (cy as i64 - y as i64).pow(2);
            if d < best_d {
                best_d = d;
                best = (cx, cy);
            }
        }
        best
    }

    /// Cursor on an outer edge of the monitor union. Seams between local
    /// monitors are ignored. `corner_px` blinds each physical corner and the
    /// notch where an outer run meets a neighbouring monitor.
    pub fn outer_edge_hit(&self, x: i32, y: i32, corner_px: u32) -> Option<(Edge, f32)> {
        let mon = self.monitor_at(x, y)?;
        let edge = border(mon, x, y)?;
        let (ox, oy) = outward(edge, x, y);
        if self.contains(ox, oy) {
            return None;
        }
        let corner = i32::try_from(corner_px).unwrap_or(i32::MAX);
        let (lo, hi, pos) = axis(mon, edge, x, y);
        let span = hi - lo + 1;
        let along = pos - lo;
        if corner > 0 && (along < corner || along > span - 1 - corner) {
            return None;
        }
        if corner > 0 {
            let from = pos.saturating_sub(corner).max(lo);
            let to = pos.saturating_add(corner).min(hi);
            for p in from..=to {
                if p != pos && self.is_seam(mon, edge, p) {
                    return None;
                }
            }
        }
        Some((edge, self.bounds().ratio_along(edge, x, y)))
    }

    /// Place a cursor on the outer side `edge` at `ratio`, nudged `inset`
    /// pixels inward. A ratio that falls in an L-shaped gap slides to the
    /// nearest real monitor instead of the empty bounding-box corner.
    pub fn point_on_outer(&self, edge: Edge, ratio: f32, inset: i32) -> (i32, i32) {
        if self.monitors.is_empty() {
            return (0, 0);
        }
        let bounds = self.bounds();
        let (ix, iy) = bounds.point_on_edge(edge, ratio, 0);
        let mut best: Option<(i32, i32, i64)> = None;
        for m in &self.monitors {
            let (x, y, dist) = match edge {
                Edge::Left => {
                    let y = iy.clamp(m.top, m.bottom - 1);
                    let dist = if iy >= m.top && iy < m.bottom {
                        0
                    } else if iy < m.top {
                        (m.top - iy) as i64
                    } else {
                        (iy - (m.bottom - 1)) as i64
                    };
                    (m.left, y, dist)
                }
                Edge::Right => {
                    let y = iy.clamp(m.top, m.bottom - 1);
                    let dist = if iy >= m.top && iy < m.bottom {
                        0
                    } else if iy < m.top {
                        (m.top - iy) as i64
                    } else {
                        (iy - (m.bottom - 1)) as i64
                    };
                    (m.right - 1, y, dist)
                }
                Edge::Top => {
                    let x = ix.clamp(m.left, m.right - 1);
                    let dist = if ix >= m.left && ix < m.right {
                        0
                    } else if ix < m.left {
                        (m.left - ix) as i64
                    } else {
                        (ix - (m.right - 1)) as i64
                    };
                    (x, m.top, dist)
                }
                Edge::Bottom => {
                    let x = ix.clamp(m.left, m.right - 1);
                    let dist = if ix >= m.left && ix < m.right {
                        0
                    } else if ix < m.left {
                        (m.left - ix) as i64
                    } else {
                        (ix - (m.right - 1)) as i64
                    };
                    (x, m.bottom - 1, dist)
                }
            };
            let (ox, oy) = outward(edge, x, y);
            let score = dist + if self.contains(ox, oy) { 10_000_000 } else { 0 };
            if best.as_ref().map(|b| score < b.2).unwrap_or(true) {
                best = Some((x, y, score));
            }
        }
        let (x, y, _) = best.unwrap_or((ix, iy, 0));
        let inset = inset.max(0);
        let (nx, ny) = match edge {
            Edge::Left => (x + inset, y),
            Edge::Right => (x - inset, y),
            Edge::Top => (x, y + inset),
            Edge::Bottom => (x, y - inset),
        };
        if self.contains(nx, ny) {
            (nx, ny)
        } else {
            self.clamp_into(nx, ny)
        }
    }

    /// Move the injected cursor. Crossing onto another local monitor stays on
    /// the desktop. Leaving the union through `return_edge` hands control
    /// back. Any other exit clamps onto the monitor the cursor was on, so it
    /// cannot sit in the empty part of an L.
    pub fn step(&self, x: i32, y: i32, nx: i32, ny: i32, return_edge: Option<Edge>) -> CursorStep {
        if self.monitors.is_empty() {
            return CursorStep::Stay(nx, ny);
        }
        if self.contains(nx, ny) {
            return CursorStep::Stay(nx, ny);
        }
        let Some(mon) = self.monitor_at(x, y) else {
            let (cx, cy) = self.clamp_into(nx, ny);
            return CursorStep::Stay(cx, cy);
        };
        if let Some(edge) = return_edge {
            let crossed = match edge {
                Edge::Left => nx < mon.left,
                Edge::Right => nx >= mon.right,
                Edge::Top => ny < mon.top,
                Edge::Bottom => ny >= mon.bottom,
            };
            if crossed {
                let (px, py) = mon.clamp(nx, ny);
                return CursorStep::Leave { edge, ratio: self.bounds().ratio_along(edge, px, py) };
            }
        }
        let (cx, cy) = mon.clamp(nx, ny);
        CursorStep::Stay(cx, cy)
    }

    fn is_seam(&self, mon: ScreenRect, edge: Edge, along: i32) -> bool {
        let (px, py) = match edge {
            Edge::Left => (mon.left, along),
            Edge::Right => (mon.right - 1, along),
            Edge::Top => (along, mon.top),
            Edge::Bottom => (along, mon.bottom - 1),
        };
        if !mon.contains_pixel(px, py) {
            return false;
        }
        let (ox, oy) = outward(edge, px, py);
        self.contains(ox, oy)
    }
}

fn border(mon: ScreenRect, x: i32, y: i32) -> Option<Edge> {
    if x == mon.left {
        Some(Edge::Left)
    } else if x == mon.right - 1 {
        Some(Edge::Right)
    } else if y == mon.top {
        Some(Edge::Top)
    } else if y == mon.bottom - 1 {
        Some(Edge::Bottom)
    } else {
        None
    }
}

fn outward(edge: Edge, x: i32, y: i32) -> (i32, i32) {
    match edge {
        Edge::Left => (x - 1, y),
        Edge::Right => (x + 1, y),
        Edge::Top => (x, y - 1),
        Edge::Bottom => (x, y + 1),
    }
}

fn axis(mon: ScreenRect, edge: Edge, x: i32, y: i32) -> (i32, i32, i32) {
    match edge {
        Edge::Left | Edge::Right => (mon.top, mon.bottom - 1, y),
        Edge::Top | Edge::Bottom => (mon.left, mon.right - 1, x),
    }
}

fn enum_monitors() -> Vec<ScreenRect> {
    let mut out = Vec::new();
    unsafe {
        EnumDisplayMonitors(
            std::ptr::null_mut(),
            std::ptr::null(),
            Some(enum_monitor),
            &mut out as *mut Vec<ScreenRect> as LPARAM,
        );
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MonitorDesc {
    pub rect: ScreenRect,
    pub primary: bool,
    pub internal: bool,
}

/// Active monitors in physical pixels, with which one is the built-in panel.
pub fn describe_monitors() -> Vec<MonitorDesc> {
    let found = enum_monitor_flags();
    if found.is_empty() {
        let rect = ScreenRect::query();
        return vec![MonitorDesc { rect, primary: true, internal: false }];
    }
    let kinds = output_kinds();
    found
        .into_iter()
        .map(|(rect, primary)| {
            let internal = kinds.iter().any(|(x, y, internal)| *internal && *x == rect.left && *y == rect.top);
            MonitorDesc { rect, primary, internal }
        })
        .collect()
}

fn enum_monitor_flags() -> Vec<(ScreenRect, bool)> {
    let mut out = Vec::new();
    unsafe {
        EnumDisplayMonitors(
            std::ptr::null_mut(),
            std::ptr::null(),
            Some(enum_monitor_flag),
            &mut out as *mut Vec<(ScreenRect, bool)> as LPARAM,
        );
    }
    out
}

unsafe extern "system" fn enum_monitor_flag(
    hmon: HMONITOR,
    _hdc: HDC,
    _rc: *mut RECT,
    data: LPARAM,
) -> i32 {
    let out = &mut *(data as *mut Vec<(ScreenRect, bool)>);
    let mut mi: MONITORINFO = std::mem::zeroed();
    mi.cbSize = size_of::<MONITORINFO>() as u32;
    if GetMonitorInfoW(hmon, &mut mi) != 0 {
        let m = mi.rcMonitor;
        if m.right > m.left && m.bottom > m.top {
            out.push((
                ScreenRect { left: m.left, top: m.top, right: m.right, bottom: m.bottom },
                mi.dwFlags & 1 != 0,
            ));
        }
    }
    1
}

/// `(origin x, origin y, built-in panel)` from the active display paths.
fn output_kinds() -> Vec<(i32, i32, bool)> {
    use windows_sys::Win32::Devices::Display::{
        DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
        DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_TARGET_DEVICE_NAME,
        QDC_ONLY_ACTIVE_PATHS,
    };
    unsafe {
        let mut path_count = 0u32;
        let mut mode_count = 0u32;
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count) != 0 {
            return Vec::new();
        }
        if path_count == 0 || mode_count == 0 {
            return Vec::new();
        }
        let mut paths = vec![std::mem::zeroed::<DISPLAYCONFIG_PATH_INFO>(); path_count as usize];
        let mut modes = vec![std::mem::zeroed::<DISPLAYCONFIG_MODE_INFO>(); mode_count as usize];
        let rc = QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut path_count,
            paths.as_mut_ptr(),
            &mut mode_count,
            modes.as_mut_ptr(),
            std::ptr::null_mut(),
        );
        if rc != 0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        for path in paths.iter().take(path_count as usize) {
            let idx = path.sourceInfo.Anonymous.modeInfoIdx as usize;
            if idx >= modes.len() || modes[idx].infoType != DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE {
                continue;
            }
            let src = modes[idx].Anonymous.sourceMode;
            let mut name: DISPLAYCONFIG_TARGET_DEVICE_NAME = std::mem::zeroed();
            name.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
            name.header.size = size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
            name.header.adapterId = path.targetInfo.adapterId;
            name.header.id = path.targetInfo.id;
            let internal = if DisplayConfigGetDeviceInfo(&mut name.header) == 0 {
                name.outputTechnology == -2147483648
            } else {
                path.targetInfo.outputTechnology == -2147483648
            };
            out.push((src.position.x, src.position.y, internal));
        }
        out
    }
}

unsafe extern "system" fn enum_monitor(
    hmon: HMONITOR,
    _hdc: HDC,
    _rc: *mut RECT,
    data: LPARAM,
) -> i32 {
    let out = &mut *(data as *mut Vec<ScreenRect>);
    let mut mi: MONITORINFO = std::mem::zeroed();
    mi.cbSize = size_of::<MONITORINFO>() as u32;
    if GetMonitorInfoW(hmon, &mut mi) != 0 {
        let m = mi.rcMonitor;
        if m.right > m.left && m.bottom > m.top {
            out.push(ScreenRect {
                left: m.left,
                top: m.top,
                right: m.right,
                bottom: m.bottom,
            });
        }
    }
    1
}

/// True when the foreground window covers its monitor (exclusive / borderless fullscreen).
pub fn foreground_is_fullscreen() -> bool {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return false;
        }
        let mut class = [0u16; 64];
        let n = GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32);
        if n > 0 {
            let class = String::from_utf16_lossy(&class[..n as usize]);
            if matches!(class.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") {
                return false;
            }
        }
        let mut wr = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        if GetWindowRect(hwnd, &mut wr) == 0 {
            return false;
        }
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if mon.is_null() {
            return false;
        }
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(mon, &mut mi) == 0 {
            return false;
        }
        let m = mi.rcMonitor;
        const TOL: i32 = 8;
        wr.left <= m.left + TOL
            && wr.top <= m.top + TOL
            && wr.right >= m.right - TOL
            && wr.bottom >= m.bottom - TOL
    }
}

/// True on the lock / UAC / Winlogon desktop (Win+L). Best-effort.
pub fn workstation_locked() -> bool {
    use windows_sys::Win32::System::StationsAndDesktops::{
        CloseDesktop, GetUserObjectInformationW, OpenInputDesktop,
    };
    const DESKTOP_READOBJECTS: u32 = 0x0001;
    const UOI_NAME: i32 = 2;
    unsafe {
        let desk = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
        if desk.is_null() {
            return true;
        }
        let mut buf = [0u16; 64];
        let mut need = 0u32;
        let ok = GetUserObjectInformationW(
            desk,
            UOI_NAME,
            buf.as_mut_ptr().cast(),
            (buf.len() * 2) as u32,
            &mut need,
        );
        CloseDesktop(desk);
        if ok == 0 {
            return false;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let name = String::from_utf16_lossy(&buf[..len]);
        name.eq_ignore_ascii_case("Winlogon") || name.to_ascii_lowercase().contains("winlogon")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r() -> ScreenRect {
        ScreenRect { left: 0, top: 0, right: 1920, bottom: 1080 }
    }

    #[test]
    fn hotkey_home_is_monitor_beside_peer() {
        let laptop = ScreenRect { left: -1920, top: 0, right: 0, bottom: 1080 };
        let monitor = r();
        let d = Desktop::from_monitors(vec![laptop, monitor]);
        assert_eq!(d.monitor_facing(Edge::Right), Some(monitor));
        assert_eq!(d.monitor_facing(Edge::Left), Some(laptop));
        assert_eq!(d.monitor_facing(Edge::Right).unwrap().center(), (960, 540));
    }

    #[test]
    fn edges() {
        assert_eq!(r().edge_hit(0, 540), Some((Edge::Left, 540.0 / 1079.0)));
        assert_eq!(r().edge_hit(1919, 0).map(|e| e.0), Some(Edge::Right));
        assert_eq!(r().edge_hit(960, 0).map(|e| e.0), Some(Edge::Top));
        assert_eq!(r().edge_hit(960, 1079).map(|e| e.0), Some(Edge::Bottom));
        assert_eq!(r().edge_hit(960, 540), None);
    }

    #[test]
    fn crossing_and_placement() {
        assert!(r().crosses(Edge::Left, -1, 10));
        assert!(!r().crosses(Edge::Left, 0, 10));
        assert!(r().crosses(Edge::Right, 1920, 10));
        assert_eq!(r().point_on_edge(Edge::Left, 0.5, 1), (1, 540));
        assert_eq!(r().point_on_edge(Edge::Bottom, 1.0, 2), (1919, 1077));
    }

    #[test]
    fn frac_placement() {
        let r = r();
        assert_eq!(r.point_from_frac(0.5, 0.5, 0), (960, 540));
        assert_eq!(r.point_from_frac(0.0, 0.0, 2), (2, 2));
        assert_eq!(r.point_from_frac(1.0, 1.0, 2), (1917, 1077));
        let (fx, fy) = r.frac_of(960, 540);
        assert!((fx - 0.5).abs() < 0.01 && (fy - 0.5).abs() < 0.01);
    }

    #[test]
    fn corner_blind_spot() {
        let r = r();
        assert_eq!(r.edge_hit_filtered(0, 540, 8).map(|e| e.0), Some(Edge::Left));
        assert_eq!(r.edge_hit_filtered(0, 3, 8), None);
        assert_eq!(r.edge_hit_filtered(0, 1077, 8), None);
        assert_eq!(r.edge_hit_filtered(1919, 540, 0).map(|e| e.0), Some(Edge::Right));
    }

    fn one() -> Desktop {
        Desktop::from_monitors(vec![r()])
    }

    /// Left monitor is full height; the right monitor only covers the top half.
    fn l_shape() -> Desktop {
        Desktop::from_monitors(vec![
            ScreenRect { left: 0, top: 0, right: 1920, bottom: 2160 },
            ScreenRect { left: 1920, top: 0, right: 3840, bottom: 1080 },
        ])
    }

    #[test]
    fn single_monitor_matches_bounding_box() {
        let d = one();
        let samples = [(0, 540), (1919, 540), (960, 0), (960, 1079), (960, 540), (0, 3), (0, 1077), (8, 0)];
        for (x, y) in samples {
            assert_eq!(
                d.outer_edge_hit(x, y, 8),
                r().edge_hit_filtered(x, y, 8),
                "({x},{y})"
            );
        }
        assert_eq!(d.point_on_outer(Edge::Left, 0.5, 1), r().point_on_edge(Edge::Left, 0.5, 1));
        assert_eq!(d.point_on_outer(Edge::Bottom, 1.0, 2), r().point_on_edge(Edge::Bottom, 1.0, 2));
    }

    #[test]
    fn l_shape_ignores_seams_and_notch() {
        let d = l_shape();
        assert_eq!(d.outer_edge_hit(0, 1000, 8).map(|e| e.0), Some(Edge::Left));
        assert_eq!(d.outer_edge_hit(1919, 500, 8), None, "shared edge with the right monitor");
        assert_eq!(d.outer_edge_hit(1919, 1079, 8), None, "shared with the right monitor");
        assert_eq!(d.outer_edge_hit(1919, 1087, 8), None, "still inside the corner blind of the notch");
        assert_eq!(d.outer_edge_hit(1919, 1500, 8).map(|e| e.0), Some(Edge::Right));
        assert_eq!(d.outer_edge_hit(960, 2159, 8).map(|e| e.0), Some(Edge::Bottom));
        assert_eq!(d.outer_edge_hit(2000, 1079, 8).map(|e| e.0), Some(Edge::Bottom), "short monitor's outer bottom");
        let (x, y) = d.point_on_outer(Edge::Bottom, 0.9, 2);
        assert!(d.contains(x, y), "landing ({x},{y}) fell in the empty corner");
    }

    #[test]
    fn step_stays_on_monitors() {
        let d = l_shape();
        assert!(matches!(
            d.step(100, 2100, 100, 2300, Some(Edge::Bottom)),
            CursorStep::Leave { edge: Edge::Bottom, .. }
        ));
        assert!(matches!(d.step(100, 2100, 100, 2300, Some(Edge::Right)), CursorStep::Stay(100, 2159)));
        assert!(matches!(d.step(1800, 100, 2000, 100, Some(Edge::Right)), CursorStep::Stay(2000, 100)));
        let (x, y) = d.clamp_into(3000, 2000);
        assert!(d.contains(x, y));
    }
}
