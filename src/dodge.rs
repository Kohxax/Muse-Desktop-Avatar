use crate::render::{EDGE, TOP, WIDTH};
use std::ptr::null_mut;
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    core::BOOL,
};

struct EnumCtx {
    self_hwnd: HWND,
    rects: Vec<RECT>,
}

fn is_ignored_class(hwnd: HWND) -> bool {
    unsafe {
        let mut buf = [0u16; 64];
        let n = GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        if n <= 0 {
            return false;
        }
        let name = String::from_utf16_lossy(&buf[..n as usize]);
        matches!(
            name.as_str(),
            "Shell_TrayWnd"
                | "Shell_SecondaryTrayWnd"
                | "Progman"
                | "WorkerW"
                | "NotifyIconOverflowWindow"
                | "Windows.UI.Core.CoreWindow"
                | "ApplicationManager_ImmersiveShellWindow"
                | "EdgeUiInputTopWndClass"
                | "EdgeUiInputWndClass"
        )
    }
}

unsafe extern "system" fn collect_front_windows(hwnd: HWND, lp: LPARAM) -> BOOL {
    unsafe {
        let ctx = &mut *(lp as *mut EnumCtx);
        // EnumWindows iterates top-to-bottom in Z-order; stop once we reach ourselves.
        if hwnd == ctx.self_hwnd {
            return 0;
        }
        if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
            return 1;
        }
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if ex & WS_EX_TOOLWINDOW != 0 {
            return 1;
        }
        if (ex & WS_EX_LAYERED != 0) && (ex & WS_EX_TRANSPARENT != 0) {
            return 1;
        }
        let mut cloaked: u32 = 0;
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED as u32,
            (&mut cloaked as *mut u32).cast(),
            size_of::<u32>() as u32,
        ) == 0
            && cloaked != 0
        {
            return 1;
        }
        if is_ignored_class(hwnd) {
            return 1;
        }
        let mut r = RECT::default();
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            (&mut r as *mut RECT).cast(),
            size_of::<RECT>() as u32,
        ) != 0
        {
            if GetWindowRect(hwnd, &mut r) == 0 {
                return 1;
            }
        }
        if r.right - r.left >= 40 && r.bottom - r.top >= 40 {
            ctx.rects.push(r);
        }
        1
    }
}

unsafe extern "system" fn collect_monitors(
    hmon: HMONITOR,
    _: HDC,
    _: *mut RECT,
    lp: LPARAM,
) -> BOOL {
    unsafe {
        let out = &mut *(lp as *mut Vec<RECT>);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut info) != 0 {
            out.push(info.rcMonitor);
        }
        1
    }
}

fn body_rect(pos: POINT) -> RECT {
    let side_pad = (WIDTH - EDGE) / 2;
    RECT {
        left: pos.x + side_pad + 14,
        top: pos.y + TOP + 14,
        right: pos.x + side_pad + EDGE - 14,
        bottom: pos.y + TOP + EDGE - 8,
    }
}

fn overlap_area(a: RECT, b: RECT) -> i64 {
    let w = (a.right.min(b.right) - a.left.max(b.left)).max(0) as i64;
    let h = (a.bottom.min(b.bottom) - a.top.max(b.top)).max(0) as i64;
    w * h
}

fn occluded_ratio(body: RECT, blockers: &[RECT]) -> f32 {
    let bw = (body.right - body.left).max(1);
    let bh = (body.bottom - body.top).max(1);
    // Sample a 10x10 grid so overlapping blocker windows are not double-counted.
    let mut covered = 0u32;
    let total = 100u32;
    for gy in 0..10 {
        let py = body.top + (bh * (gy * 2 + 1)) / 20;
        for gx in 0..10 {
            let px = body.left + (bw * (gx * 2 + 1)) / 20;
            if blockers
                .iter()
                .any(|r| px >= r.left && px < r.right && py >= r.top && py < r.bottom)
            {
                covered += 1;
            }
        }
    }
    covered as f32 / total as f32
}

pub fn left_button_down() -> bool {
    unsafe { (GetAsyncKeyState(VK_LBUTTON as i32) as u16 & 0x8000) != 0 }
}

pub fn front_blockers(self_hwnd: HWND) -> Vec<RECT> {
    let mut ctx = EnumCtx {
        self_hwnd,
        rects: Vec::new(),
    };
    unsafe {
        EnumWindows(Some(collect_front_windows), (&mut ctx as *mut EnumCtx) as LPARAM);
    }
    ctx.rects
}

pub fn is_occluded(pos: POINT, blockers: &[RECT]) -> bool {
    if blockers.is_empty() {
        return false;
    }
    occluded_ratio(body_rect(pos), blockers) >= 0.25
}

fn find_clear_on_line(mon: RECT, y: i32, current: POINT, blockers: &[RECT]) -> Option<(POINT, i64)> {
    let side_pad = (WIDTH - EDGE) / 2;
    let min_x = mon.left - side_pad;
    let max_x = (mon.right - WIDTH + side_pad).max(min_x);
    let mut best: Option<(POINT, i64)> = None;

    let mut x = min_x;
    loop {
        let cand = POINT { x, y };
        let body = body_rect(cand);
        let clear = blockers.iter().all(|b| overlap_area(body, *b) == 0);
        if clear {
            let dx = (x - current.x) as i64;
            let dy = (y - current.y) as i64;
            let dist2 = dx * dx + dy * dy;
            if best.is_none_or(|(_, d)| dist2 < d) {
                best = Some((cand, dist2));
            }
        }
        if x >= max_x {
            break;
        }
        x = (x + 16).min(max_x);
    }
    best
}

/// Find the nearest unobstructed full-body spot along the monitor bottom line.
/// Returns `Some((target_point, is_cross_monitor))` if a clear spot exists.
pub fn find_evade_target(
    current: POINT,
    current_mon: RECT,
    blockers: &[RECT],
    allow_cross_monitor: bool,
) -> Option<(POINT, bool)> {
    let bottom_y = current_mon.bottom - TOP - EDGE + 8;
    // Prefer staying on the current monitor's bottom line (or current Y if already near bottom).
    let line_y = if (current.y - bottom_y).abs() <= 16 {
        current.y
    } else {
        bottom_y
    };
    if let Some((pt, _)) = find_clear_on_line(current_mon, line_y, current, blockers) {
        return Some((pt, false));
    }
    if line_y != bottom_y {
        if let Some((pt, _)) = find_clear_on_line(current_mon, bottom_y, current, blockers) {
            return Some((pt, false));
        }
    }

    if !allow_cross_monitor {
        return None;
    }

    let mut monitors: Vec<RECT> = Vec::new();
    unsafe {
        EnumDisplayMonitors(
            null_mut(),
            std::ptr::null(),
            Some(collect_monitors),
            (&mut monitors as *mut Vec<RECT>) as LPARAM,
        );
    }
    let mut best_other: Option<(POINT, i64)> = None;
    for mon in monitors {
        if mon.left == current_mon.left
            && mon.top == current_mon.top
            && mon.right == current_mon.right
            && mon.bottom == current_mon.bottom
        {
            continue;
        }
        let y = mon.bottom - TOP - EDGE + 8;
        if let Some((pt, dist2)) = find_clear_on_line(mon, y, current, blockers) {
            if best_other.is_none_or(|(_, d)| dist2 < d) {
                best_other = Some((pt, dist2));
            }
        }
    }
    best_other.map(|(pt, _)| (pt, true))
}
