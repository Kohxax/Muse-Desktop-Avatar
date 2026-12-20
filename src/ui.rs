use crate::{
    avatar,
    chat::{self, Event},
    render::*,
    video::{self, Clip},
};
use anyhow::{Result, ensure};
use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    ptr::{null, null_mut},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{Media::MediaFoundation::*, System::WinRT::*};
use windows_sys::Win32::UI::Controls::{DRAWITEMSTRUCT, EM_SETCUEBANNER, EM_SETLIMITTEXT, ODS_SELECTED, ODS_DISABLED};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{HiDpi::*, Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
    },
    core::w,
};

const TRAY: u32 = WM_APP + 1;
const ACTION: u32 = WM_APP + 2;
const MENU: u32 = WM_APP + 3;
const SHOW: u32 = WM_APP + 4;
const REPLY: u32 = WM_APP + 5;
const APPLY: u32 = WM_APP + 6;
const RESET: u32 = WM_APP + 7;
const EXIT: u32 = WM_APP + 8;
const TOGGLE_TOPMOST: u32 = WM_APP + 9;
const EDIT_CLASS: windows_sys::core::PCWSTR = w!("MuseDesktopChat");
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_CLOSE => {
                PostQuitMessage(0);
                0
            }
            TRAY => {
                match lp as u32 {
                    WM_LBUTTONUP => {
                        PostMessageW(hwnd, SHOW, 0, 0);
                    }
                    WM_RBUTTONUP => {
                        PostMessageW(hwnd, MENU, 0, 0);
                    }
                    _ => {}
                }
                0
            }
            WM_DISPLAYCHANGE | WM_SETTINGCHANGE => {
                PostMessageW(hwnd, RESET, 0, 0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}
const CREAM: u32 = 0x00ebf7ff;
const INK: u32 = 0x00324058;
const PAPER: u32 = 0x00ffffff;

unsafe extern "system" fn editor_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_CLOSE => {
                ShowWindow(hwnd, SW_HIDE);
                0
            }
            WM_LBUTTONDOWN => DefWindowProcW(hwnd, WM_NCLBUTTONDOWN, HTCAPTION as _, lp),
            WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
                let dc = wp as HDC;
                let color = if GetDlgCtrlID(lp as HWND) == 4 { CREAM } else { PAPER };
                SetTextColor(dc, INK);
                SetBkColor(dc, color);
                SetDCBrushColor(dc, color);
                GetStockObject(DC_BRUSH) as _
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                let brush = GetStockObject(DC_BRUSH);
                let old = SelectObject(dc, brush);
                let pen = SelectObject(dc, GetStockObject(NULL_PEN));
                SetDCBrushColor(dc, CREAM);
                FillRect(dc, &ps.rcPaint, brush);
                SetDCBrushColor(dc, PAPER);
                RoundRect(dc, 14, 50, 406, 204, 32, 32);
                RoundRect(dc, 14, 216, 316, 258, 42, 42);
                // Jolly's hood, eyes and cheeks.
                SetDCBrushColor(dc, 0x00a1d9ff);
                Ellipse(dc, 17, 8, 53, 44);
                SetDCBrushColor(dc, CREAM);
                Ellipse(dc, 20, 14, 50, 41);
                SetDCBrushColor(dc, INK);
                Ellipse(dc, 28, 23, 32, 29);
                Ellipse(dc, 38, 23, 42, 29);
                SetDCBrushColor(dc, 0x009fa5ff);
                Ellipse(dc, 23, 29, 30, 33);
                Ellipse(dc, 40, 29, 47, 33);
                SelectObject(dc, pen);
                SelectObject(dc, old);
                EndPaint(hwnd, &ps);
                0
            }
            WM_DRAWITEM => {
                let item = &*(lp as *const DRAWITEMSTRUCT);
                let dc = item.hDC;
                let mut r = item.rcItem;
                let close = item.CtlID == 5;
                let color = if item.itemState & ODS_DISABLED != 0 {
                    0x00d3dceb
                } else if item.itemState & ODS_SELECTED != 0 {
                    0x00828bf1
                } else if close {
                    CREAM
                } else {
                    0x00a6afff
                };
                let brush = GetStockObject(DC_BRUSH);
                let old = SelectObject(dc, brush);
                let pen = SelectObject(dc, GetStockObject(NULL_PEN));
                SetDCBrushColor(dc, CREAM);
                FillRect(dc, &r, brush);
                SetDCBrushColor(dc, color);
                RoundRect(dc, 0, 0, r.right, r.bottom, r.bottom, r.bottom);
                let font = SelectObject(dc, SendMessageW(item.hwndItem, WM_GETFONT, 0, 0) as HFONT);
                SetBkMode(dc, TRANSPARENT as _);
                SetTextColor(dc, INK);
                DrawTextW(dc, if close { w!("×") } else { w!("送信") }, -1, &mut r,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                SelectObject(dc, font);
                SelectObject(dc, pen);
                SelectObject(dc, old);
                1
            }
            WM_COMMAND if wp & 65535 == 5 => {
                ShowWindow(hwnd, SW_HIDE);
                0
            }
            WM_COMMAND if wp & 65535 == 1 => {
                PostMessageW(GetWindow(hwnd, GW_OWNER), APPLY, 0, 0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}
fn screen(p: POINT) -> RECT {
    unsafe {
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as _,
            ..Default::default()
        };
        GetMonitorInfoW(MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST), &mut info);
        info.rcWork
    }
}
fn home() -> POINT {
    let area = screen(POINT::default());
    POINT {
        x: area.right - WIDTH - 12,
        y: area.bottom - HEIGHT,
    }
}
fn constrain(p: POINT) -> POINT {
    let area = screen(POINT {
        x: p.x + WIDTH / 2,
        y: p.y + HEIGHT - EDGE / 2,
    });
    POINT {
        x: p.x.clamp(area.left, (area.right - WIDTH).max(area.left)),
        y: p.y.clamp(area.top, (area.bottom - HEIGHT).max(area.top)),
    }
}
fn cursor() -> POINT {
    unsafe {
        let mut p = POINT::default();
        GetCursorPos(&mut p);
        p
    }
}
fn position_file() -> Option<PathBuf> {
    crate::account::directory()
        .ok()
        .map(|p| p.join("position.txt"))
}
fn position() -> Option<POINT> {
    let s = std::fs::read_to_string(position_file()?).ok()?;
    let (x, y) = s.split_once(',')?;
    Some(constrain(POINT {
        x: x.parse().ok()?,
        y: y.parse().ok()?,
    }))
}
fn context(hwnd: HWND, visible: bool, online: bool, topmost: bool) {
    unsafe {
        let menu = CreatePopupMenu();
        AppendMenuW(
            menu,
            MF_STRING,
            SHOW as _,
            if visible {
                w!("非表示")
            } else {
                w!("表示")
            },
        );
        AppendMenuW(
            menu,
            if online { MF_STRING } else { MF_GRAYED },
            REPLY as _,
            w!("メッセージを送る…"),
        );
        AppendMenuW(
            menu,
            MF_STRING | if topmost { MF_CHECKED } else { MF_UNCHECKED },
            TOGGLE_TOPMOST as _,
            w!("最前面に固定"),
        );
        AppendMenuW(menu, MF_STRING, RESET as _, w!("右下に戻す"));
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        AppendMenuW(menu, MF_STRING, EXIT as _, w!("終了"));
        let p = cursor();
        SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            p.x,
            p.y,
            0,
            hwnd,
            null(),
        );
        DestroyMenu(menu);
        if cmd > 0 {
            PostMessageW(hwnd, cmd as _, 0, 0);
        }
    }
}
struct Editor {
    hwnd: HWND,
    input: HWND,
    send: HWND,
    history: HWND,
    title: HWND,
    font: HFONT,
}
impl Editor {
    fn create(owner: HWND, instance: HINSTANCE) -> Self {
        unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                EDIT_CLASS,
                w!("Muse"),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                420,
                272,
                owner,
                null_mut(),
                instance,
                null(),
            );
            SetWindowRgn(hwnd, CreateRoundRectRgn(0, 0, 421, 273, 44, 44), 0);
            let font = CreateFontW(-17, 0, 0, 0, 500, 0, 0, 0, 1, 0, 0, 5, 0, w!("Yu Gothic UI"));
            let control = |class, style, x, y, width, height, id: usize, label| {
                let h = CreateWindowExW(
                    0,
                    class,
                    label,
                    WS_CHILD | WS_VISIBLE | style,
                    x,
                    y,
                    width,
                    height,
                    hwnd,
                    id as HMENU,
                    instance,
                    null(),
                );
                SendMessageW(h, WM_SETFONT, font as _, 1);
                h
            };
            let title = control(w!("STATIC"), 0x4080 /* SS_ENDELLIPSIS | SS_NOPREFIX */, 64, 14, 300, 26, 4, w!("Muse"));
            let button = BS_OWNERDRAW as u32 | WS_TABSTOP;
            control(w!("BUTTON"), button, 370, 8, 34, 34, 5, w!("閉じる"));
            let history = control(
                w!("EDIT"), ES_MULTILINE as u32 | ES_READONLY as u32 | WS_VSCROLL,
                30, 64, 362, 126, 3, w!(""),
            );
            let input = control(
                w!("EDIT"), ES_AUTOHSCROLL as u32 | WS_TABSTOP,
                30, 226, 270, 24, 2, w!(""),
            );
            SendMessageW(input, EM_SETLIMITTEXT, 4096, 0);
            SendMessageW(input, EM_SETCUEBANNER, 1, w!("メッセージを書く") as _);
            let send = control(w!("BUTTON"), button, 326, 216, 80, 42, 1, w!("送信"));
            Self {
                title,
                font,
                hwnd,
                input,
                send,
                history,
            }
        }
    }
    fn show(&self, p: POINT) {
        unsafe {
            let area = screen(POINT {
                x: p.x + WIDTH / 2,
                y: p.y + HEIGHT / 2,
            });
            SetWindowPos(
                self.hwnd,
                HWND_TOP,
                (p.x - 50).clamp(area.left, (area.right - 420).max(area.left)),
                (p.y + TOP - 280).max(area.top),
                0,
                0,
                SWP_NOSIZE | SWP_SHOWWINDOW,
            );
            SetForegroundWindow(self.hwnd);
            SetFocus(self.input);
        }
    }
    fn text(&self) -> String {
        unsafe {
            let mut text = [0u16; 4097];
            let n = GetWindowTextW(self.input, text.as_mut_ptr(), 4097);
            String::from_utf16_lossy(&text[..n as usize]).trim().into()
        }
    }
}

fn load(dir: PathBuf, out: mpsc::Sender<(PathBuf, usize, Clip)>) {
    thread::spawn(move || unsafe {
        if RoInitialize(RO_INIT_MULTITHREADED).is_err() {
            return;
        }
        if MFStartup(MF_VERSION, MFSTARTUP_FULL).is_ok() {
            for i in [1, 0, 2, 3] {
                if let Ok(clip) = video::decode(&dir, avatar::MOTIONS[i], EDGE as u32) {
                    if out.send((dir.clone(), i, clip)).is_err() {
                        break;
                    }
                }
            }
            let _ = MFShutdown();
        }
        RoUninitialize();
    });
}

pub fn run() -> Result<()> {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let name = w!("MuseDesktopAvatar");
        let old = FindWindowW(name, null());
        if !old.is_null() {
            PostMessageW(old, RESET, 0, 0);
            return Ok(());
        }
        let instance = GetModuleHandleW(null());
        let class = WNDCLASSW {
            hInstance: instance,
            lpszClassName: name,
            lpfnWndProc: Some(proc),
            hCursor: LoadCursorW(null_mut(), IDC_HAND),
            ..Default::default()
        };
        RegisterClassW(&class);
        RegisterClassW(&WNDCLASSW {
            lpszClassName: EDIT_CLASS,
            lpfnWndProc: Some(editor_proc),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),

            ..class
        });
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            name,
            w!("Muse Desktop"),
            WS_POPUP,
            0,
            0,
            WIDTH,
            HEIGHT,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        ensure!(!hwnd.is_null(), "ウィンドウ作成失敗");
        let editor = Editor::create(hwnd, instance);
        let mut dir =
            avatar::current().or_else(|_| avatar::sync(&mut crate::client::Client::open()?))?;
        let mut still = image::open(dir.join("still.png"))?
            .resize_exact(
                EDGE as u32,
                EDGE as u32,
                image::imageops::FilterType::Lanczos3,
            )
            .to_rgba8();
        let surface = Surface::new()?;
        let mut pos = position().unwrap_or_else(home);
        surface.paint(hwnd, pos, &still, 0, 0)?;
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let mut tray = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as _,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: TRAY,
            hIcon: surface.icon(&still),
            ..Default::default()
        };
        let tip = wide("Muse Desktop");
        tray.szTip[..tip.len()].copy_from_slice(&tip);
        Shell_NotifyIconW(NIM_ADD, &tray);
        let (media, frames) = mpsc::channel();
        let mut clips: [Option<Clip>; 4] = Default::default();
        load(dir.clone(), media.clone());
        let (tx, events) = mpsc::channel();
        let (input, rx) = mpsc::channel();
        thread::spawn(move || chat::run(tx, rx));
        let mut online = false;
        let mut topmost = false;
        let mut sending = false;
        let mut drag: Option<(POINT, POINT, bool)> = None;
        let mut motion = 0;
        let mut began = Instant::now();
        let mut unread = VecDeque::new();
        let mut session = String::new();
        let mut drafts = HashMap::new();
        let mut main_message = String::new();
        let mut visible = true;
        let mut dirty = true;
        let mut previous = 0;
        let mut stroked = 0;
        let mut last_hover = cursor();
        let mut hover_time = Instant::now();
        SetTimer(hwnd, 1, 21, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            let mut action = msg.message;
            if msg.hwnd == editor.input && action == WM_KEYDOWN && msg.wParam == VK_RETURN as usize
            {
                action = APPLY
            } else if msg.hwnd != hwnd {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
                continue;
            }
            match action {
                WM_TIMER => {
                    while let Ok(event) = events.try_recv() {
                        match event {
                            Event::Online(value) => {
                                online = value;
                                if !online && sending {
                                    sending = false;
                                    EnableWindow(editor.input, 1);
                                    SetWindowTextW(
                                        editor.title,
                                        w!("Muse — 送信結果を確認できません"),
                                    );
                                }
                                if online
                                    && let Ok(new_dir) = avatar::current()
                                    && new_dir != dir
                                    && let Ok(im) = image::open(new_dir.join("still.png"))
                                {
                                    dir = new_dir;
                                    still = im
                                        .resize_exact(
                                            EDGE as u32,
                                            EDGE as u32,
                                            image::imageops::FilterType::Lanczos3,
                                        )
                                        .to_rgba8();
                                    clips = Default::default();
                                    load(dir.clone(), media.clone());
                                    dirty = true;
                                    let old_icon = tray.hIcon;
                                    tray.hIcon = surface.icon(&still);
                                    Shell_NotifyIconW(NIM_MODIFY, &tray);
                                    DestroyIcon(old_icon);
                                }
                            }
                            Event::Sent(ok) => {
                                sending = false;
                                EnableWindow(editor.input, 1);
                                if ok {
                                    SetWindowTextW(editor.input, w!(""));
                                    SetWindowTextW(editor.title, w!("Muse"));
                                    ShowWindow(editor.hwnd, SW_HIDE);
                                    motion = 3;
                                    began = Instant::now();
                                } else {
                                    SetWindowTextW(editor.title, w!("Muse — 送信できませんでした"));
                                }
                            }
                            Event::Reply(source, text) => {
                                unread.push_back((source, text));
                                motion = 1;
                                began = Instant::now();
                                dirty = true;
                            }
                            Event::Working => {
                                motion = 3;
                                began = Instant::now();
                            }
                        }
                        EnableWindow(editor.send, (online && !sending) as i32);
                    }
                    while let Ok((owner, i, clip)) = frames.try_recv() {
                        if owner != dir {
                            continue;
                        }
                        clips[i] = Some(clip);
                        dirty = true;
                        if i == 1 && motion == 0 && clips[0].is_none() {
                            motion = 1;
                            began = Instant::now();
                        }
                    }
                    if !visible {
                        continue;
                    }
                    let elapsed = began.elapsed().as_millis() as u64;
                    if motion != 0 && elapsed > if motion == 3 { 30000 } else { 5040 } {
                        motion = 0;
                        began = Instant::now();
                        dirty = true;
                    }
                    let clip = clips[motion].as_ref().or(clips[0].as_ref());
                    let index = clip.map_or(0, |v| (elapsed / v.ms) as usize % v.frames.len());
                    let stamp = motion * 1000 + index;
                    if !dirty && previous == stamp && unread.is_empty() {
                        continue;
                    }
                    let image = clip.map_or(&still, |c| &c.frames[index]);
                    let rise = if !unread.is_empty() {
                        ((elapsed as f32 / 180.).sin().max(0.) * 9.) as i32
                    } else {
                        0
                    };
                    surface.paint(hwnd, pos, image, unread.len(), rise)?;
                    previous = stamp;
                    dirty = false;
                }
                WM_LBUTTONDOWN => {
                    SetCapture(hwnd);
                    drag = Some((cursor(), pos, false));
                }
                WM_MOUSEMOVE => {
                    let p = cursor();
                    if let Some((start, origin, moved)) = &mut drag {
                        let (dx, dy) = (p.x - start.x, p.y - start.y);
                        if dx.abs() + dy.abs() > 5 || *moved {
                            *moved = true;
                            pos = constrain(POINT {
                                x: origin.x + dx,
                                y: origin.y + dy,
                            });
                            SetWindowPos(
                                hwnd,
                                HWND_TOP,
                                pos.x,
                                pos.y,
                                0,
                                0,
                                SWP_NOSIZE | SWP_NOACTIVATE,
                            );
                        }
                    } else {
                        let d = (last_hover.x - p.x).abs() + (last_hover.y - p.y).abs();
                        if hover_time.elapsed() > Duration::from_millis(220) || d > 80 {
                            stroked = 0
                        } else {
                            stroked += d
                        }
                        if stroked > 260 && motion == 0 {
                            motion = 2;
                            began = Instant::now();
                            stroked = 0;
                        }
                        hover_time = Instant::now();
                        last_hover = p;
                    }
                }
                WM_LBUTTONUP => {
                    ReleaseCapture();
                    if let Some((_, _, moved)) = drag.take() {
                        if moved {
                            if let Some(file) = position_file() {
                                let _ = std::fs::write(file, format!("{},{}", pos.x, pos.y));
                            }
                        } else {
                            PostMessageW(hwnd, ACTION, 0, 0);
                        }
                    }
                }
                ACTION if unread.is_empty() => {
                    motion = 2;
                    began = Instant::now();
                    dirty = true;
                }
                WM_RBUTTONUP | MENU => context(hwnd, visible, online, topmost),
                TOGGLE_TOPMOST => {
                    if SetWindowPos(
                        hwnd,
                        if topmost { HWND_NOTOPMOST } else { HWND_TOPMOST },
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    ) != 0
                    {
                        topmost = !topmost;
                    }
                }
                RESET | SHOW => {
                    if action == RESET {
                        pos = home();
                        visible = true;
                        if let Some(file) = position_file() {
                            let _ = std::fs::write(file, format!("{},{}", pos.x, pos.y));
                        }
                    } else {
                        visible = !visible;
                    }
                    ShowWindow(hwnd, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE });
                    SetTimer(hwnd, 1, if visible { 21 } else { 500 }, None);
                    dirty = true;
                }
                ACTION | REPLY => {
                    if !sending {
                        let (source, text) = if action == ACTION {
                            unread.pop_front().unwrap()
                        } else {
                            (String::new(), main_message.clone())
                        };
                        if source != session {
                            drafts.insert(session, editor.text());
                            session = source;
                            let draft = drafts.remove(&session).unwrap_or_default();
                            SetWindowTextW(editor.input, wide(&draft).as_ptr());
                        }
                        let title = if session.is_empty() {
                            main_message = text.clone();
                            String::from("Muse")
                        } else {
                            format!("Muse  ·  {session}")
                        };
                        SetWindowTextW(editor.title, wide(&title).as_ptr());
                        SetWindowTextW(editor.history, wide(&text.replace("\r\n", "\n").replace('\n', "\r\n")).as_ptr());
                        dirty = true;
                    }
                    editor.show(pos);
                }
                APPLY if online && !sending => {
                    let text = editor.text();
                    if !text.is_empty() && input.send((session.clone(), text)).is_ok() {
                        sending = true;
                        EnableWindow(editor.send, 0);
                        EnableWindow(editor.input, 0);
                    }
                }
                EXIT => break,
                _ => {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
        Shell_NotifyIconW(NIM_DELETE, &tray);
        DestroyIcon(tray.hIcon);
        DestroyWindow(hwnd);
        DeleteObject(editor.font);
        Ok(())
    }
}
