use crate::{account, avatar::matte};
use anyhow::{Context, Result, ensure};
use image::{
    RgbaImage,
    imageops::{FilterType, crop_imm, overlay, resize},
};
use std::{collections::VecDeque, path::Path};
use windows::{Win32::Media::MediaFoundation::*, core::HSTRING};

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

// Target full-body proportions matched to `still.png` / `waking` / `making_something`.
const FULL_BODY_HEIGHT_RATIO: f32 = 0.935;
const FULL_BODY_BOTTOM_RATIO: f32 = 0.037;
// Seated poses naturally occupy less vertical height while keeping head scale consistent.
const SIT_BODY_HEIGHT_RATIO: f32 = 0.78;
const LIFT_BODY_HEIGHT_RATIO: f32 = 0.91;
const LIFT_BODY_BOTTOM_RATIO: f32 = 0.05;

struct Reader {
    source: IMFSourceReader,
    w: u32,
    h: u32,
    bottom_up: bool,
}

impl Reader {
    fn open(path: &Path) -> Result<Self> {
        unsafe {
            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 1)?;
            let attrs = attrs.unwrap();
            attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
            let source = MFCreateSourceReaderFromURL(&HSTRING::from(path.as_os_str()), &attrs)?;
            let rgb = MFCreateMediaType()?;
            rgb.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            rgb.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
            source.SetCurrentMediaType(VIDEO, None, &rgb)?;
            let format = source.GetCurrentMediaType(VIDEO)?;
            let size = format.GetUINT64(&MF_MT_FRAME_SIZE)?;
            let (w, h) = ((size >> 32) as u32, size as u32);
            ensure!(w > 0 && h > 0 && w <= 2048 && h <= 2048, "video dimensions");
            let stride = format.GetUINT32(&MF_MT_DEFAULT_STRIDE).unwrap_or(w * 4) as i32;
            ensure!(stride.unsigned_abs() == w * 4, "video stride");
            Ok(Self {
                source,
                w,
                h,
                bottom_up: stride < 0,
            })
        }
    }

    fn next(&self) -> Result<Option<(i64, RgbaImage)>> {
        unsafe {
            loop {
                let (mut flags, mut time, mut sample) = (0, 0, None);
                self.source.ReadSample(
                    VIDEO,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut time),
                    Some(&mut sample),
                )?;
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    return Ok(None);
                }
                ensure!(flags & MF_SOURCE_READERF_ERROR.0 as u32 == 0, "video error");
                let Some(sample) = sample else { continue };
                let buffer = sample.ConvertToContiguousBuffer()?;
                let (mut data, mut len) = (std::ptr::null_mut(), 0);
                buffer.Lock(&mut data, None, Some(&mut len))?;
                let bytes = std::slice::from_raw_parts(data, len as usize).to_vec();
                buffer.Unlock()?;
                let mut frame =
                    RgbaImage::from_raw(self.w, self.h, bytes).context("short video frame")?;
                if self.bottom_up {
                    image::imageops::flip_vertical_in_place(&mut frame)
                }
                for p in frame.pixels_mut() {
                    p.0.swap(0, 2);
                }
                return Ok(Some((time, frame)));
            }
        }
    }
}

pub struct Clip {
    pub frames: Vec<Frame>,
    pub ms: u64,
}

pub struct Frame {
    start: usize,
    end: usize,
    data: Box<[u8]>,
}

impl Frame {
    fn pack(image: RgbaImage) -> Self {
        // Trim the empty ends. LZ4 encodes gaps between rows without a separate crop buffer.
        let pixels = image.as_raw();
        let start = pixels.iter().position(|&b| b != 0).unwrap_or(0);
        let end = pixels.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
        let data = lz4_flex::block::compress(&pixels[start..end]).into_boxed_slice();
        Self { start, end, data }
    }

    pub fn unpack_into(&self, image: &mut RgbaImage) -> Result<()> {
        let pixels: &mut [u8] = image.as_mut();
        pixels[..self.start].fill(0);
        pixels[self.end..].fill(0);
        if self.start != self.end {
            lz4_flex::block::decompress_into(&self.data, &mut pixels[self.start..self.end])?;
        }
        Ok(())
    }
}

fn flood_bg_distance_seeded(
    w: usize,
    h: usize,
    is_bg: impl Fn(usize, usize) -> bool,
    extra_seed: impl Fn(usize, usize) -> bool,
) -> Vec<u8> {
    let mut bg = vec![false; w * h];
    let mut queue = VecDeque::new();
    for x in 0..w {
        for y in [0, h - 1] {
            if is_bg(x, y) && !bg[y * w + x] {
                bg[y * w + x] = true;
                queue.push_back((x, y));
            }
        }
    }
    for y in 0..h {
        for x in [0, w - 1] {
            if is_bg(x, y) && !bg[y * w + x] {
                bg[y * w + x] = true;
                queue.push_back((x, y));
            }
        }
    }
    for y in 0..h {
        for x in 0..w {
            let idx = y * w + x;
            if !bg[idx] && extra_seed(x, y) && is_bg(x, y) {
                bg[idx] = true;
                queue.push_back((x, y));
            }
        }
    }
    while let Some((x, y)) = queue.pop_front() {
        let neighbors = [
            (x.wrapping_sub(1), y),
            (x + 1, y),
            (x, y.wrapping_sub(1)),
            (x, y + 1),
        ];
        for (nx, ny) in neighbors {
            if nx < w && ny < h && !bg[ny * w + nx] && is_bg(nx, ny) {
                bg[ny * w + nx] = true;
                queue.push_back((nx, ny));
            }
        }
    }
    let mut dist = vec![3u8; w * h];
    for i in 0..w * h {
        if bg[i] {
            dist[i] = 0;
        }
    }
    for pass in 1..=2u8 {
        let prev = pass - 1;
        for y in 0..h {
            for x in 0..w {
                let idx = y * w + x;
                if dist[idx] <= prev {
                    continue;
                }
                let touches = (x > 0 && dist[idx - 1] == prev)
                    || (x + 1 < w && dist[idx + 1] == prev)
                    || (y > 0 && dist[idx - w] == prev)
                    || (y + 1 < h && dist[idx + w] == prev);
                if touches {
                    dist[idx] = pass;
                }
            }
        }
    }
    dist
}

fn flood_bg_distance(w: usize, h: usize, is_bg: impl Fn(usize, usize) -> bool) -> Vec<u8> {
    flood_bg_distance_seeded(w, h, is_bg, |_, _| false)
}

// Flood-fill pure black background from the image edges and soften/defringe the 2px rim.
fn matte_dark_bg(img: &mut RgbaImage) {
    let w = img.width() as usize;
    let h = img.height() as usize;
    let dist = flood_bg_distance(w, h, |x, y| {
        let [r, g, b, _] = img.get_pixel(x as u32, y as u32).0;
        r.max(g).max(b) <= 18
    });
    for y in 0..h {
        for x in 0..w {
            let d = dist[y * w + x];
            let p = img.get_pixel_mut(x as u32, y as u32);
            if d == 0 {
                p.0 = [0, 0, 0, 0];
            } else if d <= 2 {
                let peak = p.0[0].max(p.0[1]).max(p.0[2]) as i32;
                let ramp = if d == 1 { 64 } else { 42 };
                let a = ((peak - 12) * 255 / ramp).clamp(0, 255);
                if a < 10 {
                    p.0 = [0, 0, 0, 0];
                } else {
                    let denom = a.max(72);
                    for i in 0..3 {
                        p.0[i] = ((p.0[i] as i32 * 255 + denom / 2) / denom).min(255) as u8;
                    }
                    p.0[3] = a as u8;
                }
            } else {
                p.0[3] = 255;
            }
        }
    }
}

// Flood-fill pure white background (and optionally soft neutral floor shadows) from the edges
// and soften/defringe the 2px rim.
fn matte_light_bg_ex(img: &mut RgbaImage, remove_soft_shadow: bool) {
    let w = img.width() as usize;
    let h = img.height() as usize;
    let lower_y = h * 58 / 100;
    let foot_y = h * 70 / 100;
    let is_foot_shadow = |x: usize, y: usize, r: u8, g: u8, b: u8| -> bool {
        let _ = x;
        if !remove_soft_shadow || y < foot_y {
            return false;
        }
        let min_c = r.min(g).min(b) as u32;
        let max_c = r.max(g).max(b) as u32;
        let chroma = max_c - min_c;
        // Floor contact shadows under the feet are brighter and much less saturated than the
        // purple fur feet (which have low min_c and/or high saturation).
        (min_c >= 140 && chroma <= 38 && chroma * 100 <= max_c.max(1) * 24)
            || (min_c >= 105 && chroma <= 20 && chroma * 100 <= max_c.max(1) * 16)
    };
    let dist = flood_bg_distance_seeded(
        w,
        h,
        |x, y| {
            let [r, g, b, _] = img.get_pixel(x as u32, y as u32).0;
            let min_c = r.min(g).min(b);
            if min_c >= 236 {
                return true;
            }
            if remove_soft_shadow {
                let max_c = r.max(g).max(b);
                let chroma = max_c - min_c;
                // Remove bright, low-saturation background halo / shadows without eating into fur.
                if min_c >= 176 && chroma <= 22 {
                    return true;
                }
                if is_foot_shadow(x, y, r, g, b) {
                    return true;
                }
            }
            false
        },
        |x, y| {
            // Also seed enclosed pure-white gaps in the lower body (e.g. between legs during walking).
            if !remove_soft_shadow || y < lower_y {
                return false;
            }
            let [r, g, b, _] = img.get_pixel(x as u32, y as u32).0;
            let min_c = r.min(g).min(b);
            let max_c = r.max(g).max(b);
            (min_c >= 224 && (max_c - min_c) <= 18) || is_foot_shadow(x, y, r, g, b)
        },
    );
    for y in 0..h {
        for x in 0..w {
            let d = dist[y * w + x];
            let p = img.get_pixel_mut(x as u32, y as u32);
            if d == 0 {
                p.0 = [0, 0, 0, 0];
            } else if d <= 2 {
                let min_c = p.0[0].min(p.0[1]).min(p.0[2]) as i32;
                let max_c = p.0[0].max(p.0[1]).max(p.0[2]) as i32;
                let chroma = max_c - min_c;
                let ink = 255 - min_c;
                // Slightly stronger defringe for soft-shadow video edges so no light halo lingers.
                let (ramp, floor) = if remove_soft_shadow {
                    if d == 1 { (96, 16) } else { (56, 10) }
                } else if d == 1 {
                    (72, 8)
                } else {
                    (44, 8)
                };
                let mut a = ((ink - floor) * 255 / ramp).clamp(0, 255);
                if remove_soft_shadow {
                    if min_c >= 172 && chroma <= 24 {
                        a = (a * chroma / 24).min(a);
                    }
                    if y >= foot_y && min_c >= 110 && chroma * 100 <= max_c.max(1) * 28 {
                        a = (a * chroma / 36).min(a);
                    }
                }
                if a < 10 {
                    p.0 = [0, 0, 0, 0];
                } else {
                    let af = (a as f32 / 255.0).max(0.28);
                    for i in 0..3 {
                        let unmixed = (p.0[i] as f32 - 255.0 * (1.0 - af)) / af;
                        p.0[i] = unmixed.clamp(0.0, 255.0).round() as u8;
                    }
                    p.0[3] = a as u8;
                }
            } else {
                p.0[3] = 255;
            }
        }
    }
}

fn matte_light_bg(img: &mut RgbaImage) {
    matte_light_bg_ex(img, false);
}

fn non_transparent_bounds(img: &RgbaImage, alpha_min: u8) -> Option<(u32, u32, u32, u32)> {
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (u32::MAX, u32::MAX, 0u32, 0u32);
    for (x, y, p) in img.enumerate_pixels() {
        if p.0[3] >= alpha_min {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    }
    if min_x <= max_x && min_y <= max_y {
        Some((min_x, min_y, max_x - min_x + 1, max_y - min_y + 1))
    } else {
        None
    }
}

fn fit_body(
    img: &RgbaImage,
    bounds: (u32, u32, u32, u32),
    edge: u32,
    height_ratio: f32,
    bottom_ratio: f32,
    filter: FilterType,
) -> RgbaImage {
    let (bx, by, bw, bh) = bounds;
    let scale = ((edge as f32 * height_ratio) / bh as f32)
        .min((edge as f32 * 0.96) / bw as f32);
    let rw = ((bw as f32 * scale).round() as u32).clamp(1, edge);
    let rh = ((bh as f32 * scale).round() as u32).clamp(1, edge);
    let dst_x = (edge - rw) / 2;
    let bottom_margin = (edge as f32 * bottom_ratio).round() as u32;
    let dst_y = edge.saturating_sub(rh + bottom_margin);
    let cropped = crop_imm(img, bx, by, bw, bh).to_image();
    let scaled = resize(&cropped, rw, rh, filter);
    let mut canvas = RgbaImage::new(edge, edge);
    overlay(&mut canvas, &scaled, dst_x as i64, dst_y as i64);
    canvas
}

fn fit_full_body(img: &RgbaImage, bounds: (u32, u32, u32, u32), edge: u32, filter: FilterType) -> RgbaImage {
    fit_body(
        img,
        bounds,
        edge,
        FULL_BODY_HEIGHT_RATIO,
        FULL_BODY_BOTTOM_RATIO,
        filter,
    )
}

fn fit_closeup(img: &RgbaImage, edge: u32, scale: f32, fade_bottom_px: u32) -> RgbaImage {
    let size = ((edge as f32 * scale).round() as u32).clamp(1, edge);
    let mut scaled = resize(img, size, size, FilterType::Triangle);
    if fade_bottom_px > 0 {
        let fade = fade_bottom_px.min(size);
        let start_y = size - fade;
        for y in start_y..size {
            let t = (size - 1 - y) as f32 / fade as f32;
            let factor = t * t * (3.0 - 2.0 * t); // smoothstep fade to transparent at bottom cut
            for x in 0..size {
                let p = scaled.get_pixel_mut(x, y);
                p.0[3] = (p.0[3] as f32 * factor).round() as u8;
            }
        }
    }
    let mut canvas = RgbaImage::new(edge, edge);
    let dst_x = (edge - size) / 2;
    let dst_y = edge - size;
    overlay(&mut canvas, &scaled, dst_x as i64, dst_y as i64);
    canvas
}

fn measure_bounds_dark(dark_path: &Path) -> Result<(u32, u32, u32, u32)> {
    let dark = Reader::open(dark_path)?;
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (u32::MAX, u32::MAX, 0u32, 0u32);
    let mut count = 0usize;
    while let Some((_, mut d)) = dark.next()? {
        if count % 4 == 0 {
            matte_dark_bg(&mut d);
            if let Some((x0, y0, bw, bh)) = non_transparent_bounds(&d, 40) {
                min_x = min_x.min(x0);
                min_y = min_y.min(y0);
                max_x = max_x.max(x0 + bw - 1);
                max_y = max_y.max(y0 + bh - 1);
            }
        }
        count += 1;
        ensure!(count <= 600, "video length");
    }
    if min_x <= max_x && min_y <= max_y {
        Ok((min_x, min_y, max_x - min_x + 1, max_y - min_y + 1))
    } else {
        Ok((0, 0, dark.w, dark.h))
    }
}

fn decode_dark_only(dark_path: &Path, edge: u32) -> Result<Clip> {
    let bounds = measure_bounds_dark(dark_path)?;
    let dark = Reader::open(dark_path)?;
    let mut frames = Vec::new();
    let mut first = None;
    let mut last = 0;
    while let Some((time, mut d)) = dark.next()? {
        if first.is_none() {
            first = Some(time);
        }
        matte_dark_bg(&mut d);
        frames.push(Frame::pack(fit_full_body(&d, bounds, edge, FilterType::Triangle)));
        last = time;
        ensure!(frames.len() <= 600, "video length");
    }
    ensure!(frames.len() > 1, "empty video");
    let span = (last - first.unwrap_or(0)).max(1) as u64;
    let ms = (span / 10000 / (frames.len() - 1) as u64).clamp(10, 160);
    Ok(Clip { frames, ms })
}

pub fn decode(dir: &Path, name: &str, edge: u32) -> Result<Clip> {
    let light_path = dir.join(format!("{name}-light.mp4"));
    let dark_path = dir.join(format!("{name}-dark.mp4"));
    if name == "call_idle" {
        return decode_dark_only(&dark_path, edge);
    }

    // Normalize close-up variants so face/head scale matches full-body motions.
    let closeup = match name {
        "idle" => Some((0.80f32, 14u32)),
        "milestone_level_up" => Some((0.90f32, 14u32)),
        "working" => Some((0.95f32, 0u32)),
        _ => None,
    };

    let light = Reader::open(&light_path)?;
    let dark = Reader::open(&dark_path)?;
    let mut frames = Vec::new();
    let mut first = None;
    let mut last = 0;
    while let Some((time, mut l)) = light.next()? {
        let Some((other, d)) = dark.next()? else {
            break;
        };
        ensure!((other - time).abs() < 150000, "video sync");
        if first.is_none() {
            first = Some(time);
        }
        matte(&mut l, &d)?;
        let frame = if let Some((scale, fade)) = closeup {
            fit_closeup(&l, edge, scale, fade)
        } else {
            resize(&l, edge, edge, FilterType::Triangle)
        };
        frames.push(Frame::pack(frame));
        last = time;
        ensure!(frames.len() <= 600, "video length");
    }
    ensure!(frames.len() > 1, "empty video");
    let span = (last - first.unwrap_or(0)).max(1) as u64;
    let ms = (span / 10000 / (frames.len() - 1) as u64).clamp(10, 160);
    Ok(Clip { frames, ms })
}

/// Load a custom still image from `%LOCALAPPDATA%\Muse-Desktop\custom\{name}.{png,webp,jpg,jpeg}`.
/// Automatically removes solid white or black backgrounds and aligns body height & bottom anchor.
fn load_custom_still_ex(
    dir: &Path,
    name: &str,
    edge: u32,
    height_ratio: f32,
    bottom_ratio: f32,
) -> Option<RgbaImage> {
    let path = ["png", "webp", "jpg", "jpeg"]
        .into_iter()
        .map(|ext| dir.join(format!("{name}.{ext}")))
        .find(|p| p.exists())?;
    let mut img = image::open(path).ok()?.to_rgba8();
    // Pre-downscale very large images so flood-fill is instant and anti-aliasing stays clean.
    if img.width() > 640 || img.height() > 640 {
        let scale = 640.0 / img.width().max(img.height()) as f32;
        let nw = (img.width() as f32 * scale).round().max(1.0) as u32;
        let nh = (img.height() as f32 * scale).round().max(1.0) as u32;
        img = resize(&img, nw, nh, FilterType::Lanczos3);
    }
    let (w, h) = img.dimensions();
    let corners = [
        img.get_pixel(0, 0).0,
        img.get_pixel(w - 1, 0).0,
        img.get_pixel(0, h - 1).0,
        img.get_pixel(w - 1, h - 1).0,
    ];
    let opaque_corners = corners.iter().all(|c| c[3] >= 250);
    if opaque_corners {
        let avg_luma: u32 = corners
            .iter()
            .map(|c| (c[0] as u32 + c[1] as u32 + c[2] as u32) / 3)
            .sum::<u32>()
            / 4;
        if avg_luma >= 200 {
            matte_light_bg(&mut img);
        } else if avg_luma <= 55 {
            matte_dark_bg(&mut img);
        }
    }
    let bounds = non_transparent_bounds(&img, 32).unwrap_or((0, 0, w, h));
    Some(fit_body(
        &img,
        bounds,
        edge,
        height_ratio,
        bottom_ratio,
        FilterType::Lanczos3,
    ))
}

pub fn load_custom_still(name: &str, edge: u32) -> Option<RgbaImage> {
    let dir = account::directory().ok()?.join("custom");
    load_custom_still_ex(
        &dir,
        name,
        edge,
        FULL_BODY_HEIGHT_RATIO,
        FULL_BODY_BOTTOM_RATIO,
    )
}

pub enum CustomMedia {
    Still(RgbaImage),
    Video(Clip),
}

#[derive(Default)]
pub struct CustomPoses {
    pub sit: Option<CustomMedia>,
    pub sit_blink_frames: Vec<Frame>,
    pub pet: Option<CustomMedia>,
    pub lift: Option<CustomMedia>,
}

fn is_face_skin(p: [u8; 4]) -> bool {
    let [r, g, b, a] = p;
    a >= 200
        && r >= 200
        && g >= 165
        && b >= 140
        && r >= g.saturating_add(4)
        && g.saturating_add(4) >= b
        && (r as i32 - b as i32) >= 12
}

fn is_stem_or_fur(p: [u8; 4]) -> bool {
    let [r, g, b, _] = p;
    // Green stem (G clearly above R) or purple fur (B clearly above G and darker than cream skin).
    (g as i32 - r as i32) >= 6 || ((b as i32 - g as i32) >= 12 && r < 185)
}

fn face_bounds(img: &RgbaImage) -> Option<(u32, u32, u32, u32)> {
    let (w, h) = img.dimensions();
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0u32, 0u32);
    let mut cnt = 0u32;
    let y_start = h * 20 / 100;
    let y_end = h * 72 / 100;
    let x_start = w * 18 / 100;
    let x_end = w * 82 / 100;
    for y in y_start..y_end {
        for x in x_start..x_end {
            if is_face_skin(img.get_pixel(x, y).0) {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
                cnt += 1;
            }
        }
    }
    if cnt >= 64 && x1 > x0 + 8 && y1 > y0 + 8 {
        Some((x0, y0, x1 - x0 + 1, y1 - y0 + 1))
    } else {
        None
    }
}

/// Build pure eye-blink frames composited onto frame 0 so head/body/silhouette never twitch.
fn build_pure_blink_frames(frames: &[RgbaImage], blink_peak: usize) -> Vec<Frame> {
    let f0 = &frames[0];
    let Some((bx0, by0, bw0, bh0)) = face_bounds(f0) else {
        return Vec::new();
    };
    let cx0 = bx0 as f32 + bw0 as f32 * 0.5;
    let cy0 = by0 as f32 + bh0 as f32 * 0.5;
    // Measure the actual eye-band vertical center from the strongest pixel changes inside the face.
    let mut eye_y_sum = 0.0f32;
    let mut eye_w_sum = 0.0f32;
    let src_peak = &frames[blink_peak];
    let (pdx, pdy) = if let Some((bx1, by1, bw1, bh1)) = face_bounds(src_peak) {
        let cx1 = bx1 as f32 + bw1 as f32 * 0.5;
        let cy1 = by1 as f32 + bh1 as f32 * 0.5;
        (
            (cx1 - cx0).round().clamp(-6.0, 6.0) as i32,
            (cy1 - cy0).round().clamp(-6.0, 6.0) as i32,
        )
    } else {
        (0, 0)
    };
    let (w, h) = f0.dimensions();
    let scan_x0 = bx0 + bw0 * 14 / 100;
    let scan_x1 = bx0 + bw0 * 86 / 100;
    let scan_y0 = by0 + bh0 * 18 / 100;
    let scan_y1 = by0 + bh0 * 72 / 100;
    for y in scan_y0..scan_y1 {
        for x in scan_x0..scan_x1 {
            let sx = x as i32 + pdx;
            let sy = y as i32 + pdy;
            if sx < 0 || sy < 0 || sx >= w as i32 || sy >= h as i32 {
                continue;
            }
            let p0 = f0.get_pixel(x, y).0;
            let p1 = src_peak.get_pixel(sx as u32, sy as u32).0;
            if is_stem_or_fur(p0) || is_stem_or_fur(p1) {
                continue;
            }
            let d = (p0[0] as i32 - p1[0] as i32).abs()
                + (p0[1] as i32 - p1[1] as i32).abs()
                + (p0[2] as i32 - p1[2] as i32).abs();
            if d >= 45 {
                let wt = d as f32;
                eye_y_sum += y as f32 * wt;
                eye_w_sum += wt;
            }
        }
    }
    let eye_cy = if eye_w_sum > 0.0 {
        (eye_y_sum / eye_w_sum).clamp(by0 as f32 + bh0 as f32 * 0.30, by0 as f32 + bh0 as f32 * 0.62)
    } else {
        by0 as f32 + bh0 as f32 * 0.46
    };
    // Keep the soft oval strictly inside the face boundary so hair/hood/stem edges are never touched.
    let rx = (bw0 as f32 * 0.38).max(4.0);
    let max_ry = ((eye_cy - by0 as f32 - 2.0).min(by0 as f32 + bh0 as f32 - eye_cy - 2.0)).max(3.0);
    let ry = (bh0 as f32 * 0.24).clamp(4.0, max_ry);

    // Pick half-closed -> closed frames around `blink_peak`.
    let half_idx = blink_peak.saturating_sub(2).max(1);
    let mid_idx = blink_peak.saturating_sub(1).max(1);
    let indices = if half_idx < mid_idx && mid_idx < blink_peak {
        vec![half_idx, mid_idx, blink_peak]
    } else if mid_idx < blink_peak {
        vec![mid_idx, blink_peak]
    } else {
        vec![blink_peak]
    };

    let mut out_frames = Vec::with_capacity(indices.len());
    for idx in indices {
        let src = &frames[idx];
        let (dx, dy) = if let Some((bx1, by1, bw1, bh1)) = face_bounds(src) {
            let cx1 = bx1 as f32 + bw1 as f32 * 0.5;
            let cy1 = by1 as f32 + bh1 as f32 * 0.5;
            (
                (cx1 - cx0).round().clamp(-6.0, 6.0) as i32,
                (cy1 - cy0).round().clamp(-6.0, 6.0) as i32,
            )
        } else {
            (0, 0)
        };

        let mut comp = f0.clone();
        let px0 = ((cx0 - rx - 1.0).floor() as i32).max(bx0 as i32 + 2) as u32;
        let px1 = ((cx0 + rx + 1.0).ceil() as i32).min((bx0 + bw0) as i32 - 3) as u32;
        let py0 = ((eye_cy - ry - 1.0).floor() as i32).max(by0 as i32 + 2) as u32;
        let py1 = ((eye_cy + ry + 1.0).ceil() as i32).min((by0 + bh0) as i32 - 3) as u32;

        for y in py0..=py1 {
            let ny = (y as f32 - eye_cy) / ry;
            for x in px0..=px1 {
                let nx = (x as f32 - cx0) / rx;
                let r2 = nx * nx + ny * ny;
                if r2 >= 1.0 {
                    continue;
                }
                let sx = x as i32 + dx;
                let sy = y as i32 + dy;
                if sx < 0 || sy < 0 || sx >= w as i32 || sy >= h as i32 {
                    continue;
                }
                let p0 = f0.get_pixel(x, y).0;
                let p1 = src.get_pixel(sx as u32, sy as u32).0;
                if p0[3] < 200 || p1[3] < 200 || is_stem_or_fur(p0) || is_stem_or_fur(p1) {
                    continue;
                }
                let dist = r2.sqrt();
                // Full weight in inner 65%, smoothstep feather to 0 at 100%.
                let m = if dist <= 0.65 {
                    1.0
                } else {
                    let t = ((1.0 - dist) / 0.35).clamp(0.0, 1.0);
                    t * t * (3.0 - 2.0 * t)
                };
                let inv = 1.0 - m;
                comp.put_pixel(
                    x,
                    y,
                    image::Rgba([
                        (p0[0] as f32 * inv + p1[0] as f32 * m).round() as u8,
                        (p0[1] as f32 * inv + p1[1] as f32 * m).round() as u8,
                        (p0[2] as f32 * inv + p1[2] as f32 * m).round() as u8,
                        p0[3],
                    ]),
                );
            }
        }
        out_frames.push(Frame::pack(comp));
    }
    out_frames
}

/// Detect a gentle blink peak frame near the start of a seated video where the eyes inside the
/// face change while the lower body remains still.
fn detect_blink_peak(frames: &[RgbaImage], ms: u64) -> Option<usize> {
    if frames.len() < 16 || (frames.len() as u64).saturating_mul(ms) < 2500 {
        return None;
    }
    let f0 = &frames[0];
    let (w, h) = f0.dimensions();
    let min_idx = ((220 / ms.max(1)) as usize).max(2);
    let max_idx = ((640 / ms.max(1)) as usize).min(frames.len() - 1);
    if min_idx >= max_idx {
        return None;
    }

    let (fx0, fy0, fx1, fy1) = if let Some((bx, by, bw, bh)) = face_bounds(f0) {
        (
            bx + bw * 12 / 100,
            by + bh * 18 / 100,
            bx + bw * 88 / 100,
            by + bh * 72 / 100,
        )
    } else {
        (w * 25 / 100, h * 26 / 100, w * 75 / 100, h * 56 / 100)
    };
    let ly0 = h * 70 / 100;

    let mut best: Option<(f32, usize)> = None;
    for (i, img) in frames.iter().enumerate().take(max_idx + 1).skip(min_idx) {
        let (mut face_sum, mut face_cnt) = (0u64, 0u64);
        let (mut lower_sum, mut lower_cnt) = (0u64, 0u64);
        for y in (fy0..fy1).step_by(2) {
            for x in (fx0..fx1).step_by(2) {
                let a = f0.get_pixel(x, y).0;
                let b = img.get_pixel(x, y).0;
                if a[3] < 40 && b[3] < 40 {
                    continue;
                }
                let d = (a[0] as i32 - b[0] as i32).abs() as u64
                    + (a[1] as i32 - b[1] as i32).abs() as u64
                    + (a[2] as i32 - b[2] as i32).abs() as u64;
                face_sum += d;
                face_cnt += 3;
            }
        }
        for y in (ly0..h).step_by(2) {
            for x in (0..w).step_by(2) {
                let a = f0.get_pixel(x, y).0;
                let b = img.get_pixel(x, y).0;
                if a[3] < 40 && b[3] < 40 {
                    continue;
                }
                let d = (a[0] as i32 - b[0] as i32).abs() as u64
                    + (a[1] as i32 - b[1] as i32).abs() as u64
                    + (a[2] as i32 - b[2] as i32).abs() as u64
                    + (a[3] as i32 - b[3] as i32).abs() as u64;
                lower_sum += d;
                lower_cnt += 4;
            }
        }
        if face_cnt == 0 || lower_cnt == 0 {
            continue;
        }
        let face_diff = face_sum as f32 / face_cnt as f32;
        let lower_diff = lower_sum as f32 / lower_cnt as f32;
        if lower_diff < 5.0 && face_diff > 1.2 && face_diff > lower_diff * 1.4 {
            if best.is_none_or(|(bf, _)| face_diff > bf) {
                best = Some((face_diff, i));
            }
        }
    }
    best.map(|(_, idx)| idx)
}

fn decode_custom_pose_video(
    path: &Path,
    edge: u32,
    height_ratio: f32,
    bottom_ratio: f32,
    seamless_loop: bool,
) -> Result<(Clip, Vec<Frame>)> {
    let raw = decode_raw_frames(path)?;
    let max_work = (edge * 2).max(420);
    let mut matted = Vec::with_capacity(raw.len());
    for (_, src) in &raw {
        let mut img = if src.width() > max_work || src.height() > max_work {
            let s = max_work as f32 / src.width().max(src.height()) as f32;
            let nw = (src.width() as f32 * s).round().max(1.0) as u32;
            let nh = (src.height() as f32 * s).round().max(1.0) as u32;
            resize(src, nw, nh, FilterType::Triangle)
        } else {
            src.clone()
        };
        matte_custom_video_frame(&mut img);
        matted.push(img);
    }
    let drift_range = (seamless_loop && matted.len() >= 12).then_some((0, matted.len() - 1));
    let mut fitted = fit_body_sequence(
        &matted,
        drift_range,
        edge,
        height_ratio,
        bottom_ratio,
        FilterType::Lanczos3,
    );
    let span = (raw.last().unwrap().0 - raw.first().unwrap().0).max(1) as u64;
    let ms = (span / (raw.len() - 1).max(1) as u64).clamp(16, 120);
    let blink_frames = if seamless_loop {
        detect_blink_peak(&fitted, ms)
            .map(|peak| build_pure_blink_frames(&fitted, peak))
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    // Softly blend the final few frames back into frame 0 so looping / returning to rest is seamless.
    if seamless_loop && fitted.len() >= 24 {
        let k = 5usize.min(fitted.len() / 6);
        let first = fitted[0].clone();
        let len = fitted.len();
        for i in 0..k {
            let t = (i + 1) as f32 / (k + 1) as f32;
            let dst = len - k + i;
            fitted[dst] = blend_rgba_premul(&fitted[dst], &first, t);
        }
    }
    let frames = fitted.into_iter().map(Frame::pack).collect();
    Ok((Clip { frames, ms }, blink_frames))
}

fn load_custom_pose_slot(
    dir: &Path,
    name: &str,
    edge: u32,
    height_ratio: f32,
    bottom_ratio: f32,
    seamless_loop: bool,
) -> (Option<CustomMedia>, Vec<Frame>) {
    let mp4 = dir.join(format!("{name}.mp4"));
    if mp4.exists() {
        if let Ok((clip, blink)) =
            decode_custom_pose_video(&mp4, edge, height_ratio, bottom_ratio, seamless_loop)
        {
            return (Some(CustomMedia::Video(clip)), blink);
        }
    }
    (
        load_custom_still_ex(dir, name, edge, height_ratio, bottom_ratio).map(CustomMedia::Still),
        Vec::new(),
    )
}

/// Load custom pose assets (`sit`, `pet`, `lift`) from `%LOCALAPPDATA%\Muse-Desktop\custom\`.
/// Each slot accepts either `{name}.mp4` (priority) or `{name}.{png,webp,jpg,jpeg}`.
pub fn load_custom_poses(edge: u32) -> CustomPoses {
    let Ok(root) = account::directory() else {
        return CustomPoses::default();
    };
    let dir = root.join("custom");
    let (sit, sit_blink_frames) = load_custom_pose_slot(
        &dir,
        "sit",
        edge,
        SIT_BODY_HEIGHT_RATIO,
        FULL_BODY_BOTTOM_RATIO,
        true,
    );
    let (pet, _) = load_custom_pose_slot(
        &dir,
        "pet",
        edge,
        FULL_BODY_HEIGHT_RATIO,
        FULL_BODY_BOTTOM_RATIO,
        true,
    );
    let (lift, _) = load_custom_pose_slot(
        &dir,
        "lift",
        edge,
        LIFT_BODY_HEIGHT_RATIO,
        LIFT_BODY_BOTTOM_RATIO,
        true,
    );
    CustomPoses {
        sit,
        sit_blink_frames,
        pet,
        lift,
    }
}

pub struct WalkClips {
    pub right: Option<Clip>,
    pub left: Option<Clip>,
}

impl WalkClips {
    pub fn for_dir(&self, dir: f32) -> Option<(&Clip, bool)> {
        if dir >= 0.0 {
            self.right
                .as_ref()
                .map(|c| (c, false))
                .or_else(|| self.left.as_ref().map(|c| (c, true)))
        } else {
            self.left
                .as_ref()
                .map(|c| (c, false))
                .or_else(|| self.right.as_ref().map(|c| (c, true)))
        }
    }

    pub fn is_empty(&self) -> bool {
        self.right.is_none() && self.left.is_none()
    }
}

fn matte_custom_video_frame(img: &mut RgbaImage) {
    let (w, h) = img.dimensions();
    let corners = [
        img.get_pixel(0, 0).0,
        img.get_pixel(w - 1, 0).0,
        img.get_pixel(0, h - 1).0,
        img.get_pixel(w - 1, h - 1).0,
    ];
    let avg_luma: u32 = corners
        .iter()
        .map(|c| (c[0] as u32 + c[1] as u32 + c[2] as u32) / 3)
        .sum::<u32>()
        / 4;
    if avg_luma >= 180 {
        matte_light_bg_ex(img, true);
    } else if avg_luma <= 65 {
        matte_dark_bg(img);
    } else {
        for p in img.pixels_mut() {
            p.0[3] = 255;
        }
    }
}

fn blend_rgba_premul(a: &RgbaImage, b: &RgbaImage, t: f32) -> RgbaImage {
    let (w, h) = a.dimensions();
    let mut out = RgbaImage::new(w, h);
    let inv = 1.0 - t;
    for (dst, (pa, pb)) in out.pixels_mut().zip(a.pixels().zip(b.pixels())) {
        let aa = pa.0[3] as f32 / 255.0;
        let ab = pb.0[3] as f32 / 255.0;
        let oa = (aa * inv + ab * t).clamp(0.0, 1.0);
        if oa <= 0.004 {
            dst.0 = [0, 0, 0, 0];
        } else {
            for i in 0..3 {
                let premul = pa.0[i] as f32 * aa * inv + pb.0[i] as f32 * ab * t;
                dst.0[i] = (premul / oa).clamp(0.0, 255.0).round() as u8;
            }
            dst.0[3] = (oa * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }
    out
}

fn fit_body_sequence(
    frames: &[RgbaImage],
    drift_range: Option<(usize, usize)>,
    edge: u32,
    height_ratio: f32,
    bottom_ratio: f32,
    filter: FilterType,
) -> Vec<RgbaImage> {
    let mut heights = Vec::with_capacity(frames.len());
    let mut centers = Vec::with_capacity(frames.len());
    let mut frame_centers: Vec<Option<(f32, f32)>> = Vec::with_capacity(frames.len());
    let mut max_w = 1u32;
    let mut ground_y = 0u32;
    let mut min_x_all = u32::MAX;
    let mut max_x_all = 0u32;
    let mut min_y_all = u32::MAX;

    for img in frames {
        if let Some((bx, by, bw, bh)) = non_transparent_bounds(img, 48) {
            heights.push(bh);
            let cx = bx as f32 + bw as f32 * 0.5;
            let cy = by as f32 + bh as f32 * 0.5;
            centers.push(cx);
            frame_centers.push(Some((cx, cy)));
            max_w = max_w.max(bw);
            ground_y = ground_y.max(by + bh - 1);
            min_x_all = min_x_all.min(bx);
            max_x_all = max_x_all.max(bx + bw - 1);
            min_y_all = min_y_all.min(by);
        } else {
            frame_centers.push(None);
        }
    }

    if heights.is_empty() {
        return frames
            .iter()
            .map(|img| resize(img, edge, edge, filter))
            .collect();
    }

    // Cancel any gradual camera/character position drift across the loop cycle while keeping
    // the periodic walking bounce intact.
    let (drift_start, drift_len, drift_dx, drift_dy) = if let Some((s, e)) = drift_range {
        if e < frame_centers.len() && e > s {
            if let (Some((sx, sy)), Some((ex, ey))) = (frame_centers[s], frame_centers[e]) {
                (s as f32, (e - s) as f32, ex - sx, ey - sy)
            } else {
                (0.0, 1.0, 0.0, 0.0)
            }
        } else {
            (0.0, 1.0, 0.0, 0.0)
        }
    } else {
        (0.0, 1.0, 0.0, 0.0)
    };

    heights.sort_unstable();
    centers.sort_by(|a, b| a.total_cmp(b));
    let ref_h = heights[heights.len() / 2].max(1) as f32;
    let ref_cx = centers[centers.len() / 2];
    let union_w = (max_x_all - min_x_all + 1).max(max_w) as f32;
    let union_h = (ground_y - min_y_all + 1) as f32;

    // Match resting body height while preventing any bounced frame from clipping at top/sides.
    let bottom_margin = (edge as f32 * bottom_ratio).round();
    let max_avail_h = (edge as f32 - bottom_margin - 2.0).max(1.0);
    let scale = ((edge as f32 * height_ratio) / ref_h)
        .min(max_avail_h / union_h)
        .min((edge as f32 * 0.96) / union_w);

    let crop_x0 = min_x_all.saturating_sub(2);
    let crop_y0 = min_y_all.saturating_sub(2);
    let (src_w, src_h) = frames[0].dimensions();
    let crop_x1 = (max_x_all + 2).min(src_w - 1);
    let crop_y1 = (ground_y + 2).min(src_h - 1);
    let cw = crop_x1 - crop_x0 + 1;
    let ch = crop_y1 - crop_y0 + 1;

    let rw = ((cw as f32 * scale).round() as u32).clamp(1, edge);
    let rh = ((ch as f32 * scale).round() as u32).clamp(1, edge);

    let sx_ratio = rw as f32 / cw as f32;
    let sy_ratio = rh as f32 / ch as f32;
    let local_cx = (ref_cx - crop_x0 as f32) * sx_ratio;
    let local_ground = (ground_y as f32 - crop_y0 as f32) * sy_ratio;
    let base_dst_x = edge as f32 * 0.5 - local_cx;
    let base_dst_y = edge as f32 - 1.0 - bottom_margin - local_ground;

    frames
        .iter()
        .enumerate()
        .map(|(idx, img)| {
            let u = ((idx as f32 - drift_start) / drift_len) - 0.5;
            let shift_x = -drift_dx * u * sx_ratio;
            let shift_y = -drift_dy * u * sy_ratio;
            let dst_x = (base_dst_x + shift_x)
                .round()
                .clamp(0.0, (edge - rw) as f32) as i64;
            let dst_y = (base_dst_y + shift_y)
                .round()
                .clamp(0.0, (edge - rh) as f32) as i64;
            let cropped = crop_imm(img, crop_x0, crop_y0, cw, ch).to_image();
            let scaled = resize(&cropped, rw, rh, filter);
            let mut canvas = RgbaImage::new(edge, edge);
            overlay(&mut canvas, &scaled, dst_x, dst_y);
            canvas
        })
        .collect()
}

fn decode_raw_frames(path: &Path) -> Result<Vec<(i64, RgbaImage)>> {
    let reader = Reader::open(path)?;
    let mut raw = Vec::new();
    while let Some((time, img)) = reader.next()? {
        raw.push((time / 10_000, img));
        ensure!(raw.len() <= 600, "video length");
    }
    ensure!(raw.len() > 1, "empty video");
    Ok(raw)
}

fn find_best_loop_indices(
    frames: &[(i64, RgbaImage)],
    min_start_ms: i64,
    max_end_ms: i64,
) -> (usize, usize) {
    let n = frames.len();
    let (tw, th) = (64usize, 108usize);
    let thumbs: Vec<Vec<u8>> = frames
        .iter()
        .map(|(_, img)| resize(img, tw as u32, th as u32, FilterType::Triangle).into_raw())
        .collect();
    let diff = |a: usize, b: usize| -> f64 {
        let mut sum = 0u64;
        let mut weight_sum = 0u64;
        for y in 0..th {
            // Upweight upper-middle face region, especially dark eye/mouth pixels on light skin,
            // so open eyes vs smiling eyes never get paired across a loop seam.
            let in_face_y = y >= th * 28 / 100 && y <= th * 50 / 100;
            for x in 0..tw {
                let idx = (y * tw + x) * 4;
                let pa = &thumbs[a][idx..idx + 3];
                let pb = &thumbs[b][idx..idx + 3];
                let in_face = in_face_y && x >= tw * 22 / 100 && x <= tw * 78 / 100;
                let la = (pa[0] as u16 + pa[1] as u16 + pa[2] as u16) / 3;
                let lb = (pb[0] as u16 + pb[1] as u16 + pb[2] as u16) / 3;
                let eye_contrast = in_face && ((la < 120) != (lb < 120));
                let w = if eye_contrast {
                    24u64
                } else if in_face {
                    6u64
                } else {
                    1u64
                };
                let d = (pa[0] as i32 - pb[0] as i32).abs() as u64
                    + (pa[1] as i32 - pb[1] as i32).abs() as u64
                    + (pa[2] as i32 - pb[2] as i32).abs() as u64;
                sum += d * w;
                weight_sum += 3 * w;
            }
        }
        sum as f64 / weight_sum as f64
    };

    let mut best = (f64::MAX, 0usize, n);
    for i in 0..n {
        let ti = frames[i].0;
        if ti < min_start_ms {
            continue;
        }
        for j in (i + 12)..n {
            let tj = frames[j].0;
            if tj > max_end_ms {
                break;
            }
            let dt = tj - ti;
            if !(850..=1350).contains(&dt) {
                continue;
            }
            // Match both pose (i vs j) and motion velocity (i-1 vs j-1, i+1 vs j+1).
            let mut score = diff(i, j);
            if i > 0 && j > 0 {
                score += 0.6 * diff(i - 1, j - 1);
            }
            if i + 1 < n && j + 1 < n {
                score += 0.6 * diff(i + 1, j + 1);
            }
            if score < best.0 {
                best = (score, i, j);
            }
        }
    }
    if best.0 < f64::MAX {
        (best.1, best.2)
    } else {
        (0, n)
    }
}

/// Detect whether the character predominantly faces right (+1) or left (-1) in a frame range
/// by comparing the warm face region horizontal center against the body silhouette center.
fn detect_facing_sign(frames: &[(i64, RgbaImage)], start: usize, end: usize) -> f32 {
    let mut sum = 0.0f64;
    let mut cnt = 0usize;
    for (_, img) in &frames[start..end.min(frames.len())] {
        let (w, h) = img.dimensions();
        let (mut bx, mut bc) = (0.0f64, 0.0f64);
        let (mut fx, mut fc) = (0.0f64, 0.0f64);
        for y in (h / 6)..(h * 5 / 6) {
            for x in 0..w {
                let [r, g, b, _] = img.get_pixel(x, y).0;
                let mn = r.min(g).min(b);
                let mx = r.max(g).max(b);
                if mn < 215 {
                    bx += x as f64;
                    bc += 1.0;
                }
                if y < h * 54 / 100
                    && r >= 215
                    && g >= 190
                    && b >= 170
                    && (r as i32 - b as i32) >= 12
                    && mx < 252
                {
                    fx += x as f64;
                    fc += 1.0;
                }
            }
        }
        if bc > 80.0 && fc > 40.0 {
            sum += (fx / fc) - (bx / bc);
            cnt += 1;
        }
    }
    if cnt > 0 && (sum / cnt as f64) < -8.0 {
        -1.0
    } else {
        1.0
    }
}

fn build_walk_clip_from_range(
    raw: &[(i64, RgbaImage)],
    start_idx: usize,
    end_idx: usize,
    blend_frames: usize,
    edge: u32,
) -> Result<Clip> {
    let n = raw.len();
    let start_idx = start_idx.min(n.saturating_sub(2));
    let end_idx = end_idx.clamp(start_idx + 2, n);
    let len = end_idx - start_idx;
    let k = if len >= 12 {
        blend_frames.min(len / 4)
    } else {
        0
    };

    // Include up to `k` lead-in frames before `start_idx` and `end_idx` itself (when available)
    // so we can measure cycle drift accurately and crossfade the seam seamlessly.
    let lead_start = start_idx.saturating_sub(k);
    let fetch_end = (end_idx + 1).min(n);
    let max_work = (edge * 2).max(420);
    let mut matted = Vec::with_capacity(fetch_end - lead_start);
    for (_, src) in &raw[lead_start..fetch_end] {
        let mut img = if src.width() > max_work || src.height() > max_work {
            let s = max_work as f32 / src.width().max(src.height()) as f32;
            let nw = (src.width() as f32 * s).round().max(1.0) as u32;
            let nh = (src.height() as f32 * s).round().max(1.0) as u32;
            resize(src, nw, nh, FilterType::Triangle)
        } else {
            src.clone()
        };
        matte_custom_video_frame(&mut img);
        matted.push(img);
    }

    let offset = start_idx - lead_start;
    let drift_range = if end_idx < n {
        Some((offset, offset + len))
    } else {
        None
    };
    let fitted = fit_body_sequence(
        &matted,
        drift_range,
        edge,
        FULL_BODY_HEIGHT_RATIO,
        FULL_BODY_BOTTOM_RATIO,
        FilterType::Lanczos3,
    );
    let mut cycle: Vec<RgbaImage> = fitted[offset..offset + len].to_vec();

    if k > 0 && offset >= k {
        for i in 0..k {
            let t = (i + 1) as f32 / (k + 1) as f32;
            let dst = len - k + i;
            let lead = &fitted[offset - k + i];
            cycle[dst] = blend_rgba_premul(&cycle[dst], lead, t);
        }
    }

    let span = (raw[end_idx - 1].0 - raw[start_idx].0).max(1) as u64;
    let ms = (span / (len - 1).max(1) as u64).clamp(16, 120);
    let frames = cycle.into_iter().map(Frame::pack).collect();
    Ok(Clip { frames, ms })
}

fn range_ms_to_indices(raw: &[(i64, RgbaImage)], start_ms: i64, end_ms: i64) -> (usize, usize) {
    let start = raw
        .iter()
        .position(|(t, _)| *t >= start_ms)
        .unwrap_or(0);
    let end = raw
        .iter()
        .position(|(t, _)| *t >= end_ms)
        .unwrap_or(raw.len());
    (start, end.max((start + 2).min(raw.len())))
}

fn decode_single_walk_file(path: &Path, edge: u32, blend_frames: usize) -> Result<Clip> {
    let raw = decode_raw_frames(path)?;
    let total_ms = raw.last().unwrap().0 - raw.first().unwrap().0;
    let (start, end) = if total_ms > 2200 {
        find_best_loop_indices(&raw, raw[0].0, raw.last().unwrap().0)
    } else {
        (0, raw.len())
    };
    build_walk_clip_from_range(&raw, start, end, blend_frames, edge)
}

/// Load custom walking video(s) from `%LOCALAPPDATA%\Muse-Desktop\custom\`:
/// - `walk-right.mp4` and/or `walk-left.mp4` (separate directional loops), or
/// - `walk.mp4` (optionally paired with `walk.json` for explicit trim/facing/blend settings).
pub fn load_custom_walk_from_dir(dir: &Path, edge: u32) -> Option<WalkClips> {
    let right_path = dir.join("walk-right.mp4");
    let left_path = dir.join("walk-left.mp4");
    if right_path.exists() || left_path.exists() {
        let right = if right_path.exists() {
            decode_single_walk_file(&right_path, edge, 0).ok()
        } else {
            None
        };
        let left = if left_path.exists() {
            decode_single_walk_file(&left_path, edge, 0).ok()
        } else {
            None
        };
        let clips = WalkClips { right, left };
        return (!clips.is_empty()).then_some(clips);
    }

    let walk_path = dir.join("walk.mp4");
    if !walk_path.exists() {
        return None;
    }
    let raw = decode_raw_frames(&walk_path).ok()?;

    let cfg: Option<serde_json::Value> = std::fs::read_to_string(dir.join("walk.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());
    let blend_frames = cfg
        .as_ref()
        .and_then(|v| v["blend_frames"].as_u64())
        .unwrap_or(0) as usize;

    if let Some(cfg) = &cfg {
        let parse_range = |key: &str| -> Option<(i64, i64)> {
            let arr = cfg.get(key)?.as_array()?;
            if arr.len() == 2 {
                Some((arr[0].as_i64()?, arr[1].as_i64()?))
            } else {
                None
            }
        };
        let r_range = parse_range("right_ms");
        let l_range = parse_range("left_ms");
        if r_range.is_some() || l_range.is_some() {
            let right = r_range.and_then(|(s, e)| {
                let (si, ei) = range_ms_to_indices(&raw, s, e);
                build_walk_clip_from_range(&raw, si, ei, blend_frames, edge).ok()
            });
            let left = l_range.and_then(|(s, e)| {
                let (si, ei) = range_ms_to_indices(&raw, s, e);
                build_walk_clip_from_range(&raw, si, ei, blend_frames, edge).ok()
            });
            let clips = WalkClips { right, left };
            return (!clips.is_empty()).then_some(clips);
        }
        if let Some((s, e)) = parse_range("range_ms") {
            let (si, ei) = range_ms_to_indices(&raw, s, e);
            let clip = build_walk_clip_from_range(&raw, si, ei, blend_frames, edge).ok()?;
            let faces_left = cfg["facing"].as_str() == Some("left");
            return Some(if faces_left {
                WalkClips {
                    right: None,
                    left: Some(clip),
                }
            } else {
                WalkClips {
                    right: Some(clip),
                    left: None,
                }
            });
        }
    }

    // Automatic mode when no walk.json range is specified:
    // If the video is longer than a single walk cycle, find the cleanest ~1s cycle in the
    // strongly angled opening half (or whole video if uniformly angled).
    let t0 = raw.first()?.0;
    let t_end = raw.last()?.0;
    let total_ms = t_end - t0;
    let (start, end) = if total_ms > 2200 {
        let half_end = t0 + (total_ms / 2).max(1950);
        let (s1, e1) = find_best_loop_indices(&raw, t0 + 680, half_end);
        if e1 > s1 + 10 {
            (s1, e1)
        } else {
            find_best_loop_indices(&raw, t0, t_end)
        }
    } else {
        (0, raw.len())
    };
    let clip = build_walk_clip_from_range(&raw, start, end, blend_frames, edge).ok()?;
    let facing = cfg
        .as_ref()
        .and_then(|v| v["facing"].as_str())
        .map(|s| if s == "left" { -1.0 } else { 1.0 })
        .unwrap_or_else(|| detect_facing_sign(&raw, start, end));
    Some(if facing < 0.0 {
        WalkClips {
            right: None,
            left: Some(clip),
        }
    } else {
        WalkClips {
            right: Some(clip),
            left: None,
        }
    })
}

pub fn load_custom_walk(edge: u32) -> Option<WalkClips> {
    let dir = account::directory().ok()?.join("custom");
    load_custom_walk_from_dir(&dir, edge)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_clip() -> Clip {
        Clip {
            frames: vec![Frame::pack(RgbaImage::new(4, 4))],
            ms: 41,
        }
    }

    #[test]
    fn walk_clips_resolve_direction_and_flip() {
        let right_only = WalkClips {
            right: Some(dummy_clip()),
            left: None,
        };
        assert_eq!(right_only.for_dir(1.0).map(|(_, flip)| flip), Some(false));
        assert_eq!(right_only.for_dir(-1.0).map(|(_, flip)| flip), Some(true));

        let left_only = WalkClips {
            right: None,
            left: Some(dummy_clip()),
        };
        assert_eq!(left_only.for_dir(1.0).map(|(_, flip)| flip), Some(true));
        assert_eq!(left_only.for_dir(-1.0).map(|(_, flip)| flip), Some(false));

        let both = WalkClips {
            right: Some(dummy_clip()),
            left: Some(dummy_clip()),
        };
        assert_eq!(both.for_dir(1.0).map(|(_, flip)| flip), Some(false));
        assert_eq!(both.for_dir(-1.0).map(|(_, flip)| flip), Some(false));
    }

    #[test]
    fn matte_light_walk_removes_soft_shadow_and_leg_gap() {
        let mut img = RgbaImage::from_pixel(32, 32, image::Rgba([254, 254, 255, 255]));
        // Draw purple character body + two legs leaving a white gap at the bottom center.
        for y in 6..20 {
            for x in 8..24 {
                img.put_pixel(x, y, image::Rgba([95, 45, 130, 255]));
            }
        }
        for y in 20..28 {
            for x in 9..14 {
                img.put_pixel(x, y, image::Rgba([95, 45, 130, 255]));
            }
            for x in 18..23 {
                img.put_pixel(x, y, image::Rgba([95, 45, 130, 255]));
            }
        }
        // Soft and darker contact floor shadows below legs that would otherwise leave a line.
        for x in 8..24 {
            img.put_pixel(x, 28, image::Rgba([168, 150, 184, 255]));
            img.put_pixel(x, 29, image::Rgba([206, 200, 212, 255]));
        }

        matte_light_bg_ex(&mut img, true);

        // Background corner, floor shadows, and enclosed leg gap are all transparent.
        assert_eq!(img.get_pixel(0, 0).0[3], 0);
        assert_eq!(img.get_pixel(16, 28).0[3], 0);
        assert_eq!(img.get_pixel(16, 29).0[3], 0);
        assert_eq!(img.get_pixel(16, 24).0[3], 0);
        // Solid character interior remains opaque.
        assert_eq!(img.get_pixel(16, 12).0[3], 255);
        assert_eq!(img.get_pixel(11, 24).0[3], 255);
    }

    #[test]
    fn detect_blink_peak_finds_face_only_change() {
        // Build a synthetic 80x80 avatar with purple fur, bright yellow-green stem on top,
        // and cream face inside so green stem highlights are guaranteed to be ignored.
        let mut base = RgbaImage::from_pixel(80, 80, image::Rgba([95, 45, 130, 255]));
        for y in 12..24 {
            for x in 20..60 {
                base.put_pixel(x, y, image::Rgba([202, 222, 138, 255]));
            }
        }
        for y in 26..48 {
            for x in 24..56 {
                base.put_pixel(x, y, image::Rgba([248, 228, 206, 255]));
            }
        }
        let fb = face_bounds(&base).expect("face bounds detected");
        assert!(fb.1 >= 26, "green stem must not be included in face_bounds");

        let mut frames = vec![base.clone(); 80];
        // Frame 13 (~540ms at 42ms/frame) has closed eyes inside the face band only.
        for y in 34..39 {
            for x in 30..50 {
                frames[13].put_pixel(x, y, image::Rgba([40, 30, 30, 255]));
            }
        }
        // Frame 17 has lower body movement (e.g. leg lift) and must be skipped.
        for y in 54..76 {
            for x in 20..60 {
                frames[17].put_pixel(x, y, image::Rgba([40, 30, 30, 255]));
            }
        }
        assert_eq!(detect_blink_peak(&frames, 42), Some(13));
        let pure = build_pure_blink_frames(&frames, 13);
        assert_eq!(pure.len(), 3);
        let mut unpacked = RgbaImage::new(80, 80);
        pure.last().unwrap().unpack_into(&mut unpacked).unwrap();
        // Green stem, purple fur, and lower body remain identical to frame 0.
        assert_eq!(unpacked.get_pixel(40, 18), frames[0].get_pixel(40, 18));
        assert_eq!(unpacked.get_pixel(40, 68), frames[0].get_pixel(40, 68));
        // Eye band inside the face adopts the closed-eye pixels from frame 13.
        assert_eq!(unpacked.get_pixel(40, 36), frames[13].get_pixel(40, 36));
    }
}
