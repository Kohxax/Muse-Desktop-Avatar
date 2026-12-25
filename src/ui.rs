use crate::{
    audio::AudioMeter,
    avatar::{self, CALL_IDLE, CELEBRATE, IDLE, MAKING, MOTIONS, WAKING, WORKING},
    chat::{self, Event},
    control::ReactOutcome,
    dodge,
    journal::{CustomAppearance, Journal},
    render::*,
    video::{self, Clip, CustomMedia, CustomPoses, WalkClips},
};
use anyhow::{Result, ensure};
use image::RgbaImage;
use std::{
    path::PathBuf,
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{Media::MediaFoundation::*, System::WinRT::*};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::{LibraryLoader::GetModuleHandleW, Registry::*, SystemInformation::*},
        UI::{HiDpi::*, Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
    },
    core::w,
};

const TRAY: u32 = WM_APP + 1;
const MENU: u32 = WM_APP + 2;
const SHOW: u32 = WM_APP + 3;
const RESET: u32 = WM_APP + 4;
const EXIT: u32 = WM_APP + 5;
const TOGGLE_TOPMOST: u32 = WM_APP + 6;
const TOGGLE_AUTONOMY: u32 = WM_APP + 7;
const TOGGLE_SLEEP: u32 = WM_APP + 8;
const TOGGLE_STARTUP: u32 = WM_APP + 9;
const TOGGLE_CROSS_MONITOR: u32 = WM_APP + 10;
const WAKE_UP: u32 = WM_APP + 11;
const SYNC_AVATAR: u32 = WM_APP + 12;
const TOGGLE_MUSIC_VIBE: u32 = WM_APP + 13;
const TOGGLE_SIT: u32 = WM_APP + 14;

const PBT_APMRESUMESUSPEND: usize = 0x0007;
const PBT_APMRESUMEAUTOMATIC: usize = 0x0012;

const RUN_SUBKEY: windows_sys::core::PCWSTR =
    w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_VALUE: windows_sys::core::PCWSTR = w!("MuseDesktop");

static TOPMOST: AtomicBool = AtomicBool::new(false);

fn apply_zorder(hwnd: HWND, topmost: bool) {
    TOPMOST.store(topmost, Ordering::Relaxed);
    unsafe {
        if topmost {
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        } else {
            SetWindowPos(
                hwnd,
                HWND_NOTOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
            SetWindowPos(
                hwnd,
                HWND_BOTTOM,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }
}

fn follow_perch_zorder(hwnd: HWND, host: HWND) {
    unsafe {
        let above = GetWindow(host, GW_HWNDPREV);
        let is_topmost = |window| GetWindowLongW(window, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST != 0;
        let host_topmost = is_topmost(host);
        let same_band = is_topmost(hwnd) == host_topmost;
        if above == hwnd && same_band {
            return;
        }
        // Bypass our WM_WINDOWPOSCHANGING override only for this placement.
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOSENDCHANGING;
        if !same_band {
            let band = if host_topmost { HWND_TOPMOST } else { HWND_NOTOPMOST };
            SetWindowPos(hwnd, band, 0, 0, 0, 0, flags);
            if above == hwnd {
                return;
            }
        }
        let after = if !above.is_null() && !host_topmost && is_topmost(above) {
            HWND_TOP
        } else {
            above
        };
        SetWindowPos(hwnd, after, 0, 0, 0, 0, flags);
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_WINDOWPOSCHANGING => {
                if !TOPMOST.load(Ordering::Relaxed) && lp != 0 {
                    let wp = &mut *(lp as *mut WINDOWPOS);
                    if (wp.flags & SWP_NOZORDER) == 0 && wp.hwndInsertAfter != HWND_NOTOPMOST {
                        wp.hwndInsertAfter = HWND_BOTTOM;
                    }
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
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
            WM_POWERBROADCAST => {
                if wp == PBT_APMRESUMESUSPEND || wp == PBT_APMRESUMEAUTOMATIC {
                    PostMessageW(hwnd, WAKE_UP, 0, 0);
                }
                1
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

fn monitor_info(p: POINT) -> MONITORINFO {
    unsafe {
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as _,
            ..Default::default()
        };
        GetMonitorInfoW(MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST), &mut info);
        info
    }
}

fn home_on(p: POINT) -> POINT {
    let area = monitor_info(p).rcWork;
    // Align the feet right onto the bottom edge (compensating for the ~8px bottom margin in frames).
    POINT {
        x: area.right - WIDTH + (WIDTH - EDGE) / 2 - 8,
        y: area.bottom - TOP - EDGE + 8,
    }
}

fn home() -> POINT {
    home_on(POINT::default())
}

fn constrain(p: POINT) -> POINT {
    let mon = monitor_info(POINT {
        x: p.x + WIDTH / 2,
        y: p.y + TOP + EDGE / 2,
    })
    .rcMonitor;
    let side_pad = (WIDTH - EDGE) / 2;
    let min_x = mon.left - side_pad;
    let max_x = (mon.right - WIDTH + side_pad).max(min_x);
    let min_y = mon.top - TOP;
    // Stop right when the feet touch the bottom edge of the monitor.
    let max_y = (mon.bottom - TOP - EDGE + 8).max(min_y);
    POINT {
        x: p.x.clamp(min_x, max_x),
        y: p.y.clamp(min_y, max_y),
    }
}

fn cursor() -> POINT {
    unsafe {
        let mut p = POINT::default();
        GetCursorPos(&mut p);
        p
    }
}

fn user_idle_secs() -> f32 {
    unsafe {
        let mut info = LASTINPUTINFO {
            cbSize: size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        if GetLastInputInfo(&mut info) != 0 {
            let now = GetTickCount();
            now.wrapping_sub(info.dwTime) as f32 / 1000.0
        } else {
            0.0
        }
    }
}

fn local_hour() -> u16 {
    unsafe {
        let mut st = SYSTEMTIME::default();
        GetLocalTime(&mut st);
        st.wHour
    }
}

fn position_file() -> Option<PathBuf> {
    crate::account::directory()
        .ok()
        .map(|p| p.join("position.txt"))
}

fn load_position() -> Option<POINT> {
    let s = std::fs::read_to_string(position_file()?).ok()?;
    let (x, y) = s.split_once(',')?;
    Some(constrain(POINT {
        x: x.parse().ok()?,
        y: y.parse().ok()?,
    }))
}

fn save_position(p: POINT) {
    if let Some(file) = position_file() {
        let _ = std::fs::write(file, format!("{},{}", p.x, p.y));
    }
}

#[derive(Clone, Copy)]
struct Settings {
    topmost: bool,
    autonomy: bool,
    cross_monitor: bool,
    music_vibe: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            topmost: false,
            autonomy: true,
            cross_monitor: false,
            music_vibe: false,
        }
    }
}

fn settings_file() -> Option<PathBuf> {
    crate::account::directory()
        .ok()
        .map(|p| p.join("settings.json"))
}

fn load_settings() -> Settings {
    let mut s = Settings::default();
    let Some(path) = settings_file() else {
        return s;
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return s;
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
        return s;
    };
    if let Some(b) = v["topmost"].as_bool() {
        s.topmost = b;
    }
    if let Some(b) = v["autonomy"].as_bool() {
        s.autonomy = b;
    }
    if let Some(b) = v["cross_monitor"].as_bool() {
        s.cross_monitor = b;
    }
    if let Some(b) = v["music_vibe"].as_bool() {
        s.music_vibe = b;
    }
    s
}

fn save_settings(s: Settings) {
    if let Some(path) = settings_file() {
        let data = serde_json::json!({
            "topmost": s.topmost,
            "autonomy": s.autonomy,
            "cross_monitor": s.cross_monitor,
            "music_vibe": s.music_vibe,
        });
        let _ = std::fs::write(path, data.to_string());
    }
}

fn startup_enabled() -> bool {
    unsafe {
        let mut key: HKEY = null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, RUN_SUBKEY, 0, KEY_READ, &mut key) != ERROR_SUCCESS {
            return false;
        }
        let mut kind = 0u32;
        let mut len = 0u32;
        let ok = RegQueryValueExW(key, RUN_VALUE, null_mut(), &mut kind, null_mut(), &mut len)
            == ERROR_SUCCESS
            && kind == REG_SZ
            && len > 2;
        RegCloseKey(key);
        ok
    }
}

fn set_startup(enable: bool) -> bool {
    unsafe {
        let mut key: HKEY = null_mut();
        if RegCreateKeyW(HKEY_CURRENT_USER, RUN_SUBKEY, &mut key) != ERROR_SUCCESS {
            return false;
        }
        let status = if enable {
            let Ok(exe) = std::env::current_exe() else {
                RegCloseKey(key);
                return false;
            };
            let cmd = wide(&format!("\"{}\"", exe.display()));
            RegSetValueExW(
                key,
                RUN_VALUE,
                0,
                REG_SZ,
                cmd.as_ptr().cast(),
                (cmd.len() * size_of::<u16>()) as u32,
            )
        } else {
            let s = RegDeleteValueW(key, RUN_VALUE);
            if s == ERROR_FILE_NOT_FOUND {
                ERROR_SUCCESS
            } else {
                s
            }
        };
        RegCloseKey(key);
        status == ERROR_SUCCESS
    }
}

fn context(
    hwnd: HWND,
    visible: bool,
    topmost: bool,
    autonomy: bool,
    cross_monitor: bool,
    music_vibe: bool,
    sitting: bool,
    sleeping: bool,
    startup: bool,
    syncing: bool,
) {
    unsafe {
        let menu = CreatePopupMenu();
        AppendMenuW(
            menu,
            MF_STRING,
            SHOW as _,
            if visible { w!("非表示") } else { w!("表示") },
        );
        AppendMenuW(
            menu,
            MF_STRING,
            TOGGLE_SIT as _,
            if sitting { w!("立つ") } else { w!("お座り") },
        );
        AppendMenuW(
            menu,
            MF_STRING,
            TOGGLE_SLEEP as _,
            if sleeping { w!("起こす") } else { w!("おやすみ") },
        );
        AppendMenuW(
            menu,
            MF_STRING | if topmost { MF_CHECKED } else { MF_UNCHECKED },
            TOGGLE_TOPMOST as _,
            w!("最前面に固定"),
        );
        AppendMenuW(
            menu,
            MF_STRING | if autonomy { MF_CHECKED } else { MF_UNCHECKED },
            TOGGLE_AUTONOMY as _,
            w!("気ままに動く"),
        );
        AppendMenuW(
            menu,
            (if autonomy { MF_STRING } else { MF_GRAYED })
                | if cross_monitor {
                    MF_CHECKED
                } else {
                    MF_UNCHECKED
                },
            TOGGLE_CROSS_MONITOR as _,
            w!("他モニターにも移動"),
        );
        AppendMenuW(
            menu,
            MF_STRING | if music_vibe { MF_CHECKED } else { MF_UNCHECKED },
            TOGGLE_MUSIC_VIBE as _,
            w!("音にのる"),
        );
        AppendMenuW(
            menu,
            MF_STRING | if startup { MF_CHECKED } else { MF_UNCHECKED },
            TOGGLE_STARTUP as _,
            w!("スタートアップに登録"),
        );
        AppendMenuW(
            menu,
            if syncing { MF_GRAYED } else { MF_STRING },
            SYNC_AVATAR as _,
            if syncing {
                w!("アバターを更新中…")
            } else {
                w!("アバターを更新")
            },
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
        if !topmost {
            apply_zorder(hwnd, false);
        }
        if cmd > 0 {
            PostMessageW(hwnd, cmd as _, 0, 0);
        }
    }
}

struct Rng(u64);
impl Rng {
    fn new() -> Self {
        let seed = unsafe { GetTickCount() as u64 } ^ 0x9e37_79b9_7f4a_7c15;
        Self(seed.max(1))
    }
    fn next_u32(&mut self) -> u32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        (x >> 32) as u32
    }
    fn f32(&mut self) -> f32 {
        (self.next_u32() as f32) / (u32::MAX as f32)
    }
    fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.f32()
    }
}

struct Spring {
    val: f32,
    vel: f32,
    target: f32,
    stiffness: f32,
    damping: f32,
}

impl Spring {
    fn new(val: f32, stiffness: f32, damping: f32) -> Self {
        Self {
            val,
            vel: 0.0,
            target: val,
            stiffness,
            damping,
        }
    }
    fn step(&mut self, dt: f32) {
        let force = (self.target - self.val) * self.stiffness - self.vel * self.damping;
        self.vel += force * dt;
        self.val += self.vel * dt;
    }
    fn settled(&self) -> bool {
        (self.val - self.target).abs() < 0.002 && self.vel.abs() < 0.01
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Life {
    Greeting,
    Idle,
    Sitting,
    Stroll { target_x: f32, dir: f32 },
    Evade { target_x: f32, target_y: f32, dir: f32, speed: f32 },
    Hop { hops: u8, dir: f32 },
    Nod,
    Playing,
    Peek,
    Dozing,
    WorkingRemote,
    NoticeReply,
    ReactPet,
    ReactTickle,
    ReactCelebrate,
    ReactPoke,
    ReactPokeMulti,
}

impl Life {
    fn motion(self) -> usize {
        match self {
            Life::Greeting
            | Life::NoticeReply
            | Life::ReactPet
            | Life::ReactTickle
            | Life::Hop { .. } => WAKING,
            Life::Idle
            | Life::Sitting
            | Life::Stroll { .. }
            | Life::Evade { .. }
            | Life::Nod
            | Life::Dozing
            | Life::ReactPoke => CALL_IDLE,
            Life::Playing => MAKING,
            Life::WorkingRemote => WORKING,
            Life::Peek | Life::ReactPokeMulti => IDLE,
            Life::ReactCelebrate => CELEBRATE,
        }
    }
    fn has_ground_shadow(self) -> bool {
        matches!(self.motion(), CALL_IDLE | WAKING | MAKING)
    }
    fn journal_info(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Life::Greeting => ("greeting", "挨拶", "waking"),
            Life::Idle => ("idle", "待機", "normal"),
            Life::Sitting => ("sitting", "お座り", "relaxed"),
            Life::Stroll { .. } | Life::Evade { .. } => ("walking", "歩行", "normal"),
            Life::Hop { .. } => ("jumping", "ジャンプ", "happy"),
            Life::Nod => ("nodding", "うなずき", "normal"),
            Life::Playing => ("playing", "遊び", "playing"),
            Life::Peek => ("peeking", "覗き込み", "curious"),
            Life::Dozing => ("sleeping", "立ち寝", "sleeping"),
            Life::WorkingRemote => ("working", "作業中", "working"),
            Life::NoticeReply => ("waving", "手を振る", "happy"),
            Life::ReactPet => ("happy", "喜び", "happy"),
            Life::ReactTickle => ("tickled", "くすぐられ反応", "happy"),
            Life::ReactCelebrate => ("celebrating", "お祝い", "celebrating"),
            Life::ReactPoke | Life::ReactPokeMulti => ("poked", "つつかれ反応", "surprised"),
        }
    }
}

enum MediaMsg {
    Motion(PathBuf, usize, Clip),
    Walk(Option<WalkClips>),
    Poses(CustomPoses),
}

fn load_clips(dir: PathBuf, indices: Vec<usize>, out: mpsc::Sender<MediaMsg>) {
    if indices.is_empty() {
        return;
    }
    thread::spawn(move || unsafe {
        if RoInitialize(RO_INIT_MULTITHREADED).is_err() {
            return;
        }
        if MFStartup(MF_VERSION, MFSTARTUP_FULL).is_ok() {
            for i in indices {
                if let Ok(clip) = video::decode(&dir, MOTIONS[i], EDGE as u32) {
                    if out.send(MediaMsg::Motion(dir.clone(), i, clip)).is_err() {
                        break;
                    }
                }
            }
            let _ = MFShutdown();
        }
        RoUninitialize();
    });
}

fn load_custom_media(edge: u32, out: mpsc::Sender<MediaMsg>) {
    thread::spawn(move || unsafe {
        if RoInitialize(RO_INIT_MULTITHREADED).is_err() {
            return;
        }
        if MFStartup(MF_VERSION, MFSTARTUP_FULL).is_ok() {
            let walk = video::load_custom_walk(edge);
            let _ = out.send(MediaMsg::Walk(walk));
            let poses = video::load_custom_poses(edge);
            let _ = out.send(MediaMsg::Poses(poses));
            let _ = MFShutdown();
        }
        RoUninitialize();
    });
}

enum FrameSource<'a> {
    Still(&'a RgbaImage),
    Video(&'a video::Frame),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VisualSlot {
    Lift,
    Pet,
    SitPet,
    Sit,
    Sleep,
    Walk(i8),
    Motion(usize),
}

fn resolve_custom_media<'a>(
    media: &'a CustomMedia,
    base_stamp: usize,
    elapsed_ms: u64,
) -> (FrameSource<'a>, usize) {
    match media {
        CustomMedia::Still(img) => (FrameSource::Still(img), base_stamp),
        CustomMedia::Video(c) => {
            let idx = (elapsed_ms / c.ms) as usize % c.frames.len();
            (FrameSource::Video(&c.frames[idx]), base_stamp + 1 + idx)
        }
    }
}

#[derive(Clone, Copy)]
enum SitFrame {
    Clip(usize),
    Blink(usize),
}

#[allow(clippy::too_many_arguments)]
fn resolve_frame<'a>(
    clips: &'a [Option<Clip>; MOTIONS.len()],
    still: &'a RgbaImage,
    sleep_still: Option<&'a RgbaImage>,
    walk_clips: Option<&'a WalkClips>,
    custom_poses: &'a CustomPoses,
    life: Life,
    is_dragging: bool,
    head_pet_active: bool,
    elapsed_ms: u64,
    pose_elapsed_ms: u64,
    sit_frame_override: Option<SitFrame>,
    ping_pong: bool,
) -> (FrameSource<'a>, usize, bool, VisualSlot) {
    if is_dragging {
        if let Some(media) = custom_poses.lift.as_ref() {
            let (src, stamp) = resolve_custom_media(media, 930_000, pose_elapsed_ms);
            return (src, stamp, false, VisualSlot::Lift);
        }
    }
    if (head_pet_active || life == Life::ReactPet) && life != Life::WorkingRemote {
        if life == Life::Sitting {
            if let Some(img) = custom_poses.sit_pet.as_ref() {
                return (FrameSource::Still(img), 919_000, false, VisualSlot::SitPet);
            }
        }
        if let Some(media) = custom_poses.pet.as_ref() {
            let (src, stamp) = resolve_custom_media(media, 920_000, pose_elapsed_ms);
            return (src, stamp, false, VisualSlot::Pet);
        }
    }
    if life == Life::Sitting {
        if let Some(media) = custom_poses.sit.as_ref() {
            let (src, stamp) = match (media, sit_frame_override) {
                (CustomMedia::Video(c), Some(SitFrame::Clip(idx))) => {
                    let idx = idx.min(c.frames.len() - 1);
                    (FrameSource::Video(&c.frames[idx]), 910_001 + idx)
                }
                (CustomMedia::Video(_), Some(SitFrame::Blink(bidx)))
                    if bidx < custom_poses.sit_blink_frames.len() =>
                {
                    (
                        FrameSource::Video(&custom_poses.sit_blink_frames[bidx]),
                        915_000 + bidx,
                    )
                }
                _ => resolve_custom_media(media, 910_000, elapsed_ms),
            };
            return (src, stamp, false, VisualSlot::Sit);
        }
    }
    if life == Life::Dozing {
        if let Some(img) = sleep_still {
            return (FrameSource::Still(img), 900_000, false, VisualSlot::Sleep);
        }
    }
    if let Life::Stroll { dir, .. } | Life::Evade { dir, .. } = life {
        if let Some((c, flip_x)) = walk_clips.and_then(|w| w.for_dir(dir)) {
            let idx = (elapsed_ms / c.ms) as usize % c.frames.len();
            let stamp = 800_000 + if flip_x { 10_000 } else { 0 } + idx;
            let sign = if dir >= 0.0 { 1 } else { -1 };
            return (FrameSource::Video(&c.frames[idx]), stamp, flip_x, VisualSlot::Walk(sign));
        }
    }
    let motion = life.motion();
    let (actual_motion, clip) = if let Some(c) = clips[motion].as_ref() {
        (motion, Some(c))
    } else if let Some(c) = clips[CALL_IDLE].as_ref() {
        (CALL_IDLE, Some(c))
    } else if let Some(c) = clips[IDLE].as_ref() {
        (IDLE, Some(c))
    } else if let Some(c) = clips[WAKING].as_ref() {
        (WAKING, Some(c))
    } else {
        (motion, None)
    };
    let Some(c) = clip else {
        return (
            FrameSource::Still(still),
            900_001,
            false,
            VisualSlot::Motion(actual_motion),
        );
    };
    let effective_ms = if ping_pong {
        let phase = elapsed_ms % 1100;
        phase.min(1100 - phase)
    } else {
        elapsed_ms
    };
    let idx = (effective_ms / c.ms) as usize % c.frames.len();
    (
        FrameSource::Video(&c.frames[idx]),
        actual_motion * 10000 + idx,
        false,
        VisualSlot::Motion(actual_motion),
    )
}

fn spawn_particle(
    particles: &mut Vec<Particle>,
    kind: ParticleKind,
    x: f32,
    y: f32,
    rng: &mut Rng,
) {
    if particles.len() >= 18 {
        particles.remove(0);
    }
    let (vx, vy, size, life) = match kind {
        ParticleKind::Heart => (
            rng.range(-14.0, 14.0),
            rng.range(-38.0, -24.0),
            rng.range(8.0, 12.0),
            rng.range(1.1, 1.6),
        ),
        ParticleKind::Sparkle => (
            rng.range(-24.0, 24.0),
            rng.range(-34.0, -16.0),
            rng.range(6.5, 10.5),
            rng.range(0.75, 1.2),
        ),
        ParticleKind::Note => (
            rng.range(-12.0, 18.0),
            rng.range(-36.0, -22.0),
            rng.range(8.5, 11.0),
            rng.range(1.2, 1.7),
        ),
        ParticleKind::SleepZ => (
            rng.range(6.0, 14.0),
            rng.range(-20.0, -14.0),
            rng.range(8.0, 11.5),
            rng.range(2.0, 2.6),
        ),
    };
    particles.push(Particle {
        kind,
        x,
        y,
        vx,
        vy,
        size,
        age: 0.0,
        life,
        phase: rng.f32(),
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

        let mut dir =
            avatar::current().or_else(|_| avatar::sync(&mut crate::client::Client::open()?))?;
        let mut still = image::open(dir.join("still.png"))?
            .resize_exact(
                EDGE as u32,
                EDGE as u32,
                image::imageops::FilterType::Lanczos3,
            )
            .to_rgba8();
        let mut sleep_still = video::load_custom_still("sleep", EDGE as u32);
        let surface = Surface::new()?;
        let mut pos = load_position().unwrap_or_else(home);
        let mut anchor = pos;
        let mut walk_x = pos.x as f32;
        let mut walk_y = pos.y as f32;
        let initial = load_settings();
        surface.paint(hwnd, pos, &still, None, Pose::default(), &[])?;
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        apply_zorder(hwnd, initial.topmost);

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
        let mut clips: [Option<Clip>; MOTIONS.len()] = Default::default();
        let mut walk_clips: Option<WalkClips> = None;
        let mut custom_poses = CustomPoses::default();
        let load_order = vec![WAKING, CALL_IDLE, MAKING, WORKING, IDLE, CELEBRATE];
        load_clips(dir.clone(), load_order.clone(), media.clone());
        load_custom_media(EDGE as u32, media.clone());

        let (tx, events) = mpsc::channel();
        let dir_rev = dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        let journal = Journal::load(
            dir_rev,
            CustomAppearance {
                sleep: sleep_still.is_some(),
                ..Default::default()
            },
        );
        let bg_tx = tx.clone();
        let bg_journal = journal.clone();
        thread::spawn(move || chat::run(bg_tx, bg_journal));

        let mut rng = Rng::new();
        let mut topmost = initial.topmost;
        let mut autonomy = initial.autonomy;
        let mut cross_monitor = initial.cross_monitor;
        let mut music_vibe = initial.music_vibe;
        let audio_meter = AudioMeter::new(music_vibe);
        let mut syncing = false;
        let mut visible = true;
        let mut dirty = true;
        // (start_cursor, origin_pos, prev_cursor, moved, min_pos_y_during_drag)
        let mut drag: Option<(POINT, POINT, POINT, bool, i32)> = None;
        // (perched_window_hwnd, rel_x_from_window_left)
        let mut perch: Option<(HWND, i32)> = None;
        let mut manual_sit = false;
        // Calm seated video playback: rest at frame 0 with gentle breathing/sway, native-speed blinks,
        // and occasional full gestures.
        let mut sit_full_playing = false;
        let mut sit_full_began = Instant::now();
        let mut sit_next_full = Instant::now() + Duration::from_secs(3);
        let mut sit_blink_began: Option<Instant> = None;
        let mut sit_next_blink = Instant::now() + Duration::from_secs(2);
        let mut sit_rest_weight = 1.0f32;
        let mut dodge_check = Instant::now();
        let mut occluded_since: Option<Instant> = None;
        let mut evade_cooldown = Instant::now() - Duration::from_secs(10);
        let mut last_wake_greet = Instant::now() - Duration::from_secs(30);
        let mut journal_flush = Instant::now();
        let mut synced_state: (&'static str, &'static str) = ("greeting", "waking");

        let mut life = Life::Greeting;
        let mut state_began = Instant::now();
        let mut state_duration = 4.2f32;
        let mut transition: Option<(RgbaImage, Instant, bool)> = None;
        let mut prev_visual_slot: Option<VisualSlot> = None;
        let mut pose_began = Instant::now();
        struct DrawnState {
            img: RgbaImage,
            flip_x: bool,
        }
        let mut last_drawn = DrawnState {
            img: still.clone(),
            flip_x: false,
        };
        let mut prev_stamp = usize::MAX;
        let mut working_ping = Instant::now();

        // Soft spring physics for pet / poke / lift / bounce feel.
        let mut scale_y = Spring::new(1.0, 190.0, 14.0);
        let mut tilt = Spring::new(0.0, 115.0, 10.5);
        let mut offset_y = Spring::new(0.0, 200.0, 15.0);

        let mut particles: Vec<Particle> = Vec::new();
        let mut ambient_timer = Instant::now();
        let mut last_tick = Instant::now();

        // Short-term touch feel tracking (head slow pet, body tickle, quiet cursor lean).
        let mut last_hover = cursor();
        let mut hover_time = Instant::now();
        let mut last_global_cursor = last_hover;
        let mut last_global_cursor_move = Instant::now();
        let mut pet_charge = 0.0f32;
        let mut pet_deep = 0.0f32;
        let mut pet_spark = 0.0f32;
        let mut last_pet_input = Instant::now() - Duration::from_secs(10);
        let mut last_head_pet = Instant::now() - Duration::from_secs(10);
        let mut sit_pet_until = Instant::now();
        let mut tickle_last_dx_sign: i8 = 0;
        let mut tickle_flips: u32 = 0;
        let mut last_tickle_flip = Instant::now() - Duration::from_secs(10);
        let mut tickle_charge = 0.0f32;
        let mut poke_streak = 0u32;
        let mut last_poke = Instant::now() - Duration::from_secs(10);

        // Music vibe state (scalar peak envelope + gentle beat pulse).
        let mut audio_env = 0.0f32;
        let mut audio_sustained = 0.0f32;
        let mut audio_quiet = 0.0f32;
        let mut music_active = false;
        let mut beat_pulse = 0.0f32;
        let mut beat_side = 1.0f32;
        let mut music_phase = 0.0f32;
        let mut last_beat = Instant::now() - Duration::from_secs(10);
        let mut last_music_note = Instant::now() - Duration::from_secs(10);

        let switch_life = |life: &mut Life,
                           new_life: Life,
                           duration: f32,
                           state_began: &mut Instant,
                           state_duration: &mut f32,
                           dirty: &mut bool| {
            *life = new_life;
            *state_began = Instant::now();
            *state_duration = duration;
            *dirty = true;
        };

        SetTimer(hwnd, 1, 16, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            if msg.hwnd != hwnd {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
                continue;
            }
            match msg.message {
                WM_TIMER => {
                    let now = Instant::now();
                    let dt = (now - last_tick).as_secs_f32().clamp(0.004, 0.05);
                    last_tick = now;

                    // 1. Handle background events (avatar sync & remote Muse presence).
                    while let Ok(event) = events.try_recv() {
                        match event {
                            Event::Synced(manual) => {
                                if manual {
                                    syncing = false;
                                    sleep_still = video::load_custom_still("sleep", EDGE as u32);
                                    load_custom_media(EDGE as u32, media.clone());
                                    prev_stamp = usize::MAX;
                                    dirty = true;
                                }
                                let mut updated = false;
                                if let Ok(new_dir) = avatar::current() {
                                    if new_dir != dir {
                                        if let Ok(im) = image::open(new_dir.join("still.png")) {
                                            dir = new_dir;
                                            still = im
                                                .resize_exact(
                                                    EDGE as u32,
                                                    EDGE as u32,
                                                    image::imageops::FilterType::Lanczos3,
                                                )
                                                .to_rgba8();
                                            clips = Default::default();
                                            prev_stamp = usize::MAX;
                                            load_clips(dir.clone(), load_order.clone(), media.clone());
                                            dirty = true;
                                            updated = true;
                                            let old_icon = tray.hIcon;
                                            tray.hIcon = surface.icon(&still);
                                            Shell_NotifyIconW(NIM_MODIFY, &tray);
                                            DestroyIcon(old_icon);
                                        }
                                    } else {
                                        let missing: Vec<usize> = load_order
                                            .iter()
                                            .copied()
                                            .filter(|&i| clips[i].is_none())
                                            .collect();
                                        load_clips(dir.clone(), missing, media.clone());
                                    }
                                }
                                if manual || updated {
                                    if let Ok(mut j) = journal.lock() {
                                        let rev = dir
                                            .file_name()
                                            .and_then(|s| s.to_str())
                                            .unwrap_or("")
                                            .to_string();
                                        j.set_appearance(
                                            rev,
                                            CustomAppearance {
                                                sleep: sleep_still.is_some(),
                                                walk: walk_clips.is_some(),
                                                sit: custom_poses.sit.is_some(),
                                                pet: custom_poses.pet.is_some(),
                                                lift: custom_poses.lift.is_some(),
                                            },
                                        );
                                    }
                                    scale_y.vel += 1.4;
                                    let px = WIDTH as f32 * 0.5 + rng.range(-24.0, 24.0);
                                    spawn_particle(
                                        &mut particles,
                                        ParticleKind::Sparkle,
                                        px,
                                        TOP as f32 + 16.0,
                                        &mut rng,
                                    );
                                }
                            }
                            Event::React(req) => {
                                let kind = req.kind;
                                let outcome = if !visible {
                                    ReactOutcome::Ignored {
                                        kind,
                                        reason: "hidden".into(),
                                    }
                                } else if drag.is_some() {
                                    ReactOutcome::Ignored {
                                        kind,
                                        reason: "user_dragging".into(),
                                    }
                                } else if last_pet_input.elapsed() < Duration::from_secs(2) {
                                    ReactOutcome::Ignored {
                                        kind,
                                        reason: "user_petting".into(),
                                    }
                                } else if life == Life::WorkingRemote {
                                    ReactOutcome::Ignored {
                                        kind,
                                        reason: "busy_working".into(),
                                    }
                                } else {
                                    match kind.as_str() {
                                        "wave" => {
                                            switch_life(
                                                &mut life,
                                                Life::NoticeReply,
                                                4.6,
                                                &mut state_began,
                                                &mut state_duration,
                                                &mut dirty,
                                            );
                                            offset_y.vel -= 55.0;
                                            scale_y.vel += 1.6;
                                            spawn_particle(
                                                &mut particles,
                                                ParticleKind::Note,
                                                WIDTH as f32 * 0.5 + 32.0,
                                                TOP as f32 + 14.0,
                                                &mut rng,
                                            );
                                            spawn_particle(
                                                &mut particles,
                                                ParticleKind::Sparkle,
                                                WIDTH as f32 * 0.5 - 30.0,
                                                TOP as f32 + 18.0,
                                                &mut rng,
                                            );
                                            ReactOutcome::Accepted(kind)
                                        }
                                        "happy" => {
                                            switch_life(
                                                &mut life,
                                                Life::ReactCelebrate,
                                                5.0,
                                                &mut state_began,
                                                &mut state_duration,
                                                &mut dirty,
                                            );
                                            offset_y.vel -= 70.0;
                                            scale_y.vel += 2.0;
                                            for i in 0..3 {
                                                let px = WIDTH as f32 * 0.5 + rng.range(-40.0, 40.0);
                                                let py = TOP as f32 + rng.range(8.0, 34.0);
                                                spawn_particle(
                                                    &mut particles,
                                                    if i == 1 {
                                                        ParticleKind::Sparkle
                                                    } else {
                                                        ParticleKind::Heart
                                                    },
                                                    px,
                                                    py,
                                                    &mut rng,
                                                );
                                            }
                                            ReactOutcome::Accepted(kind)
                                        }
                                        "nod" => {
                                            switch_life(
                                                &mut life,
                                                Life::Nod,
                                                1.45,
                                                &mut state_began,
                                                &mut state_duration,
                                                &mut dirty,
                                            );
                                            let px = WIDTH as f32 * 0.5 + rng.range(-24.0, 24.0);
                                            spawn_particle(
                                                &mut particles,
                                                ParticleKind::Sparkle,
                                                px,
                                                TOP as f32 + 16.0,
                                                &mut rng,
                                            );
                                            ReactOutcome::Accepted(kind)
                                        }
                                        "sleep" => {
                                            if life == Life::Dozing {
                                                ReactOutcome::Ignored {
                                                    kind,
                                                    reason: "already_asleep".into(),
                                                }
                                            } else {
                                                switch_life(
                                                    &mut life,
                                                    Life::Dozing,
                                                    0.0,
                                                    &mut state_began,
                                                    &mut state_duration,
                                                    &mut dirty,
                                                );
                                                ReactOutcome::Accepted(kind)
                                            }
                                        }
                                        "wake" => {
                                            if life != Life::Dozing {
                                                ReactOutcome::Ignored {
                                                    kind,
                                                    reason: "already_awake".into(),
                                                }
                                            } else {
                                                switch_life(
                                                    &mut life,
                                                    Life::Greeting,
                                                    3.8,
                                                    &mut state_began,
                                                    &mut state_duration,
                                                    &mut dirty,
                                                );
                                                offset_y.vel -= 50.0;
                                                scale_y.vel += 1.5;
                                                let px = WIDTH as f32 * 0.5 + rng.range(-28.0, 28.0);
                                                spawn_particle(
                                                    &mut particles,
                                                    ParticleKind::Sparkle,
                                                    px,
                                                    TOP as f32 + 16.0,
                                                    &mut rng,
                                                );
                                                ReactOutcome::Accepted(kind)
                                            }
                                        }
                                        _ => ReactOutcome::Ignored {
                                            kind,
                                            reason: "unknown_kind".into(),
                                        },
                                    }
                                };
                                let _ = req.reply.send(outcome);
                            }
                            Event::Working => {
                                working_ping = Instant::now();
                                if life != Life::WorkingRemote {
                                    switch_life(
                                        &mut life,
                                        Life::WorkingRemote,
                                        60.0,
                                        &mut state_began,
                                        &mut state_duration,
                                        &mut dirty,
                                    );
                                }
                            }
                            Event::Reply => {
                                switch_life(
                                    &mut life,
                                    Life::NoticeReply,
                                    5.2,
                                    &mut state_began,
                                    &mut state_duration,
                                    &mut dirty,
                                );
                                offset_y.vel -= 70.0;
                                scale_y.vel += 2.0;
                                spawn_particle(
                                    &mut particles,
                                    ParticleKind::Note,
                                    WIDTH as f32 * 0.5 + 34.0,
                                    TOP as f32 + 12.0,
                                    &mut rng,
                                );
                                spawn_particle(
                                    &mut particles,
                                    ParticleKind::Sparkle,
                                    WIDTH as f32 * 0.5 - 32.0,
                                    TOP as f32 + 18.0,
                                    &mut rng,
                                );
                            }
                        }
                    }

                    // 2. Receive decoded clips & custom poses.
                    while let Ok(msg) = frames.try_recv() {
                        match msg {
                            MediaMsg::Motion(owner, i, clip) => {
                                if owner != dir {
                                    continue;
                                }
                                clips[i] = Some(clip);
                                prev_stamp = usize::MAX;
                                dirty = true;
                            }
                            MediaMsg::Walk(w) => {
                                walk_clips = w;
                                if let Ok(mut j) = journal.lock() {
                                    j.set_custom(CustomAppearance {
                                        sleep: sleep_still.is_some(),
                                        walk: walk_clips.is_some(),
                                        sit: custom_poses.sit.is_some(),
                                        pet: custom_poses.pet.is_some(),
                                        lift: custom_poses.lift.is_some(),
                                    });
                                }
                                prev_stamp = usize::MAX;
                                dirty = true;
                            }
                            MediaMsg::Poses(p) => {
                                custom_poses = p;
                                if let Ok(mut j) = journal.lock() {
                                    j.set_custom(CustomAppearance {
                                        sleep: sleep_still.is_some(),
                                        walk: walk_clips.is_some(),
                                        sit: custom_poses.sit.is_some(),
                                        pet: custom_poses.pet.is_some(),
                                        lift: custom_poses.lift.is_some(),
                                    });
                                }
                                prev_stamp = usize::MAX;
                                dirty = true;
                            }
                        }
                    }

                    // 2b. Sample system audio peak for optional gentle music vibe.
                    if music_vibe {
                        let peak = audio_meter.peak();
                        audio_env += (peak - audio_env) * (dt * 4.5).min(1.0);
                        if peak > 0.025 {
                            audio_sustained = (audio_sustained + dt).min(10.0);
                            audio_quiet = 0.0;
                            if audio_sustained >= 1.2 {
                                music_active = true;
                            }
                        } else if peak < 0.015 {
                            audio_quiet = (audio_quiet + dt).min(10.0);
                            audio_sustained = (audio_sustained - dt * 0.6).max(0.0);
                            if audio_quiet >= 2.5 {
                                music_active = false;
                            }
                        }
                        beat_pulse = (beat_pulse - dt * 3.6).max(0.0);
                        if music_active {
                            music_phase += dt * 4.6;
                            if peak > 0.05
                                && (peak - audio_env) > 0.045
                                && last_beat.elapsed() >= Duration::from_millis(280)
                            {
                                last_beat = Instant::now();
                                beat_side = -beat_side;
                                beat_pulse = (peak * 1.45).clamp(0.35, 1.0);
                            }
                        }
                    } else {
                        audio_env = 0.0;
                        audio_sustained = 0.0;
                        audio_quiet = 0.0;
                        music_active = false;
                        beat_pulse = 0.0;
                    }

                    let is_dragging = drag.as_ref().is_some_and(|d| d.3);
                    let pet_recent = last_pet_input.elapsed() < Duration::from_millis(260);
                    let head_pet_active = last_head_pet.elapsed() < Duration::from_millis(800);
                    if life != Life::Sitting {
                        sit_pet_until = now;
                    }
                    let sit_pet_active = life == Life::Sitting
                        && custom_poses.sit_pet.is_some()
                        && (head_pet_active || now < sit_pet_until);
                    let vibing_now = music_vibe
                        && music_active
                        && visible
                        && !is_dragging
                        && !pet_recent
                        && matches!(life, Life::Idle | Life::Sitting);

                    // 2c. Periodically flush completed petting sessions & sync state to journal.
                    if journal_flush.elapsed() >= Duration::from_secs(1) {
                        journal_flush = Instant::now();
                        if let Ok(mut j) = journal.lock() {
                            j.flush_if_idle(false);
                        }
                    }
                    let (act, ja, expr) = if vibing_now && life == Life::Idle {
                        ("vibing", "音にのる", "happy")
                    } else {
                        life.journal_info()
                    };
                    if synced_state != (act, expr) {
                        synced_state = (act, expr);
                        if let Ok(mut j) = journal.lock() {
                            j.set_state(act, ja, expr);
                        }
                    }

                    if !visible {
                        continue;
                    }

                    // 3. Decay short-term touch charge when not actively petting, and track quiet cursor proximity.
                    if !pet_recent {
                        pet_charge = (pet_charge - dt * 160.0).max(0.0);
                        pet_deep = (pet_deep - dt * 90.0).max(0.0);
                        tickle_charge = (tickle_charge - dt * 140.0).max(0.0);
                    }
                    let gcur = cursor();
                    if (gcur.x - last_global_cursor.x).abs() + (gcur.y - last_global_cursor.y).abs() > 2 {
                        last_global_cursor = gcur;
                        last_global_cursor_move = Instant::now();
                    }

                    // 3b. Follow perched window top edge (or gently drop to monitor bottom if the window disappears).
                    if !is_dragging {
                        if let Some((phwnd, rel_x)) = perch {
                            let valid = dodge::window_perch_rect(phwnd).and_then(|r| {
                                let mon = monitor_info(POINT {
                                    x: r.left + (r.right - r.left) / 2,
                                    y: r.top,
                                })
                                .rcMonitor;
                                if r.right - r.left < 140 || r.top < mon.top + 72 {
                                    None
                                } else {
                                    Some((r, mon))
                                }
                            });
                            if let Some((r, _)) = valid {
                                if !topmost {
                                    follow_perch_zorder(hwnd, phwnd);
                                }
                                let min_x = r.left + 32 - WIDTH / 2;
                                let max_x = (r.right - 32 - WIDTH / 2).max(min_x);
                                let target = constrain(POINT {
                                    x: (r.left + rel_x).clamp(min_x, max_x),
                                    y: r.top - TOP - EDGE + 8,
                                });
                                if target.x != pos.x || target.y != pos.y {
                                    pos = target;
                                    anchor = pos;
                                    walk_x = pos.x as f32;
                                    walk_y = pos.y as f32;
                                    SetWindowPos(
                                        hwnd,
                                        HWND_TOP,
                                        pos.x,
                                        pos.y,
                                        0,
                                        0,
                                        SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                                    );
                                    dirty = true;
                                }
                            } else {
                                perch = None;
                                if !topmost {
                                    apply_zorder(hwnd, false);
                                }
                                let mon = monitor_info(POINT {
                                    x: pos.x + WIDTH / 2,
                                    y: pos.y + TOP + EDGE / 2,
                                })
                                .rcMonitor;
                                pos = constrain(POINT {
                                    x: pos.x,
                                    y: mon.bottom - TOP - EDGE + 8,
                                });
                                anchor = pos;
                                walk_x = pos.x as f32;
                                walk_y = pos.y as f32;
                                SetWindowPos(
                                    hwnd,
                                    HWND_TOP,
                                    pos.x,
                                    pos.y,
                                    0,
                                    0,
                                    SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                                );
                                offset_y.val = -24.0;
                                offset_y.vel = 36.0;
                                scale_y.vel -= 2.2;
                                if life == Life::Sitting {
                                    switch_life(
                                        &mut life,
                                        Life::Idle,
                                        rng.range(10.0, 18.0),
                                        &mut state_began,
                                        &mut state_duration,
                                        &mut dirty,
                                    );
                                }
                                dirty = true;
                            }
                        }
                    }

                    // 4. Autonomous life state machine (no local working; working is remote-only).
                    let state_secs = state_began.elapsed().as_secs_f32();

                    // Check if a foreground window is covering the mascot and step aside if needed.
                    let can_dodge_life = matches!(
                        life,
                        Life::Idle | Life::Sitting | Life::Stroll { .. } | Life::Playing
                    ) || (life == Life::Dozing && state_duration > 0.0);
                    if autonomy
                        && !topmost
                        && !is_dragging
                        && perch.is_none()
                        && can_dodge_life
                        && evade_cooldown.elapsed() >= Duration::from_secs(8)
                        && dodge_check.elapsed() >= Duration::from_millis(350)
                    {
                        dodge_check = Instant::now();
                        if !dodge::left_button_down() {
                            let blockers = dodge::front_blockers(hwnd);
                            if dodge::is_occluded(pos, &blockers) {
                                let since = *occluded_since.get_or_insert_with(Instant::now);
                                if since.elapsed() >= Duration::from_millis(1800) {
                                    let mon = monitor_info(POINT {
                                        x: pos.x + WIDTH / 2,
                                        y: pos.y + TOP + EDGE / 2,
                                    })
                                    .rcMonitor;
                                    if let Some((target, is_cross)) =
                                        dodge::find_evade_target(pos, mon, &blockers, cross_monitor)
                                    {
                                        occluded_since = None;
                                        evade_cooldown = Instant::now();
                                        if is_cross {
                                            // Hop gently onto the clear bottom spot of another monitor.
                                            pos = target;
                                            anchor = pos;
                                            walk_x = pos.x as f32;
                                            walk_y = pos.y as f32;
                                            SetWindowPos(
                                                hwnd,
                                                HWND_TOP,
                                                pos.x,
                                                pos.y,
                                                0,
                                                0,
                                                SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                                            );
                                            scale_y.vel -= 2.4;
                                            offset_y.vel -= 65.0;
                                            spawn_particle(
                                                &mut particles,
                                                ParticleKind::Sparkle,
                                                WIDTH as f32 * 0.5,
                                                TOP as f32 + 18.0,
                                                &mut rng,
                                            );
                                            switch_life(
                                                &mut life,
                                                Life::Idle,
                                                rng.range(14.0, 26.0),
                                                &mut state_began,
                                                &mut state_duration,
                                                &mut dirty,
                                            );
                                        } else {
                                            let dx = (target.x - pos.x) as f32;
                                            let dy = (target.y - pos.y) as f32;
                                            let dist = (dx * dx + dy * dy).sqrt();
                                            let speed = if walk_clips.is_some() { 96.0f32 } else { 88.0f32 };
                                            let dir_sign = if dx >= 0.0 { 1.0 } else { -1.0 };
                                            walk_x = pos.x as f32;
                                            walk_y = pos.y as f32;
                                            switch_life(
                                                &mut life,
                                                Life::Evade {
                                                    target_x: target.x as f32,
                                                    target_y: target.y as f32,
                                                    dir: dir_sign,
                                                    speed,
                                                },
                                                (dist / speed + 3.0).clamp(2.0, 45.0),
                                                &mut state_began,
                                                &mut state_duration,
                                                &mut dirty,
                                            );
                                        }
                                    } else {
                                        // Whole bottom line is covered; stay put quietly for a bit.
                                        occluded_since = None;
                                        evade_cooldown = Instant::now() - Duration::from_secs(4);
                                    }
                                }
                            } else {
                                occluded_since = None;
                            }
                        }
                    } else if !autonomy
                        || topmost
                        || is_dragging
                        || perch.is_some()
                        || matches!(
                            life,
                            Life::Evade { .. }
                                | Life::WorkingRemote
                                | Life::ReactPet
                                | Life::ReactTickle
                                | Life::ReactCelebrate
                                | Life::ReactPoke
                                | Life::ReactPokeMulti
                        )
                        || (life == Life::Dozing && state_duration == 0.0)
                    {
                        occluded_since = None;
                    }

                    if !is_dragging {
                        match life {
                            Life::Idle => {
                                if autonomy && state_secs >= state_duration {
                                    let idle_s = user_idle_secs();
                                    let hour = local_hour();
                                    let late_night = !(6..23).contains(&hour);
                                    let next = if idle_s > 180.0 {
                                        (Life::Dozing, rng.range(50.0, 95.0))
                                    } else if perch.is_some() {
                                        if late_night && rng.f32() < 0.30 {
                                            (Life::Dozing, rng.range(30.0, 60.0))
                                        } else {
                                            (Life::Sitting, rng.range(24.0, 48.0))
                                        }
                                    } else {
                                        let r = rng.f32();
                                        let doze_p = if late_night { 0.24 } else { 0.09 };
                                        let sit_p = if custom_poses.sit.is_some() { 0.28 } else { 0.0 };
                                        if r < doze_p {
                                            (Life::Dozing, rng.range(30.0, 60.0))
                                        } else if r < doze_p + sit_p {
                                            (Life::Sitting, rng.range(22.0, 45.0))
                                        } else if r < doze_p + sit_p + 0.20 && clips[MAKING].is_some() {
                                            (Life::Playing, rng.range(10.0, 15.0))
                                        } else if r < doze_p + sit_p + 0.46 {
                                            let mon = monitor_info(pos).rcMonitor;
                                            let side_pad = (WIDTH - EDGE) / 2;
                                            let span = if walk_clips.is_some() { 135 } else { 90 };
                                            let min_step = if walk_clips.is_some() { 55.0 } else { 28.0 };
                                            let base_speed = if walk_clips.is_some() { 58.0 } else { 46.0 };
                                            let min_x = (anchor.x - span).max(mon.left - side_pad) as f32;
                                            let max_x = (anchor.x + span)
                                                .min((mon.right - WIDTH + side_pad).max(mon.left - side_pad))
                                                as f32;
                                            let mut target = rng.range(min_x, max_x);
                                            if (target - walk_x).abs() < min_step {
                                                target = if walk_x > anchor.x as f32 {
                                                    min_x
                                                } else {
                                                    max_x
                                                };
                                            }
                                            let dir_sign = if target >= walk_x { 1.0 } else { -1.0 };
                                            let dur = ((target - walk_x).abs() / base_speed + 2.0).clamp(2.0, 15.0);
                                            (
                                                Life::Stroll {
                                                    target_x: target,
                                                    dir: dir_sign,
                                                },
                                                dur,
                                            )
                                        } else if r < doze_p + sit_p + 0.64 {
                                            let hops = match rng.next_u32() % 5 {
                                                0 => 1,
                                                4 => 3,
                                                _ => 2,
                                            };
                                            let dir_sign = if rng.f32() < 0.5 { -1.0 } else { 1.0 };
                                            if hops >= 2 {
                                                let px = WIDTH as f32 * 0.5 + rng.range(-28.0, 28.0);
                                                spawn_particle(
                                                    &mut particles,
                                                    if rng.f32() < 0.5 {
                                                        ParticleKind::Sparkle
                                                    } else {
                                                        ParticleKind::Note
                                                    },
                                                    px,
                                                    TOP as f32 + 12.0,
                                                    &mut rng,
                                                );
                                            }
                                            (Life::Hop { hops, dir: dir_sign }, hops as f32 * 0.78)
                                        } else {
                                            (Life::Peek, 4.8)
                                        }
                                    };
                                    switch_life(
                                        &mut life,
                                        next.0,
                                        next.1,
                                        &mut state_began,
                                        &mut state_duration,
                                        &mut dirty,
                                    );
                                }
                            }
                            Life::Sitting => {
                                if autonomy && !sit_pet_active && state_duration > 0.0 && state_secs >= state_duration {
                                    let idle_s = user_idle_secs();
                                    let hour = local_hour();
                                    let late_night = !(6..23).contains(&hour);
                                    let next = if idle_s > 180.0 || (late_night && rng.f32() < 0.32) {
                                        (Life::Dozing, rng.range(40.0, 80.0))
                                    } else if perch.is_some() {
                                        (Life::Sitting, rng.range(24.0, 48.0))
                                    } else {
                                        (Life::Idle, rng.range(10.0, 18.0))
                                    };
                                    switch_life(
                                        &mut life,
                                        next.0,
                                        next.1,
                                        &mut state_began,
                                        &mut state_duration,
                                        &mut dirty,
                                    );
                                }
                            }
                            Life::Stroll { target_x, dir } => {
                                let step = if walk_clips.is_some() {
                                    // Match the 1.04s two-step walk clip with a gentle stride pulse.
                                    let phase = state_secs * std::f32::consts::PI / 0.52;
                                    let stride = 0.86 + 0.28 * phase.sin().powi(2);
                                    58.0 * stride * dt
                                } else {
                                    let phase = state_secs * 5.6;
                                    let stride = 0.45 + 1.10 * phase.sin().powi(2);
                                    46.0 * stride * dt
                                };
                                let diff = target_x - walk_x;
                                if diff.abs() <= step || state_secs >= state_duration || !autonomy {
                                    if diff.abs() <= step {
                                        walk_x = target_x;
                                        pos.x = walk_x.round() as i32;
                                        SetWindowPos(
                                            hwnd,
                                            HWND_TOP,
                                            pos.x,
                                            pos.y,
                                            0,
                                            0,
                                            SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                                        );
                                    }
                                    switch_life(
                                        &mut life,
                                        Life::Idle,
                                        rng.range(10.0, 18.0),
                                        &mut state_began,
                                        &mut state_duration,
                                        &mut dirty,
                                    );
                                } else {
                                    walk_x += dir * step;
                                    let nx = walk_x.round() as i32;
                                    if nx != pos.x {
                                        pos.x = nx;
                                        SetWindowPos(
                                            hwnd,
                                            HWND_TOP,
                                            pos.x,
                                            pos.y,
                                            0,
                                            0,
                                            SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                                        );
                                    }
                                    dirty = true;
                                }
                            }
                            Life::Evade {
                                target_x,
                                target_y,
                                speed,
                                ..
                            } => {
                                let dx = target_x - walk_x;
                                let dy = target_y - walk_y;
                                let dist = (dx * dx + dy * dy).sqrt();
                                let step = if walk_clips.is_some() {
                                    let phase = state_secs * std::f32::consts::PI / 0.36;
                                    let stride = 0.88 + 0.24 * phase.sin().powi(2);
                                    speed * stride * dt
                                } else {
                                    let phase = state_secs * 8.2;
                                    let stride = 0.45 + 1.10 * phase.sin().powi(2);
                                    speed * stride * dt
                                };
                                if dist <= step || state_secs >= state_duration || !autonomy {
                                    if dist <= step {
                                        walk_x = target_x;
                                        walk_y = target_y;
                                        pos.x = walk_x.round() as i32;
                                        pos.y = walk_y.round() as i32;
                                        SetWindowPos(
                                            hwnd,
                                            HWND_TOP,
                                            pos.x,
                                            pos.y,
                                            0,
                                            0,
                                            SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                                        );
                                    }
                                    anchor = pos;
                                    scale_y.vel -= 1.4;
                                    evade_cooldown = Instant::now();
                                    switch_life(
                                        &mut life,
                                        Life::Idle,
                                        rng.range(10.0, 18.0),
                                        &mut state_began,
                                        &mut state_duration,
                                        &mut dirty,
                                    );
                                } else {
                                    walk_x += (dx / dist) * step;
                                    walk_y += (dy / dist) * step;
                                    let nx = walk_x.round() as i32;
                                    let ny = walk_y.round() as i32;
                                    if nx != pos.x || ny != pos.y {
                                        pos.x = nx;
                                        pos.y = ny;
                                        SetWindowPos(
                                            hwnd,
                                            HWND_TOP,
                                            pos.x,
                                            pos.y,
                                            0,
                                            0,
                                            SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                                        );
                                    }
                                    dirty = true;
                                }
                            }
                            Life::WorkingRemote => {
                                if working_ping.elapsed().as_secs_f32() >= 45.0 {
                                    let stay_sit = perch.is_some() || manual_sit;
                                    switch_life(
                                        &mut life,
                                        if stay_sit { Life::Sitting } else { Life::Idle },
                                        if manual_sit { 0.0 } else { rng.range(10.0, 18.0) },
                                        &mut state_began,
                                        &mut state_duration,
                                        &mut dirty,
                                    );
                                }
                            }
                            Life::Dozing => {
                                if ambient_timer.elapsed() >= Duration::from_millis(2200) {
                                    ambient_timer = Instant::now();
                                    let px = WIDTH as f32 * 0.5 + rng.range(18.0, 34.0);
                                    spawn_particle(
                                        &mut particles,
                                        ParticleKind::SleepZ,
                                        px,
                                        TOP as f32 + 24.0,
                                        &mut rng,
                                    );
                                }
                                if state_duration > 0.0
                                    && state_secs >= state_duration
                                    && user_idle_secs() < 60.0
                                {
                                    let stay_sit = perch.is_some() || manual_sit;
                                    switch_life(
                                        &mut life,
                                        if stay_sit { Life::Sitting } else { Life::Greeting },
                                        if manual_sit {
                                            0.0
                                        } else if perch.is_some() {
                                            24.0
                                        } else {
                                            3.6
                                        },
                                        &mut state_began,
                                        &mut state_duration,
                                        &mut dirty,
                                    );
                                }
                            }
                            Life::Playing => {
                                if ambient_timer.elapsed() >= Duration::from_millis(2400) {
                                    ambient_timer = Instant::now();
                                    let px = WIDTH as f32 * 0.5 + rng.range(-36.0, 36.0);
                                    let py = TOP as f32 + rng.range(34.0, 88.0);
                                    spawn_particle(
                                        &mut particles,
                                        ParticleKind::Sparkle,
                                        px,
                                        py,
                                        &mut rng,
                                    );
                                }
                                if state_secs >= state_duration || !autonomy {
                                    switch_life(
                                        &mut life,
                                        Life::Idle,
                                        rng.range(10.0, 18.0),
                                        &mut state_began,
                                        &mut state_duration,
                                        &mut dirty,
                                    );
                                }
                            }
                            Life::NoticeReply => {
                                if ambient_timer.elapsed() >= Duration::from_millis(1200) {
                                    ambient_timer = Instant::now();
                                    let px = WIDTH as f32 * 0.5 + rng.range(-36.0, 36.0);
                                    spawn_particle(
                                        &mut particles,
                                        ParticleKind::Note,
                                        px,
                                        TOP as f32 + 18.0,
                                        &mut rng,
                                    );
                                }
                                if state_secs >= state_duration {
                                    let stay_sit = perch.is_some() || manual_sit;
                                    switch_life(
                                        &mut life,
                                        if stay_sit { Life::Sitting } else { Life::Idle },
                                        if manual_sit { 0.0 } else { rng.range(10.0, 18.0) },
                                        &mut state_began,
                                        &mut state_duration,
                                        &mut dirty,
                                    );
                                }
                            }
                            Life::Greeting
                            | Life::Hop { .. }
                            | Life::Nod
                            | Life::Peek
                            | Life::ReactPet
                            | Life::ReactTickle
                            | Life::ReactCelebrate
                            | Life::ReactPoke
                            | Life::ReactPokeMulti => {
                                if state_secs >= state_duration
                                    || (matches!(life, Life::Hop { .. }) && !autonomy)
                                {
                                    let stay_sit = perch.is_some() || manual_sit;
                                    switch_life(
                                        &mut life,
                                        if stay_sit { Life::Sitting } else { Life::Idle },
                                        if manual_sit { 0.0 } else { rng.range(10.0, 18.0) },
                                        &mut state_began,
                                        &mut state_duration,
                                        &mut dirty,
                                    );
                                }
                            }
                        }
                    }

                    // 5. Update springs and pose targets (including quiet nearby-cursor lean & music vibe).
                    let quiet_lean = if !is_dragging
                        && !pet_recent
                        && !vibing_now
                        && matches!(life, Life::Idle | Life::Sitting)
                        && last_global_cursor_move.elapsed() >= Duration::from_millis(550)
                    {
                        let cx = pos.x + WIDTH / 2;
                        let cy = pos.y + TOP + EDGE / 2;
                        let dx = (gcur.x - cx) as f32;
                        let dy = (gcur.y - cy) as f32;
                        if dx.abs() >= 42.0 && dx.abs() <= 195.0 && dy.abs() <= 115.0 {
                            dx.signum() * 0.052
                        } else {
                            0.0
                        }
                    } else {
                        0.0
                    };

                    if is_dragging {
                        scale_y.target = if custom_poses.lift.is_some() { 1.02 } else { 1.05 };
                        offset_y.target = -8.0;
                        tilt.target = 0.0;
                    } else if drag.is_some() {
                        scale_y.target = 0.91;
                        offset_y.target = 0.0;
                        tilt.target = 0.0;
                    } else if head_pet_active && pet_recent {
                        scale_y.target = 0.935;
                        offset_y.target = 0.0;
                        tilt.target = 0.0;
                    } else if pet_recent {
                        scale_y.target = 0.955;
                        offset_y.target = 0.0;
                        tilt.target = 0.0;
                    } else {
                        scale_y.target = 1.0;
                        offset_y.target = 0.0;
                        tilt.target = quiet_lean;
                    }

                    scale_y.step(dt);
                    tilt.step(dt);
                    offset_y.step(dt);

                    // Advance calm seated video scheduler (rest at frame 0 + head-still pure eye blinks + occasional full gesture).
                    let calm_sit_video = life == Life::Sitting
                        && matches!(custom_poses.sit, Some(CustomMedia::Video(ref c)) if (c.frames.len() as u64).saturating_mul(c.ms) >= 2500);
                    let sit_frame_override = if calm_sit_video && !sit_pet_active {
                        if let Some(CustomMedia::Video(c)) = custom_poses.sit.as_ref() {
                            if prev_visual_slot != Some(VisualSlot::Sit) {
                                sit_full_playing = false;
                                sit_blink_began = None;
                                sit_rest_weight = 1.0;
                                sit_next_full = now + Duration::from_secs_f32(rng.range(3.5, 6.0));
                                sit_next_blink = now + Duration::from_secs_f32(rng.range(1.4, 2.8));
                            }
                            let n_blink = custom_poses.sit_blink_frames.len();
                            if sit_full_playing {
                                let elapsed = (sit_full_began.elapsed().as_millis() as f32 * 0.90) as u64;
                                let idx = (elapsed / c.ms) as usize;
                                if idx >= c.frames.len() {
                                    sit_full_playing = false;
                                    sit_next_full = now + Duration::from_secs_f32(rng.range(6.5, 13.0));
                                    sit_next_blink = now + Duration::from_secs_f32(rng.range(2.4, 4.4));
                                    Some(SitFrame::Clip(0))
                                } else {
                                    Some(SitFrame::Clip(idx))
                                }
                            } else if now >= sit_next_full && sit_blink_began.is_none() {
                                sit_full_playing = true;
                                sit_full_began = now;
                                Some(SitFrame::Clip(0))
                            } else if n_blink > 0 {
                                if let Some(began) = sit_blink_began {
                                    // Close quickly, hold for 60 ms, then ease back open.
                                    match now.duration_since(began).as_millis() {
                                        0..25 | 160..215 => Some(SitFrame::Blink(0)),
                                        25..55 | 115..160 => Some(SitFrame::Blink(1)),
                                        55..115 => Some(SitFrame::Blink(2)),
                                        _ => {
                                            sit_blink_began = None;
                                            sit_next_blink = now + Duration::from_secs_f32(rng.range(2.8, 5.0));
                                            Some(SitFrame::Clip(0))
                                        }
                                    }
                                } else if now >= sit_next_blink {
                                    sit_blink_began = Some(now);
                                    Some(SitFrame::Blink(0))
                                } else {
                                    Some(SitFrame::Clip(0))
                                }
                            } else {
                                Some(SitFrame::Clip(0))
                            }
                        } else {
                            None
                        }
                    } else {
                        sit_full_playing = false;
                        sit_blink_began = None;
                        sit_rest_weight = 1.0;
                        None
                    };

                    // Smoothly blend resting breath/sway out during full video gestures and back in at rest.
                    let target_rest = if calm_sit_video && sit_full_playing {
                        0.0
                    } else {
                        1.0
                    };
                    let blend_rate = dt * 2.6;
                    if sit_rest_weight < target_rest {
                        sit_rest_weight = (sit_rest_weight + blend_rate).min(target_rest);
                    } else {
                        sit_rest_weight = (sit_rest_weight - blend_rate).max(target_rest);
                    }

                    // Add gentle procedural motion for stroll / standing sleep / sitting / tickle / music vibe.
                    let mut extra_tilt = 0.0f32;
                    let mut extra_y = 0.0f32;
                    let mut extra_sy = 0.0f32;
                    match life {
                        Life::Sitting => {
                            // Alive breathing and gentle sway at rest, smoothly fading out while full video plays.
                            let w = if matches!(custom_poses.sit, Some(CustomMedia::Video(_))) {
                                if calm_sit_video {
                                    sit_rest_weight
                                } else {
                                    0.0
                                }
                            } else {
                                1.0
                            };
                            extra_sy = (state_secs * 1.45).sin() * 0.015 * w;
                            extra_tilt = (state_secs * 0.85).sin() * 0.020 * w;
                        }
                        Life::ReactTickle => {
                            // Giggling wiggle when tickled.
                            extra_tilt = (state_secs * 22.0).sin() * 0.075;
                            extra_sy = (state_secs * 18.0).sin().abs() * 0.045;
                            extra_y = -(state_secs * 11.0).sin().abs() * 6.0;
                        }
                        Life::Stroll { dir, .. } => {
                            if walk_clips.is_none() {
                                let phase = state_secs * 5.6;
                                let lift = phase.sin().abs();
                                let land = (1.0 - lift).powi(2);
                                extra_y = -lift * 7.0;
                                extra_tilt = phase.sin() * 0.105 + dir * 0.03;
                                extra_sy = -land * 0.05;
                            }
                        }
                        Life::Evade { dir, .. } => {
                            if walk_clips.is_some() {
                                // Subtle forward lean while hurrying out from behind a window.
                                extra_tilt = dir * 0.03;
                            } else {
                                let phase = state_secs * 8.2;
                                let lift = phase.sin().abs();
                                let land = (1.0 - lift).powi(2);
                                extra_y = -lift * 8.0;
                                extra_tilt = phase.sin() * 0.12 + dir * 0.04;
                                extra_sy = -land * 0.055;
                            }
                        }
                        Life::Hop { hops, dir } => {
                            let cycle = 0.78f32;
                            let idx = (state_secs / cycle).floor() as u8;
                            if idx < hops {
                                let t = (state_secs % cycle) / cycle;
                                let sign = if idx % 2 == 0 { dir } else { -dir };
                                if t < 0.22 {
                                    // Gentle anticipation crouch before takeoff.
                                    let u = t / 0.22;
                                    extra_sy = -(u * std::f32::consts::PI).sin() * 0.08;
                                } else if t < 0.78 {
                                    // Soft parabolic hop.
                                    let u = (t - 0.22) / 0.56;
                                    let arc = 4.0 * u * (1.0 - u);
                                    extra_y = -arc * 22.0;
                                    extra_sy = arc * 0.055;
                                    extra_tilt = sign * arc * 0.055;
                                } else {
                                    // Soft landing squash.
                                    let u = (t - 0.78) / 0.22;
                                    extra_sy = -(u * std::f32::consts::PI).sin() * 0.075;
                                }
                            }
                        }
                        Life::Nod => {
                            let cycle = 0.62f32;
                            let idx = (state_secs / cycle).floor() as u8;
                            if idx < 2 {
                                let t = (state_secs % cycle) / cycle;
                                if t < 0.55 {
                                    let u = t / 0.55;
                                    let s = (u * std::f32::consts::PI).sin();
                                    extra_sy = -s * 0.085;
                                    extra_y = s * 2.5;
                                }
                            }
                        }
                        Life::Dozing => {
                            // Slow peaceful breathing + sleepy sway.
                            extra_sy = (state_secs * 1.35).sin() * 0.018;
                            extra_tilt = (state_secs * 0.85).sin() * 0.042;
                            extra_y = ((state_secs * 0.85).cos() * 0.5 + 0.5) * 1.5;
                        }
                        _ => {}
                    }

                    if vibing_now {
                        let sway_amp = (0.025 + audio_env * 0.07).min(0.055);
                        extra_tilt += music_phase.sin() * sway_amp + beat_side * beat_pulse * 0.028;
                        extra_sy -= beat_pulse * 0.032;
                        extra_y -= beat_pulse * 3.0;
                        if beat_pulse > 0.32
                            && last_music_note.elapsed() >= Duration::from_millis(3800)
                        {
                            last_music_note = Instant::now();
                            let px = WIDTH as f32 * 0.5 + rng.range(-36.0, 36.0);
                            spawn_particle(
                                &mut particles,
                                ParticleKind::Note,
                                px,
                                TOP as f32 + 16.0,
                                &mut rng,
                            );
                        }
                    }

                    // 6. Update particles.
                    for p in &mut particles {
                        p.age += dt;
                        p.x += (p.vx + (p.age * 3.2 + p.phase * 6.28).sin() * 10.0) * dt;
                        p.y += p.vy * dt;
                        p.vy *= 1.0 - 0.35 * dt;
                    }
                    particles.retain(|p| p.age < p.life);

                    // 7. Resolve video/still frame & automatic slot crossfade.
                    let speed = if life == Life::Dozing {
                        0.55
                    } else if life == Life::Sitting
                        && matches!(custom_poses.sit, Some(CustomMedia::Video(_)))
                    {
                        0.90
                    } else if matches!(life, Life::Evade { .. }) && walk_clips.is_some() {
                        1.42
                    } else {
                        1.0
                    };
                    let elapsed_ms = if let Life::Hop { hops, .. } = life {
                        // Sync `waking` arm raise (0ms = arms up, 1800ms = arms down) with each hop arc.
                        let cycle = 0.78f32;
                        let idx = (state_secs / cycle).floor() as u8;
                        if idx < hops {
                            let t = (state_secs % cycle) / cycle;
                            let lift = if (0.22..0.78).contains(&t) {
                                let u = (t - 0.22) / 0.56;
                                (4.0 * u * (1.0 - u)).powf(0.75)
                            } else {
                                0.0
                            };
                            ((1.0 - lift) * 1800.0).round() as u64
                        } else {
                            1800
                        }
                    } else {
                        (state_began.elapsed().as_millis() as f32 * speed) as u64
                    };
                    let pose_elapsed_ms = pose_began.elapsed().as_millis() as u64;
                    let ping_pong = life == Life::NoticeReply && elapsed_ms >= 1400;
                    let (frame, stamp, flip_x, slot) = resolve_frame(
                        &clips,
                        &still,
                        sleep_still.as_ref(),
                        walk_clips.as_ref(),
                        &custom_poses,
                        life,
                        is_dragging,
                        head_pet_active || sit_pet_active,
                        elapsed_ms,
                        pose_elapsed_ms,
                        sit_frame_override,
                        ping_pong,
                    );
                    if prev_visual_slot.is_some_and(|prev| prev != slot) {
                        transition = Some((last_drawn.img.clone(), Instant::now(), last_drawn.flip_x));
                        pose_began = Instant::now();
                        dirty = true;
                    }
                    prev_visual_slot = Some(slot);

                    let sy = (scale_y.val + extra_sy).clamp(0.76, 1.22);
                    let sx = (1.0 / sy.sqrt()).clamp(0.84, 1.18);
                    let pose = Pose {
                        scale_x: sx,
                        scale_y: sy,
                        tilt: (tilt.val + extra_tilt).clamp(-0.28, 0.28),
                        offset_x: 0.0,
                        offset_y: (offset_y.val + extra_y).clamp(-56.0, 12.0),
                        flip_x,
                        shadow: if life.has_ground_shadow() && !is_dragging {
                            1.0
                        } else {
                            0.0
                        },
                    };

                    let blend_t = transition.as_ref().map(|(_, began, _)| {
                        (began.elapsed().as_secs_f32() / 0.22).clamp(0.0, 1.0)
                    });
                    if blend_t.is_some_and(|t| t >= 1.0) {
                        transition = None;
                    }

                    let animating = !particles.is_empty()
                        || transition.is_some()
                        || !scale_y.settled()
                        || !tilt.settled()
                        || !offset_y.settled()
                        || !pose.is_identity();

                    if !dirty && !animating && prev_stamp == stamp {
                        continue;
                    }

                    let prev_ref = transition
                        .as_ref()
                        .zip(blend_t)
                        .map(|((img, _, old_flip), t)| (img, t, *old_flip));
                    if prev_stamp != stamp {
                        match frame {
                            FrameSource::Still(img) => last_drawn.img.copy_from_slice(img.as_raw()),
                            FrameSource::Video(frame) => frame.unpack_into(&mut last_drawn.img)?,
                        }
                    }
                    last_drawn.flip_x = flip_x;
                    surface.paint(hwnd, pos, &last_drawn.img, prev_ref, pose, &particles)?;
                    prev_stamp = stamp;
                    dirty = false;
                }
                WM_LBUTTONDOWN => {
                    SetCapture(hwnd);
                    let p = cursor();
                    drag = Some((p, pos, p, false, pos.y));
                    scale_y.vel -= 1.8;
                    dirty = true;
                }
                WM_MOUSEMOVE => {
                    let p = cursor();
                    if let Some((start, origin, prev_p, moved, min_y)) = &mut drag {
                        let (dx, dy) = (p.x - start.x, p.y - start.y);
                        if dx.abs() + dy.abs() > 5 || *moved {
                            if !*moved {
                                *moved = true;
                                if perch.take().is_some() && !topmost {
                                    apply_zorder(hwnd, false);
                                }
                                manual_sit = false;
                                pose_began = Instant::now();
                                if matches!(
                                    life,
                                    Life::Sitting
                                        | Life::Stroll { .. }
                                        | Life::Evade { .. }
                                        | Life::Hop { .. }
                                        | Life::Dozing
                                ) {
                                    switch_life(
                                        &mut life,
                                        Life::Idle,
                                        rng.range(10.0, 18.0),
                                        &mut state_began,
                                        &mut state_duration,
                                        &mut dirty,
                                    );
                                }
                            }
                            let step_x = (p.x - prev_p.x) as f32;
                            tilt.vel += (-step_x * 0.052).clamp(-1.6, 1.6);
                            pos = constrain(POINT {
                                x: origin.x + dx,
                                y: origin.y + dy,
                            });
                            if pos.y < *min_y {
                                *min_y = pos.y;
                            }
                            walk_x = pos.x as f32;
                            walk_y = pos.y as f32;
                            SetWindowPos(
                                hwnd,
                                HWND_TOP,
                                pos.x,
                                pos.y,
                                0,
                                0,
                                SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                            );
                            dirty = true;
                        }
                        *prev_p = p;
                    } else {
                        let dt_hover = hover_time.elapsed();
                        let dx = p.x - last_hover.x;
                        let dy = p.y - last_hover.y;
                        let dist = ((dx * dx + dy * dy) as f32).sqrt();

                        if dt_hover <= Duration::from_millis(240) && dist > 1.0 && dist < 110.0 {
                            let local_x = (p.x - pos.x) as f32;
                            let local_y = (p.y - pos.y) as f32;
                            let in_head = local_y < (TOP + EDGE * 48 / 100) as f32;
                            let slow_head_pet = in_head && dist <= 22.0;
                            let fast = dist > 26.0;

                            // Detect rapid side-to-side rubbing on cheeks/body (tickling).
                            let mut tickling = false;
                            if !in_head && dx.abs() >= 4 {
                                let sign = if dx > 0 { 1i8 } else { -1i8 };
                                if last_tickle_flip.elapsed() > Duration::from_millis(480) {
                                    tickle_flips = 0;
                                }
                                if sign != tickle_last_dx_sign {
                                    tickle_last_dx_sign = sign;
                                    tickle_flips = tickle_flips.saturating_add(1);
                                    last_tickle_flip = Instant::now();
                                }
                                if tickle_flips >= 3 {
                                    tickling = true;
                                }
                            }

                            if slow_head_pet {
                                last_head_pet = Instant::now();
                                tilt.vel += (dx as f32 * 0.016).clamp(-0.45, 0.45);
                            } else if tickling {
                                tilt.vel += (dx as f32 * 0.042).clamp(-1.1, 1.1);
                                scale_y.vel += if dx >= 0 { 0.85 } else { -0.85 };
                                tickle_charge += dist;
                            } else {
                                tilt.vel += (dx as f32 * 0.022).clamp(-0.65, 0.65);
                                if fast {
                                    scale_y.vel += if dx >= 0 { 0.45 } else { -0.45 };
                                }
                            }

                            last_pet_input = Instant::now();
                            if let Ok(mut j) = journal.lock() {
                                j.on_pet_motion(dist);
                            }
                            pet_charge += dist;
                            pet_deep += dist;
                            pet_spark += dist;

                            if life == Life::Dozing && pet_charge > 70.0 {
                                switch_life(
                                    &mut life,
                                    Life::ReactPet,
                                    3.0,
                                    &mut state_began,
                                    &mut state_duration,
                                    &mut dirty,
                                );
                                offset_y.vel -= 45.0;
                            }

                            let spark_thresh = if slow_head_pet { 72.0 } else { 95.0 };
                            if pet_spark > spark_thresh {
                                pet_spark = 0.0;
                                let kind = if slow_head_pet {
                                    ParticleKind::Heart
                                } else if tickling {
                                    if rng.f32() < 0.65 {
                                        ParticleKind::Note
                                    } else {
                                        ParticleKind::Sparkle
                                    }
                                } else {
                                    ParticleKind::Sparkle
                                };
                                spawn_particle(
                                    &mut particles,
                                    kind,
                                    local_x.clamp(80.0, WIDTH as f32 - 80.0),
                                    (local_y - 12.0).clamp(40.0, TOP as f32 + 60.0),
                                    &mut rng,
                                );
                            }

                            let seated_pet = life == Life::Sitting && custom_poses.sit_pet.is_some();
                            if tickling
                                && tickle_charge > 160.0
                                && !matches!(
                                    life,
                                    Life::ReactTickle
                                        | Life::ReactCelebrate
                                        | Life::WorkingRemote
                                )
                            {
                                tickle_charge = 0.0;
                                tickle_flips = 0;
                                switch_life(
                                    &mut life,
                                    Life::ReactTickle,
                                    2.4,
                                    &mut state_began,
                                    &mut state_duration,
                                    &mut dirty,
                                );
                                offset_y.vel -= 50.0;
                                for _ in 0..2 {
                                    let px = WIDTH as f32 * 0.5 + rng.range(-36.0, 36.0);
                                    let py = TOP as f32 + rng.range(10.0, 34.0);
                                    spawn_particle(
                                        &mut particles,
                                        ParticleKind::Note,
                                        px,
                                        py,
                                        &mut rng,
                                    );
                                }
                            } else if pet_charge > 260.0
                                && !(seated_pet && Instant::now() < sit_pet_until)
                                && !matches!(
                                    life,
                                    Life::ReactPet | Life::ReactCelebrate | Life::WorkingRemote
                                )
                            {
                                pet_charge = 0.0;
                                if seated_pet {
                                    sit_pet_until = Instant::now() + Duration::from_millis(3200);
                                } else {
                                    switch_life(
                                        &mut life,
                                        Life::ReactPet,
                                        3.2,
                                        &mut state_began,
                                        &mut state_duration,
                                        &mut dirty,
                                    );
                                }
                                offset_y.vel -= 55.0;
                                for _ in 0..2 {
                                    let px = WIDTH as f32 * 0.5 + rng.range(-34.0, 34.0);
                                    let py = TOP as f32 + rng.range(10.0, 34.0);
                                    spawn_particle(
                                        &mut particles,
                                        ParticleKind::Heart,
                                        px,
                                        py,
                                        &mut rng,
                                    );
                                }
                            } else if pet_deep > 820.0
                                && life != Life::ReactCelebrate
                                && life != Life::WorkingRemote
                            {
                                pet_deep = 0.0;
                                if seated_pet {
                                    sit_pet_until = Instant::now() + Duration::from_secs(4);
                                } else {
                                    switch_life(
                                        &mut life,
                                        Life::ReactCelebrate,
                                        5.0,
                                        &mut state_began,
                                        &mut state_duration,
                                        &mut dirty,
                                    );
                                }
                                offset_y.vel -= 70.0;
                                for i in 0..3 {
                                    let px = WIDTH as f32 * 0.5 + rng.range(-42.0, 42.0);
                                    let py = TOP as f32 + rng.range(6.0, 36.0);
                                    spawn_particle(
                                        &mut particles,
                                        if i == 1 {
                                            ParticleKind::Sparkle
                                        } else {
                                            ParticleKind::Heart
                                        },
                                        px,
                                        py,
                                        &mut rng,
                                    );
                                }
                            }
                            dirty = true;
                        }
                        hover_time = Instant::now();
                        last_hover = p;
                    }
                }
                WM_LBUTTONUP => {
                    ReleaseCapture();
                    if let Some((_, _, _, moved, min_y)) = drag.take() {
                        if moved {
                            let drop_h = (pos.y - min_y).max(0) as f32;
                            if let Some(target) = dodge::find_window_perch(hwnd, pos) {
                                pos = constrain(POINT {
                                    x: pos.x,
                                    y: target.snap_y,
                                });
                                perch = Some((target.hwnd, pos.x - target.rect.left));
                                SetWindowPos(
                                    hwnd,
                                    HWND_TOP,
                                    pos.x,
                                    pos.y,
                                    0,
                                    0,
                                    SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                                );
                                if life != Life::WorkingRemote {
                                    switch_life(
                                        &mut life,
                                        Life::Sitting,
                                        rng.range(26.0, 50.0),
                                        &mut state_began,
                                        &mut state_duration,
                                        &mut dirty,
                                    );
                                }
                                spawn_particle(
                                    &mut particles,
                                    ParticleKind::Sparkle,
                                    WIDTH as f32 * 0.5,
                                    TOP as f32 + 22.0,
                                    &mut rng,
                                );
                            } else {
                                perch = None;
                                save_position(pos);
                            }
                            anchor = pos;
                            walk_x = pos.x as f32;
                            walk_y = pos.y as f32;
                            evade_cooldown = Instant::now();
                            occluded_since = None;
                            let bounce = (drop_h / 260.0).clamp(0.0, 1.0);
                            scale_y.vel -= 2.6 + bounce * 2.4;
                            offset_y.vel += 36.0 + bounce * 42.0;
                            dirty = true;
                        } else {
                            let now = Instant::now();
                            if now.duration_since(last_poke) < Duration::from_millis(1800) {
                                poke_streak += 1;
                            } else {
                                poke_streak = 1;
                            }
                            last_poke = now;
                            if let Ok(mut j) = journal.lock() {
                                j.on_poke();
                            }

                            scale_y.vel += 3.2;
                            offset_y.vel -= 85.0;
                            tilt.vel += rng.range(-0.9, 0.9);

                            let next = if life == Life::Dozing {
                                (Life::ReactPet, 4.0, ParticleKind::Sparkle)
                            } else if poke_streak >= 3 {
                                poke_streak = 0;
                                (Life::ReactPokeMulti, 4.2, ParticleKind::Note)
                            } else {
                                (Life::ReactPoke, 1.4, ParticleKind::Sparkle)
                            };
                            if life != Life::WorkingRemote {
                                switch_life(
                                    &mut life,
                                    next.0,
                                    next.1,
                                    &mut state_began,
                                    &mut state_duration,
                                    &mut dirty,
                                );
                            }
                            let p = cursor();
                            spawn_particle(
                                &mut particles,
                                next.2,
                                ((p.x - pos.x) as f32).clamp(70.0, WIDTH as f32 - 70.0),
                                ((p.y - pos.y) as f32 - 14.0).clamp(40.0, TOP as f32 + 90.0),
                                &mut rng,
                            );
                            dirty = true;
                        }
                    }
                }
                WM_RBUTTONUP | MENU => context(
                    hwnd,
                    visible,
                    topmost,
                    autonomy,
                    cross_monitor,
                    music_vibe,
                    life == Life::Sitting,
                    life == Life::Dozing,
                    startup_enabled(),
                    syncing,
                ),
                SYNC_AVATAR if !syncing => {
                    syncing = true;
                    let tx_sync = tx.clone();
                    thread::spawn(move || {
                        let _ = crate::client::Client::open()
                            .and_then(|mut c| avatar::sync(&mut c));
                        let _ = tx_sync.send(Event::Synced(true));
                    });
                }
                WAKE_UP => {
                    if visible
                        && life != Life::WorkingRemote
                        && drag.is_none()
                        && last_wake_greet.elapsed() >= Duration::from_secs(10)
                    {
                        last_wake_greet = Instant::now();
                        occluded_since = None;
                        evade_cooldown = Instant::now();
                        switch_life(
                            &mut life,
                            Life::Greeting,
                            4.2,
                            &mut state_began,
                            &mut state_duration,
                            &mut dirty,
                        );
                        offset_y.vel -= 55.0;
                        scale_y.vel += 1.6;
                        for _ in 0..2 {
                            let px = WIDTH as f32 * 0.5 + rng.range(-36.0, 36.0);
                            let py = TOP as f32 + rng.range(10.0, 32.0);
                            spawn_particle(&mut particles, ParticleKind::Sparkle, px, py, &mut rng);
                        }
                    }
                }
                TOGGLE_CROSS_MONITOR => {
                    cross_monitor = !cross_monitor;
                    save_settings(Settings {
                        topmost,
                        autonomy,
                        cross_monitor,
                        music_vibe,
                    });
                }
                TOGGLE_MUSIC_VIBE => {
                    music_vibe = !music_vibe;
                    audio_meter.set_enabled(music_vibe);
                    save_settings(Settings {
                        topmost,
                        autonomy,
                        cross_monitor,
                        music_vibe,
                    });
                }
                TOGGLE_STARTUP => {
                    let enable = !startup_enabled();
                    let _ = set_startup(enable);
                }
                TOGGLE_SIT => {
                    if life == Life::Sitting {
                        manual_sit = false;
                        switch_life(
                            &mut life,
                            Life::Idle,
                            rng.range(10.0, 18.0),
                            &mut state_began,
                            &mut state_duration,
                            &mut dirty,
                        );
                        scale_y.vel += 1.4;
                    } else if life != Life::WorkingRemote {
                        manual_sit = true;
                        switch_life(
                            &mut life,
                            Life::Sitting,
                            0.0,
                            &mut state_began,
                            &mut state_duration,
                            &mut dirty,
                        );
                        scale_y.vel -= 1.4;
                    }
                }
                TOGGLE_SLEEP => {
                    if life == Life::Dozing {
                        let stay_sit = perch.is_some() || manual_sit;
                        switch_life(
                            &mut life,
                            if stay_sit { Life::Sitting } else { Life::Greeting },
                            if manual_sit {
                                0.0
                            } else if perch.is_some() {
                                26.0
                            } else {
                                3.6
                            },
                            &mut state_began,
                            &mut state_duration,
                            &mut dirty,
                        );
                        offset_y.vel -= 45.0;
                    } else if life != Life::WorkingRemote {
                        manual_sit = false;
                        // Manual sleep stays asleep until woken or interacted with (duration = 0.0).
                        switch_life(
                            &mut life,
                            Life::Dozing,
                            0.0,
                            &mut state_began,
                            &mut state_duration,
                            &mut dirty,
                        );
                    }
                }
                TOGGLE_TOPMOST => {
                    topmost = !topmost;
                    apply_zorder(hwnd, topmost);
                    save_settings(Settings {
                        topmost,
                        autonomy,
                        cross_monitor,
                        music_vibe,
                    });
                }
                TOGGLE_AUTONOMY => {
                    autonomy = !autonomy;
                    save_settings(Settings {
                        topmost,
                        autonomy,
                        cross_monitor,
                        music_vibe,
                    });
                    occluded_since = None;
                    if !autonomy
                        && matches!(
                            life,
                            Life::Stroll { .. }
                                | Life::Evade { .. }
                                | Life::Hop { .. }
                                | Life::Playing
                                | Life::Peek
                        )
                    {
                        switch_life(
                            &mut life,
                            if perch.is_some() { Life::Sitting } else { Life::Idle },
                            20.0,
                            &mut state_began,
                            &mut state_duration,
                            &mut dirty,
                        );
                    }
                }
                RESET | SHOW => {
                    if msg.message == RESET {
                        perch = None;
                        manual_sit = false;
                        pos = home_on(POINT {
                            x: pos.x + WIDTH / 2,
                            y: pos.y + TOP + EDGE / 2,
                        });
                        anchor = pos;
                        walk_x = pos.x as f32;
                        walk_y = pos.y as f32;
                        evade_cooldown = Instant::now();
                        occluded_since = None;
                        visible = true;
                        save_position(pos);
                    } else {
                        visible = !visible;
                    }
                    ShowWindow(hwnd, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE });
                    if visible {
                        apply_zorder(hwnd, topmost);
                    }
                    SetTimer(hwnd, 1, if visible { 16 } else { 500 }, None);
                    dirty = true;
                }
                EXIT => break,
                _ => {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
        if let Ok(mut j) = journal.lock() {
            j.flush_if_idle(true);
        }
        Shell_NotifyIconW(NIM_DELETE, &tray);
        DestroyIcon(tray.hIcon);
        DestroyWindow(hwnd);
        Ok(())
    }
}
