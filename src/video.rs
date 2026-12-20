use crate::avatar::matte;
use anyhow::{Context, Result, ensure};
use image::{
    RgbaImage,
    imageops::{FilterType, resize},
};
use std::path::Path;
use windows::{Win32::Media::MediaFoundation::*, core::HSTRING};

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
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
    pub frames: Vec<RgbaImage>,
    pub ms: u64,
}

pub fn decode(dir: &Path, name: &str, edge: u32) -> Result<Clip> {
    let light = Reader::open(&dir.join(format!("{name}-light.mp4")))?;
    let dark = Reader::open(&dir.join(format!("{name}-dark.mp4")))?;
    let mut frames = Vec::new();
    let mut last = 0;
    while let Some((time, mut l)) = light.next()? {
        let (other, d) = dark.next()?.context("missing dark frame")?;
        ensure!((other - time).abs() < 150000, "video sync");
        matte(&mut l, &d)?;
        frames.push(resize(&l, edge, edge, FilterType::Triangle));
        last = time;
        ensure!(frames.len() <= 600, "video length");
    }
    ensure!(frames.len() > 1, "empty video");
    let ms = (last as u64 / 10000 / (frames.len() - 1) as u64).clamp(10, 160);
    Ok(Clip { frames, ms })
}
