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

fn is_candidate_window(hwnd: HWND) -> bool {
    unsafe {
        if IsWindow(hwnd) == 0 || IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
            return false;
        }
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if ex & WS_EX_TOOLWINDOW != 0 {
            return false;
        }
        if (ex & WS_EX_LAYERED != 0) && (ex & WS_EX_TRANSPARENT != 0) {
            return false;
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
            return false;
        }
        !is_ignored_class(hwnd)
    }
}

fn window_frame_rect(hwnd: HWND) -> Option<RECT> {
    unsafe {
        let mut r = RECT::default();
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            (&mut r as *mut RECT).cast(),
            size_of::<RECT>() as u32,
        ) != 0
        {
            if GetWindowRect(hwnd, &mut r) == 0 {
                return None;
            }
        }
        if r.right - r.left >= 40 && r.bottom - r.top >= 40 {
            Some(r)
        } else {
            None
        }
    }
}

unsafe extern "system" fn collect_front_windows(hwnd: HWND, lp: LPARAM) -> BOOL {
    unsafe {
        let ctx = &mut *(lp as *mut EnumCtx);
        // EnumWindows iterates top-to-bottom in Z-order; stop once we reach ourselves.
        if hwnd == ctx.self_hwnd {
            return 0;
        }
        if !is_candidate_window(hwnd) {
            return 1;
        }
        if let Some(r) = window_frame_rect(hwnd) {
            ctx.rects.push(r);
        }
        1
    }
}

#[derive(Clone, Copy)]
pub struct PerchTarget {
    pub hwnd: HWND,
    pub snap_y: i32,
    pub rect: RECT,
}

struct PerchEnumCtx {
    self_hwnd: HWND,
    foot_x: i32,
    foot_y: i32,
    found: Option<PerchTarget>,
}

fn perch_match_rect(foot_x: i32, foot_y: i32, r: RECT, mon_top: i32) -> Option<i32> {
    // Window must be wide enough for the mascot to perch cleanly and leave headroom above its top edge.
    if r.right - r.left < 140 || r.top < mon_top + 72 {
        return None;
    }
    if foot_x < r.left + 32 || foot_x > r.right - 32 {
        return None;
    }
    if (foot_y - r.top).abs() <= 34 {
        Some(r.top - TOP - EDGE + 8)
    } else {
        None
    }
}

unsafe extern "system" fn collect_perch_window(hwnd: HWND, lp: LPARAM) -> BOOL {
    unsafe {
        let ctx = &mut *(lp as *mut PerchEnumCtx);
        if hwnd == ctx.self_hwnd || !is_candidate_window(hwnd) {
            return 1;
        }
        let Some(r) = window_frame_rect(hwnd) else {
            return 1;
        };
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        GetMonitorInfoW(
            MonitorFromPoint(
                POINT {
                    x: ctx.foot_x,
                    y: r.top,
                },
                MONITOR_DEFAULTTONEAREST,
            ),
            &mut info,
        );
        if let Some(snap_y) = perch_match_rect(ctx.foot_x, ctx.foot_y, r, info.rcMonitor.top) {
            ctx.found = Some(PerchTarget {
                hwnd,
                snap_y,
                rect: r,
            });
            return 0;
        }
        1
    }
}

/// Find a visible top-level window whose top edge is right beneath the mascot's feet.
pub fn find_window_perch(self_hwnd: HWND, pos: POINT) -> Option<PerchTarget> {
    let foot_x = pos.x + WIDTH / 2;
    let foot_y = pos.y + TOP + EDGE - 8;
    let mut ctx = PerchEnumCtx {
        self_hwnd,
        foot_x,
        foot_y,
        found: None,
    };
    unsafe {
        EnumWindows(
            Some(collect_perch_window),
            (&mut ctx as *mut PerchEnumCtx) as LPARAM,
        );
    }
    ctx.found
}

/// Query the current frame bounds of a window we are perched on, or `None` if it is no longer valid/visible.
pub fn window_perch_rect(hwnd: HWND) -> Option<RECT> {
    if !is_candidate_window(hwnd) {
        return None;
    }
    window_frame_rect(hwnd)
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
        left: pos.x + side_pad + 36,
        top: pos.y + TOP + 14,
        right: pos.x + side_pad + EDGE - 36,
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

fn find_best_on_line(
    mon: RECT,
    y: i32,
    current: POINT,
    blockers: &[RECT],
    max_ratio: f32,
) -> Option<(POINT, u32, i64)> {
    let side_pad = (WIDTH - EDGE) / 2;
    let min_x = mon.left - side_pad;
    let max_x = (mon.right - WIDTH + side_pad).max(min_x);
    let mut best: Option<(POINT, u32, i64)> = None;

    let mut x = min_x;
    loop {
        let cand = POINT { x, y };
        let body = body_rect(cand);
        let ratio_pct = if max_ratio <= 0.0 {
            if blockers.iter().all(|b| overlap_area(body, *b) == 0) {
                Some(0)
            } else {
                None
            }
        } else {
            let r = occluded_ratio(body, blockers);
            if r <= max_ratio {
                Some((r * 100.0).round() as u32)
            } else {
                None
            }
        };
        if let Some(pct) = ratio_pct {
            let dx = (x - current.x) as i64;
            let dy = (y - current.y) as i64;
            let dist2 = dx * dx + dy * dy;
            if best.is_none_or(|(_, bp, bd)| (pct, dist2) < (bp, bd)) {
                best = Some((cand, pct, dist2));
            }
        }
        if x >= max_x {
            break;
        }
        x = (x + 16).min(max_x);
    }
    best
}

fn find_on_current_monitor(
    current: POINT,
    current_mon: RECT,
    blockers: &[RECT],
    max_ratio: f32,
) -> Option<POINT> {
    let bottom_y = current_mon.bottom - TOP - EDGE + 8;
    // Prefer staying on the current monitor's bottom line (or current Y if already near bottom).
    let line_y = if (current.y - bottom_y).abs() <= 16 {
        current.y
    } else {
        bottom_y
    };
    if let Some((pt, _, _)) = find_best_on_line(current_mon, line_y, current, blockers, max_ratio) {
        return Some(pt);
    }
    if line_y != bottom_y {
        if let Some((pt, _, _)) =
            find_best_on_line(current_mon, bottom_y, current, blockers, max_ratio)
        {
            return Some(pt);
        }
    }
    None
}

fn find_on_other_monitors(
    current: POINT,
    current_mon: RECT,
    monitors: &[RECT],
    blockers: &[RECT],
    max_ratio: f32,
) -> Option<POINT> {
    let mut best_other: Option<(POINT, u32, i64)> = None;
    for &mon in monitors {
        if mon.left == current_mon.left
            && mon.top == current_mon.top
            && mon.right == current_mon.right
            && mon.bottom == current_mon.bottom
        {
            continue;
        }
        let y = mon.bottom - TOP - EDGE + 8;
        if let Some((pt, pct, dist2)) = find_best_on_line(mon, y, current, blockers, max_ratio) {
            if best_other.is_none_or(|(_, bp, bd)| (pct, dist2) < (bp, bd)) {
                best_other = Some((pt, pct, dist2));
            }
        }
    }
    best_other.map(|(pt, _, _)| pt)
}

fn find_evade_target_with_monitors(
    current: POINT,
    current_mon: RECT,
    monitors: &[RECT],
    blockers: &[RECT],
    allow_cross_monitor: bool,
) -> Option<(POINT, bool)> {
    // 1. Prefer a completely unobstructed spot on the current monitor.
    if let Some(pt) = find_on_current_monitor(current, current_mon, blockers, 0.0) {
        return Some((pt, false));
    }
    // 2. If cross-monitor is enabled, prefer a completely unobstructed spot on another monitor.
    if allow_cross_monitor {
        if let Some(pt) = find_on_other_monitors(current, current_mon, monitors, blockers, 0.0) {
            return Some((pt, true));
        }
    }
    // 3. Fall back to a spot with minimal overlap (well below the 25% occlusion threshold so we won't ping-pong).
    let current_ratio = occluded_ratio(body_rect(current), blockers);
    let fallback_max = (current_ratio - 0.15).min(0.18);
    if fallback_max > 0.0 {
        if let Some(pt) = find_on_current_monitor(current, current_mon, blockers, fallback_max) {
            return Some((pt, false));
        }
        if allow_cross_monitor {
            if let Some(pt) =
                find_on_other_monitors(current, current_mon, monitors, blockers, fallback_max)
            {
                return Some((pt, true));
            }
        }
    }
    None
}

/// Find the nearest unobstructed (or minimally obstructed) spot along the monitor bottom line.
/// Returns `Some((target_point, is_cross_monitor))` if a clear spot exists.
pub fn find_evade_target(
    current: POINT,
    current_mon: RECT,
    blockers: &[RECT],
    allow_cross_monitor: bool,
) -> Option<(POINT, bool)> {
    let mut monitors: Vec<RECT> = Vec::new();
    if allow_cross_monitor {
        unsafe {
            EnumDisplayMonitors(
                null_mut(),
                std::ptr::null(),
                Some(collect_monitors),
                (&mut monitors as *mut Vec<RECT>) as LPARAM,
            );
        }
    }
    find_evade_target_with_monitors(current, current_mon, &monitors, blockers, allow_cross_monitor)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evades_into_narrow_right_gap_instead_of_staying_buried() {
        let left_mon = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        let pos = POINT { x: -469, y: 784 };
        let blockers = vec![
            RECT {
                left: -1725,
                top: 34,
                right: -161,
                bottom: 1059,
            },
            RECT {
                left: -1862,
                top: 82,
                right: -497,
                bottom: 1030,
            },
        ];
        assert!(is_occluded(pos, &blockers));
        let (target, is_cross) =
            find_evade_target_with_monitors(pos, left_mon, &[left_mon], &blockers, false)
                .expect("should move into the 161px gap on the right");
        assert!(!is_cross);
        assert!(target.x > pos.x);
        assert!(!is_occluded(target, &blockers));
    }

    #[test]
    fn stays_put_when_entire_bottom_is_covered() {
        let mon = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let pos = POINT { x: 1600, y: 784 };
        let blockers = vec![RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        }];
        assert!(is_occluded(pos, &blockers));
        assert!(
            find_evade_target_with_monitors(pos, mon, &[mon], &blockers, false).is_none()
        );
    }

    #[test]
    fn perch_snaps_near_window_top_edge_with_headroom() {
        let win = RECT {
            left: 200,
            top: 260,
            right: 900,
            bottom: 860,
        };
        let expected_y = win.top - TOP - EDGE + 8;
        assert_eq!(perch_match_rect(500, 250, win, 0), Some(expected_y));
        assert_eq!(perch_match_rect(500, 320, win, 0), None);
        assert_eq!(perch_match_rect(210, 260, win, 0), None);
        let too_high = RECT {
            left: 200,
            top: 20,
            right: 900,
            bottom: 600,
        };
        assert_eq!(perch_match_rect(500, 20, too_high, 0), None);
    }
}
