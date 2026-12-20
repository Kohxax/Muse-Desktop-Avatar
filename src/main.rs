#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod account;
mod avatar;
mod bluetooth;
mod chat;
mod client;
mod dodge;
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
            c.subscribe()?;
            println!("Muse VM / avatar / subscription OK");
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
