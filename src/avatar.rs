use crate::{account, client::Client};
use anyhow::{Context, Result, ensure};
use image::RgbaImage;
use serde_json::Value;
use std::{fs, path::PathBuf};

pub const CALL_IDLE: usize = 0;
pub const WAKING: usize = 1;
pub const MAKING: usize = 2;
pub const WORKING: usize = 3;
pub const IDLE: usize = 4;
pub const CELEBRATE: usize = 5;

pub const MOTIONS: [&str; 6] = [
    "call_idle",
    "waking",
    "making_something",
    "working",
    "idle",
    "milestone_level_up",
];

pub fn sync(c: &mut Client) -> Result<PathBuf> {
    let data: Value = serde_json::from_slice(&c.get("/api/gadget/identity")?)?;
    let avatar = &data["result"]["avatar"];
    let root = account::directory()?.join("avatars");
    let dir = root.join(
        data["result"]["updated_ms"]
            .as_u64()
            .context("avatar revision")?
            .to_string(),
    );
    fs::create_dir_all(&dir)?;
    for name in std::iter::once("image").chain(MOTIONS) {
        let still = name == "image";
        let variants = if still {
            &avatar["image"]
        } else if name == "call_idle" {
            &avatar["call_idle_videos"]
        } else {
            &avatar["video_variants"][name]
        };
        for color in ["light", "dark"] {
            let Some(url) = variants[color].as_str() else {
                continue;
            };
            if !url.starts_with("/api/gadget/identity/avatar?") {
                continue;
            }
            let file = dir.join(format!(
                "{name}-{color}.{}",
                if still { "webp" } else { "mp4" }
            ));
            if file.exists() {
                continue;
            }
            let url = if still {
                format!("{url}&size=512&format=webp")
            } else {
                url.to_string()
            };
            let bytes = c.get(&url)?;
            if still {
                image::load_from_memory(&bytes)?;
            } else {
                ensure!(bytes.get(4..8) == Some(b"ftyp"), "video format");
            }
            fs::write(&file, bytes)?;
        }
        if still {
            let mut light = image::open(dir.join("image-light.webp"))?.to_rgba8();
            let dark = image::open(dir.join("image-dark.webp"))?.to_rgba8();
            matte(&mut light, &dark)?;
            light.save(dir.join("still.png"))?;
            fs::write(
                root.join("current"),
                dir.file_name().unwrap().as_encoded_bytes(),
            )?;
        }
    }
    Ok(dir)
}

pub fn current() -> Result<PathBuf> {
    let root = account::directory()?.join("avatars");
    let revision = fs::read_to_string(root.join("current"))?.parse::<u64>()?;
    Ok(root.join(revision.to_string()))
}

// The same foreground composited on white and black gives alpha = 1 - (white - black).
pub fn matte(light: &mut RgbaImage, dark: &RgbaImage) -> Result<()> {
    ensure!(
        light.dimensions() == dark.dimensions(),
        "avatar size mismatch"
    );
    for (l, d) in light.pixels_mut().zip(dark.pixels()) {
        let diff = (0..3).map(|i| l[i] as i32 - d[i] as i32).sum::<i32>() / 3;
        let a = (255 - diff).clamp(0, 255);
        if a < 12 {
            l.0 = [0; 4];
            continue;
        }
        for i in 0..3 {
            l[i] = ((d[i] as i32 * 255 + a / 2) / a).min(255) as u8;
        }
        l[3] = if a > 248 { 255 } else { a as u8 };
    }
    Ok(())
}
