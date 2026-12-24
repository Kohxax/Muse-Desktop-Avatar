use anyhow::{Result, ensure};
use image::RgbaImage;
use std::ptr::null_mut;
use windows_sys::Win32::{Foundation::*, Graphics::Gdi::*, UI::WindowsAndMessaging::*};

pub const EDGE: i32 = 208;
pub const WIDTH: i32 = 300;
pub const TOP: i32 = 96;
pub const BOTTOM_PAD: i32 = 10;
pub const HEIGHT: i32 = TOP + EDGE + BOTTOM_PAD;

#[derive(Clone, Copy)]
pub struct Pose {
    pub scale_x: f32,
    pub scale_y: f32,
    pub tilt: f32,
    pub offset_x: f32,
    pub offset_y: f32,
    pub flip_x: bool,
    pub shadow: f32,
}

impl Default for Pose {
    fn default() -> Self {
        Self {
            scale_x: 1.0,
            scale_y: 1.0,
            tilt: 0.0,
            offset_x: 0.0,
            offset_y: 0.0,
            flip_x: false,
            shadow: 1.0,
        }
    }
}

impl Pose {
    pub fn is_identity(&self) -> bool {
        (self.scale_x - 1.0).abs() < 0.002
            && (self.scale_y - 1.0).abs() < 0.002
            && self.tilt.abs() < 0.002
            && self.offset_x.abs() < 0.2
            && self.offset_y.abs() < 0.2
            && !self.flip_x
    }
}

#[derive(Clone, Copy)]
pub enum ParticleKind {
    Heart,
    Sparkle,
    Note,
    SleepZ,
}

#[derive(Clone, Copy)]
pub struct Particle {
    pub kind: ParticleKind,
    pub x: f32,
    pub y: f32,
    pub vx: f32,
    pub vy: f32,
    pub size: f32,
    pub age: f32,
    pub life: f32,
    pub phase: f32,
}

fn blend_premul(dst: &mut u32, r: f32, g: f32, b: f32, a: f32) {
    if a <= 0.002 {
        return;
    }
    let a = a.clamp(0.0, 1.0);
    let inv = 1.0 - a;
    let d = *dst;
    let da = ((d >> 24) & 0xff) as f32 / 255.0;
    let dr = ((d >> 16) & 0xff) as f32;
    let dg = ((d >> 8) & 0xff) as f32;
    let db = (d & 0xff) as f32;

    let oa = (a + da * inv).clamp(0.0, 1.0);
    let or = (r * a + dr * inv).clamp(0.0, 255.0) as u32;
    let og = (g * a + dg * inv).clamp(0.0, 255.0) as u32;
    let ob = (b * a + db * inv).clamp(0.0, 255.0) as u32;
    *dst = ((oa * 255.0).round() as u32) << 24 | (or << 16) | (og << 8) | ob;
}

fn sample_bilinear(img: &RgbaImage, fx: f32, fy: f32) -> [f32; 4] {
    let w = img.width() as i32;
    let h = img.height() as i32;
    if fx < -0.5 || fy < -0.5 || fx > (w as f32 - 0.5) || fy > (h as f32 - 0.5) {
        return [0.0; 4];
    }
    let x0 = fx.floor() as i32;
    let y0 = fy.floor() as i32;
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;
    let fetch = |x: i32, y: i32| -> [f32; 4] {
        if x < 0 || y < 0 || x >= w || y >= h {
            return [0.0; 4];
        }
        let p = img.get_pixel(x as u32, y as u32).0;
        let a = p[3] as f32 / 255.0;
        [p[0] as f32 * a, p[1] as f32 * a, p[2] as f32 * a, a]
    };
    let c00 = fetch(x0, y0);
    let c10 = fetch(x0 + 1, y0);
    let c01 = fetch(x0, y0 + 1);
    let c11 = fetch(x0 + 1, y0 + 1);
    let mut out = [0.0; 4];
    for i in 0..4 {
        let top = c00[i] + (c10[i] - c00[i]) * tx;
        let bot = c01[i] + (c11[i] - c01[i]) * tx;
        out[i] = top + (bot - top) * ty;
    }
    out
}

fn sd_heart(px: f32, py: f32) -> f32 {
    let x = px.abs();
    let y = py;
    if y + x > 1.0 {
        let dx = x - 0.25;
        let dy = y - 0.75;
        (dx * dx + dy * dy).sqrt() - std::f32::consts::FRAC_1_SQRT_2 * 0.5
    } else {
        let d1 = x * x + (y - 1.0) * (y - 1.0);
        let m = 0.5 * (x + y).max(0.0);
        let d2 = (x - m) * (x - m) + (y - m) * (y - m);
        let d = d1.min(d2).sqrt();
        if x - y > 0.0 { d } else { -d }
    }
}

fn seg_dist(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let pax = px - ax;
    let pay = py - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let h = ((pax * bax + pay * bay) / (bax * bax + bay * bay)).clamp(0.0, 1.0);
    ((pax - bax * h).powi(2) + (pay - bay * h).powi(2)).sqrt()
}

fn draw_shadow(pixels: &mut [u32], pose: Pose) {
    if pose.shadow <= 0.01 {
        return;
    }
    let lift = (-pose.offset_y).max(0.0);
    let fade = (1.0 - lift / 56.0).clamp(0.0, 1.0) * pose.shadow;
    if fade <= 0.01 {
        return;
    }
    let cx = WIDTH as f32 * 0.5 + pose.offset_x;
    let cy = (TOP + EDGE) as f32 - 3.0;
    let rx = 44.0 * pose.scale_x * (1.0 - lift / 120.0).clamp(0.5, 1.15);
    let ry = 8.0 * (1.0 - lift / 120.0).clamp(0.5, 1.0);
    let x0 = ((cx - rx - 2.0).floor() as i32).max(0);
    let x1 = ((cx + rx + 2.0).ceil() as i32).min(WIDTH - 1);
    let y0 = ((cy - ry - 2.0).floor() as i32).max(0);
    let y1 = ((cy + ry + 2.0).ceil() as i32).min(HEIGHT - 1);
    for y in y0..=y1 {
        let dy = (y as f32 + 0.5 - cy) / ry;
        let dy2 = dy * dy;
        for x in x0..=x1 {
            let dx = (x as f32 + 0.5 - cx) / rx;
            let d2 = dx * dx + dy2;
            if d2 < 1.0 {
                let falloff = (1.0 - d2).powi(2);
                let a = 0.22 * fade * falloff;
                blend_premul(&mut pixels[(y * WIDTH + x) as usize], 40.0, 24.0, 56.0, a);
            }
        }
    }
}

fn draw_particle(pixels: &mut [u32], p: &Particle) {
    let t = (p.age / p.life).clamp(0.0, 1.0);
    let alpha = if t < 0.16 {
        t / 0.16
    } else {
        (1.0 - (t - 0.16) / 0.84).powf(1.35)
    };
    if alpha <= 0.01 {
        return;
    }
    let scale = if t < 0.18 {
        0.55 + 0.45 * (t / 0.18)
    } else {
        1.0 + 0.12 * t
    };
    let r = p.size * scale;
    let pad = (r * 1.6).ceil() as i32 + 2;
    let cx = p.x;
    let cy = p.y;
    let x0 = (cx as i32 - pad).max(0);
    let x1 = (cx as i32 + pad).min(WIDTH - 1);
    let y0 = (cy as i32 - pad).max(0);
    let y1 = (cy as i32 + pad).min(HEIGHT - 1);

    for y in y0..=y1 {
        let ny = (y as f32 + 0.5 - cy) / r;
        for x in x0..=x1 {
            let nx = (x as f32 + 0.5 - cx) / r;
            let (cov, col) = match p.kind {
                ParticleKind::Heart => {
                    let hx = nx * 0.78;
                    let hy = 0.52 - ny * 0.78;
                    let d = sd_heart(hx, hy) * (r / 0.78);
                    let cov = (0.5 - d).clamp(0.0, 1.0);
                    // Subtle soft gradient so the heart looks plump and cute.
                    let hi = (-ny * 0.5 + 0.5).clamp(0.0, 1.0);
                    let col = (255.0, 108.0 + hi * 38.0, 152.0 + hi * 28.0);
                    (cov, col)
                }
                ParticleKind::Sparkle => {
                    let ax = nx.abs();
                    let ay = ny.abs();
                    let star = (ax.powf(0.55) + ay.powf(0.55) - 0.92) * r * 0.75;
                    let cov = (0.5 - star).clamp(0.0, 1.0);
                    let col = if p.phase > 0.5 {
                        (255.0, 214.0, 102.0)
                    } else {
                        (206.0, 152.0, 245.0)
                    };
                    (cov, col)
                }
                ParticleKind::Note => {
                    // Little musical eighth note (head + stem + flag)
                    let head = (((nx + 0.25) / 0.42).powi(2) + ((ny - 0.38) / 0.32).powi(2)).sqrt() - 1.0;
                    let stem = seg_dist(nx, ny, 0.10, 0.32, 0.10, -0.62) - 0.12;
                    let flag = seg_dist(nx, ny, 0.10, -0.62, 0.58, -0.32) - 0.11;
                    let d = (head * 0.35).min(stem).min(flag) * r;
                    let cov = (0.5 - d).clamp(0.0, 1.0);
                    (cov, (157.0, 124.0, 230.0))
                }
                ParticleKind::SleepZ => {
                    let top = seg_dist(nx, ny, -0.48, -0.52, 0.48, -0.52);
                    let diag = seg_dist(nx, ny, 0.48, -0.52, -0.48, 0.52);
                    let bot = seg_dist(nx, ny, -0.48, 0.52, 0.48, 0.52);
                    let d = (top.min(diag).min(bot) - 0.17) * r;
                    let cov = (0.5 - d).clamp(0.0, 1.0);
                    (cov, (148.0, 134.0, 206.0))
                }
            };
            if cov > 0.01 {
                blend_premul(
                    &mut pixels[(y * WIDTH + x) as usize],
                    col.0,
                    col.1,
                    col.2,
                    cov * alpha * 0.92,
                );
            }
        }
    }
}

pub struct Surface {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u32,
}

impl Surface {
    pub fn new() -> Result<Self> {
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            ensure!(!dc.is_null(), "描画領域の作成に失敗しました");
            let mut info = BITMAPINFO::default();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as _,
                biWidth: WIDTH,
                biHeight: -HEIGHT,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            };
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bitmap.is_null() {
                DeleteDC(dc);
                anyhow::bail!("ビットマップを作成できません")
            }
            let old = SelectObject(dc, bitmap);
            Ok(Self {
                dc,
                bitmap,
                old,
                bits: bits.cast(),
            })
        }
    }

    pub fn paint(
        &self,
        window: HWND,
        position: POINT,
        frame: &RgbaImage,
        prev: Option<(&RgbaImage, f32, bool)>,
        pose: Pose,
        particles: &[Particle],
    ) -> Result<()> {
        unsafe {
            let pixels = std::slice::from_raw_parts_mut(self.bits, (WIDTH * HEIGHT) as usize);
            pixels.fill(0);

            draw_shadow(pixels, pose);

            let base_x = (WIDTH - EDGE) as f32 * 0.5;
            let base_y = TOP as f32;

            if pose.is_identity() && prev.is_none() {
                let bx = (WIDTH - EDGE) / 2;
                let offset = (TOP * WIDTH + bx) as usize;
                for (row, src) in frame.rows().enumerate() {
                    let start = offset + row * WIDTH as usize;
                    for (out, p) in pixels[start..start + EDGE as usize].iter_mut().zip(src) {
                        let a = p.0[3] as f32 / 255.0;
                        if a > 0.002 {
                            blend_premul(out, p.0[0] as f32, p.0[1] as f32, p.0[2] as f32, a);
                        }
                    }
                }
            } else {
                // Pivot at the feet center so squash & tilt feel grounded on the taskbar.
                let px_canvas = base_x + EDGE as f32 * 0.5 + pose.offset_x;
                let py_canvas = base_y + EDGE as f32 - 4.0 + pose.offset_y;
                let px_src = EDGE as f32 * 0.5;
                let py_src = EDGE as f32 - 4.0;
                let cos = (-pose.tilt).cos();
                let sin = (-pose.tilt).sin();
                let inv_sx = 1.0 / pose.scale_x.max(0.2);
                let inv_sy = 1.0 / pose.scale_y.max(0.2);

                let x0 = ((px_canvas - EDGE as f32 * 0.8).floor() as i32).max(0);
                let x1 = ((px_canvas + EDGE as f32 * 0.8).ceil() as i32).min(WIDTH - 1);
                let y0 = ((py_canvas - EDGE as f32 * 1.25).floor() as i32).max(0);
                let y1 = ((py_canvas + 24.0).ceil() as i32).min(HEIGHT - 1);

                for y in y0..=y1 {
                    let dy = y as f32 + 0.5 - py_canvas;
                    let row = (y * WIDTH) as usize;
                    for x in x0..=x1 {
                        let dx = x as f32 + 0.5 - px_canvas;
                        let rx = (dx * cos - dy * sin) * inv_sx;
                        let ry = (dx * sin + dy * cos) * inv_sy;
                        let sx = if pose.flip_x { px_src - rx } else { px_src + rx };
                        let sy = py_src + ry;
                        let mut c = sample_bilinear(frame, sx, sy);
                        if let Some((old_img, t, old_flip)) = prev {
                            let old_sx = if old_flip { px_src - rx } else { px_src + rx };
                            let old = sample_bilinear(old_img, old_sx, sy);
                            let inv = 1.0 - t;
                            for i in 0..4 {
                                c[i] = old[i] * inv + c[i] * t;
                            }
                        }
                        let a = c[3].clamp(0.0, 1.0);
                        if a > 0.004 {
                            let inv = 1.0 - a;
                            let d = pixels[row + x as usize];
                            let da = ((d >> 24) & 0xff) as f32 / 255.0;
                            let dr = ((d >> 16) & 0xff) as f32;
                            let dg = ((d >> 8) & 0xff) as f32;
                            let db = (d & 0xff) as f32;
                            let oa = (a + da * inv).clamp(0.0, 1.0);
                            let or = (c[0] + dr * inv).clamp(0.0, 255.0) as u32;
                            let og = (c[1] + dg * inv).clamp(0.0, 255.0) as u32;
                            let ob = (c[2] + db * inv).clamp(0.0, 255.0) as u32;
                            pixels[row + x as usize] =
                                ((oa * 255.0).round() as u32) << 24 | (or << 16) | (og << 8) | ob;
                        }
                    }
                }
            }

            for p in particles {
                draw_particle(pixels, p);
            }

            self.present(window, position, HEIGHT)
        }
    }

    fn present(&self, window: HWND, position: POINT, height: i32) -> Result<()> {
        unsafe {
            let blend = BLENDFUNCTION {
                BlendOp: 0,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: 1,
            };
            let size = SIZE {
                cx: WIDTH,
                cy: height,
            };
            ensure!(
                UpdateLayeredWindow(
                    window,
                    null_mut(),
                    &position,
                    &size,
                    self.dc,
                    &POINT::default(),
                    0,
                    &blend,
                    ULW_ALPHA
                ) != 0,
                "レイヤー描画に失敗しました"
            );
            Ok(())
        }
    }

    pub fn icon(&self, frame: &RgbaImage) -> HICON {
        let small = image::imageops::resize(frame, 32, 32, image::imageops::FilterType::Lanczos3);
        let mut data = Vec::new();
        for p in small.pixels() {
            let [r, g, b, a] = p.0.map(u32::from);
            data.push((a << 24) | ((r * a / 255) << 16) | ((g * a / 255) << 8) | (b * a / 255));
        }
        unsafe {
            let color = CreateBitmap(32, 32, 1, 32, data.as_ptr().cast());
            let mask = CreateBitmap(32, 32, 1, 1, [0u8; 128].as_ptr().cast());
            let icon = CreateIconIndirect(&ICONINFO {
                fIcon: 1,
                hbmMask: mask,
                hbmColor: color,
                ..Default::default()
            });
            DeleteObject(color);
            DeleteObject(mask);
            icon
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}
