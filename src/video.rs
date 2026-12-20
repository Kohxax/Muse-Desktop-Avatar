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

fn flood_bg_distance(w: usize, h: usize, is_bg: impl Fn(usize, usize) -> bool) -> Vec<u8> {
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

// Flood-fill pure white background from the image edges and soften/defringe the 2px rim.
fn matte_light_bg(img: &mut RgbaImage) {
    let w = img.width() as usize;
    let h = img.height() as usize;
    let dist = flood_bg_distance(w, h, |x, y| {
        let [r, g, b, _] = img.get_pixel(x as u32, y as u32).0;
        r.min(g).min(b) >= 238
    });
    for y in 0..h {
        for x in 0..w {
            let d = dist[y * w + x];
            let p = img.get_pixel_mut(x as u32, y as u32);
            if d == 0 {
                p.0 = [0, 0, 0, 0];
            } else if d <= 2 {
                let ink = 255 - p.0[0].min(p.0[1]).min(p.0[2]) as i32;
                let ramp = if d == 1 { 72 } else { 44 };
                let a = ((ink - 8) * 255 / ramp).clamp(0, 255);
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

fn fit_full_body(img: &RgbaImage, bounds: (u32, u32, u32, u32), edge: u32, filter: FilterType) -> RgbaImage {
    let (bx, by, bw, bh) = bounds;
    let scale = ((edge as f32 * FULL_BODY_HEIGHT_RATIO) / bh as f32)
        .min((edge as f32 * 0.96) / bw as f32);
    let rw = ((bw as f32 * scale).round() as u32).clamp(1, edge);
    let rh = ((bh as f32 * scale).round() as u32).clamp(1, edge);
    let dst_x = (edge - rw) / 2;
    let bottom_margin = (edge as f32 * FULL_BODY_BOTTOM_RATIO).round() as u32;
    let dst_y = edge.saturating_sub(rh + bottom_margin);
    let cropped = crop_imm(img, bx, by, bw, bh).to_image();
    let scaled = resize(&cropped, rw, rh, filter);
    let mut canvas = RgbaImage::new(edge, edge);
    overlay(&mut canvas, &scaled, dst_x as i64, dst_y as i64);
    canvas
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
/// Automatically removes solid white or black backgrounds and aligns full-body height & feet.
pub fn load_custom_still(name: &str, edge: u32) -> Option<RgbaImage> {
    let dir = account::directory().ok()?.join("custom");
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
    Some(fit_full_body(&img, bounds, edge, FilterType::Lanczos3))
}
