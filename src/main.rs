#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod account;
mod audio;
mod avatar;
mod bluetooth;
mod chat;
mod client;
mod control;
mod dodge;
mod journal;
mod render;
mod ui;
mod video;
mod wire;

use anyhow::Result;
use std::process::ExitCode;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
use windows_sys::{Win32::UI::WindowsAndMessaging::*, core::w};

fn run() -> Result<()> {
    match std::env::args().nth(1).as_deref() {
        None => ui::run(),
        Some("--import-wsl") => account::import(),
        Some("--check") => {
            let mut c = client::Client::open()?;
            let _ = avatar::sync(&mut c)?;
            let _ = c.subscribe()?;
            let cid = c.open_control()?;
            let reg_id = uuid::Uuid::new_v4().to_string();
            let reg = control::register_message(&c.node, &reg_id);
            c.send_chunk(cid, 6, control::encode_message(&reg), false)?;
            let mut dec = control::Decoder::new();
            let mut registered = false;
            for _ in 0..16 {
                let Some(frame) = c.poll()? else { break };
                if frame.id != cid {
                    continue;
                }
                let data = if let Some(r) = frame.response {
                    anyhow::ensure!((200..300).contains(&r.status), "control HTTP {}", r.status);
                    r.body
                } else if let Some(ch) = frame.chunk {
                    ch.body
                } else {
                    anyhow::bail!("control reset");
                };
                for msg in dec.feed(&data)? {
                    if msg.get("id").and_then(|v| v.as_str()) == Some(reg_id.as_str()) {
                        anyhow::ensure!(
                            msg.get("error").is_none() && msg.get("ok") != Some(&serde_json::Value::Bool(false)),
                            "link.register rejected: {msg}"
                        );
                        registered = true;
                        break;
                    }
                }
                if registered {
                    break;
                }
            }
            anyhow::ensure!(registered, "link.register ACK timeout");
            println!("Muse VM / avatar / subscription / link.register OK");
            Ok(())
        }
        Some("--discover") => {
            unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
            let result = bluetooth::prepare().and_then(|device| bluetooth::advertise(&device));
            unsafe { RoUninitialize() };
            result.map_err(|e| anyhow::anyhow!("{e}"))
        }
        _ => anyhow::bail!("使い方: muse-desktop [--discover | --import-wsl | --check]"),
    }
}
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e:#}");
            if std::env::args().len() == 1 {
                let msg: Vec<_> = format!("Muse Desktop を起動できませんでした。\n{e}")
                    .encode_utf16()
                    .chain(Some(0))
                    .collect();
                unsafe {
                    MessageBoxW(
                        std::ptr::null_mut(),
                        msg.as_ptr(),
                        w!("Muse Desktop"),
                        MB_ICONERROR,
                    );
                }
            }
            ExitCode::FAILURE
        }
    }
}
