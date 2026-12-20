use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{fs, path::PathBuf, process::Command, time::Duration};
use windows::Win32::{
    Foundation::{HLOCAL, LocalFree},
    Security::Cryptography::*,
};

pub fn directory() -> Result<PathBuf> {
    let path = PathBuf::from(std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA")?)
        .join("Muse-Desktop");
    fs::create_dir_all(&path)?;
    Ok(path)
}

fn dpapi(input: &[u8], protect: bool) -> Result<Vec<u8>> {
    let src = CRYPT_INTEGER_BLOB {
        cbData: input.len().try_into()?,
        pbData: input.as_ptr().cast_mut(),
    };
    let mut out = CRYPT_INTEGER_BLOB::default();
    // Both DPAPI functions allocate the returned blob with LocalAlloc.
    unsafe {
        if protect {
            CryptProtectData(
                &src,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )?
        } else {
            CryptUnprotectData(
                &src,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )?
        }
        let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        std::ptr::write_bytes(out.pbData, 0, out.cbData as usize);
        let _ = LocalFree(HLOCAL(out.pbData.cast()));
        Ok(bytes)
    }
}

fn save(data: &Value) -> Result<()> {
    let path = directory()?.join("account.dpapi");
    let temp = path.with_extension("tmp");
    let bytes = serde_json::to_vec(data)?;
    let sealed = dpapi(&bytes, true)?;
    ensure!(dpapi(&sealed, false)? == bytes, "DPAPI verification");
    fs::write(&temp, sealed)?;
    fs::rename(temp, path)?;
    Ok(())
}

pub fn import() -> Result<()> {
    ensure!(!directory()?.join("account.dpapi").exists(), "登録済みです");
    let read = |file: &str| -> Result<Value> {
        let output = Command::new("wsl.exe")
            .args([
                "-d",
                "Ubuntu",
                "--exec",
                "sh",
                "-c",
                &format!("cat ~/.local/state/muse-desktop/{file}.json"),
            ])
            .output()?;
        ensure!(
            output.status.success(),
            "Ubuntu の登録ファイルを読み取れません"
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    };
    let p = read("pairing")?;
    let mac = read("identity")?["mac"]
        .as_str()
        .context("identity")?
        .replace(':', "");
    ensure!(
        mac.len() == 12 && mac.is_ascii() && p["node_id"] == format!("gadget-{}", &mac[6..]),
        "登録 ID が一致しません"
    );
    ensure!(
        p["token_type"] == "device"
            && !field(&p, "access_token")?.is_empty()
            && !field(&p, "refresh_token")?.is_empty(),
        "登録が未完了です"
    );
    save(
        &json!({"node_id":p["node_id"],"access_token":p["access_token"],"refresh_token":p["refresh_token"],"preferred_vm_id":p["preferred_vm_id"]}),
    )
}
fn field<'a>(v: &'a Value, key: &'static str) -> Result<&'a str> {
    v[key].as_str().context(key)
}

pub fn vm() -> Result<(String, String, String)> {
    let mut p: Value = serde_json::from_slice(&dpapi(
        &fs::read(directory()?.join("account.dpapi")).context("登録情報がありません")?,
        false,
    )?)?;
    let api = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout(Duration::from_secs(20))
        .build();
    let fetch = |token: &str| {
        api.get("https://api.muse.ai/fetch_vms")
            .set("Authorization", &format!("Bearer {token}"))
            .set("X-API-Version", "1.0.0")
            .call()
    };
    let response = match fetch(field(&p, "access_token")?) {
        Err(ureq::Error::Status(401, _)) => {
            let token = field(&p, "refresh_token")?.rsplit(':').next().unwrap();
            let data: Value = api
                .post("https://api.muse.ai/device_token/refresh")
                .set("Authorization", &format!("Bearer hatch_refresh:{token}"))
                .send_json(json!({"device_id":p["node_id"]}))?
                .into_json()?;
            let data = data.get("payload").unwrap_or(&data);
            for key in ["access_token", "refresh_token"] {
                ensure!(!field(data, key)?.is_empty(), "トークン更新に失敗しました");
                p[key] = data[key].clone();
            }
            save(&p)?;
            fetch(field(&p, "access_token")?)?
        }
        other => other?,
    };
    let data: Value = response.into_json()?;
    let list = data["vm_list"].as_array().context("vm_list")?;
    let mut selected = None;
    let mut best = 0;
    for vm in list {
        let Some(token) = vm["vm_auth_token"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(id) = vm["vm_id"].as_str().filter(|s| !s.is_empty()).or_else(|| {
            vm["vm_ws_url"]
                .as_str()
                .or(vm["vm_url"].as_str())?
                .split_once("://")?
                .1
                .split_once('.')
                .map(|x| x.0)
        }) else {
            continue;
        };
        let score = if p["preferred_vm_id"] == id {
            3
        } else if vm["default"] == true {
            2
        } else {
            1
        };
        if score > best {
            best = score;
            selected = Some((id.to_owned(), token.to_owned()))
        }
    }
    let Some(result) = selected else {
        bail!("Muse VM が見つかりません")
    };
    Ok((result.0, result.1, field(&p, "node_id")?.to_owned()))
}
