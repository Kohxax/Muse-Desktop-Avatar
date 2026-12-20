use crate::{avatar, client::Client, wire::Frame};
use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    sync::mpsc::Sender,
    thread,
    time::{Duration, Instant},
};

pub enum Event {
    Synced(bool),
    Working,
    Reply,
}

fn message(session: &str, event: &Value, seen: &mut VecDeque<(String, String)>) -> Option<Event> {
    if event["type"] != "event" {
        return None;
    }
    let p = &event["payload"];
    if p["role"] == "user" {
        return None;
    }
    match event["event"].as_str()? {
        "delta.message_start" | "delta.text_append" | "delta.tool_start" | "delta.thinking" => {
            return Some(Event::Working);
        }
        "delta.message_done" | "message.assistant" => {}
        ev if ev.starts_with("delta.") => return Some(Event::Working),
        _ => return None,
    }
    if p["display_text_ready"] == false {
        return None;
    }
    let id = p["message_id"]
        .as_str()
        .or(event["message_id"].as_str())
        .or(p["id"].as_str())?
        .trim_start_matches("assistant-msg-");
    if id.is_empty() || seen.iter().any(|(s, v)| s == session && v == id) {
        return None;
    }
    if seen.len() == 256 {
        seen.pop_front();
    }
    seen.push_back((session.into(), id.into()));
    Some(Event::Reply)
}

fn listen(
    c: &mut Client,
    tx: &Sender<Event>,
    seen: &mut VecDeque<(String, String)>,
) -> Result<()> {
    let first = c.subscribe()?;
    let stream = first.id;
    let mut next = Some(first);
    let mut streams = HashMap::from([(stream, (String::new(), Vec::new()))]);
    let path = crate::account::directory()?.join("sessions.txt");
    if let Ok(list) = std::fs::read_to_string(path) {
        for session in list.trim_start_matches('\u{feff}').lines().map(str::trim) {
            if session.is_empty() || streams.values().any(|(s, _)| s == session) {
                continue;
            }
            let body = serde_json::to_vec(&json!({"session_id": session}))?;
            let id = c.send("/chat/subscribe", Some(body))?;
            streams.insert(id, (session.into(), Vec::new()));
        }
    }
    let mut heartbeat = Instant::now();
    let start = Instant::now();
    loop {
        if heartbeat.elapsed().as_secs() >= 20 {
            c.ping()?;
            heartbeat = Instant::now();
        }
        if start.elapsed().as_secs() > 3600 {
            return Ok(());
        }
        let frame = if let Some(f) = next.take() {
            f
        } else if let Some(f) = c.poll()? {
            f
        } else {
            continue;
        };
        let Frame {
            id,
            response,
            chunk,
            ..
        } = frame;
        let Some((session, buf)) = streams.get_mut(&id) else {
            continue;
        };
        let (data, end) = if let Some(r) = response {
            if id != stream && !(200..300).contains(&r.status) {
                eprintln!("サイドチャットの購読失敗: HTTP {}", r.status);
                streams.remove(&id);
                continue;
            }
            (r.body, r.end)
        } else if let Some(part) = chunk {
            (part.body, part.end)
        } else {
            bail!("購読が中断されました")
        };
        for part in data.split_inclusive(|b| *b == b'\n') {
            ensure!(buf.len() + part.len() <= 262144, "イベントサイズ超過");
            buf.extend_from_slice(part);
            if part.ends_with(b"\n") || end {
                if let Ok(v) = serde_json::from_slice::<Value>(buf) {
                    if let Some(ev) = message(session, &v, seen) {
                        tx.send(ev)?;
                    }
                }
                buf.clear();
            }
        }
        if end {
            bail!("購読終了")
        }
    }
}

pub fn run(tx: Sender<Event>) {
    let mut seen = VecDeque::new();
    let mut delay = 2;
    loop {
        let started = Instant::now();
        let result = Client::open().and_then(|mut c| {
            if avatar::sync(&mut c).is_ok() {
                let _ = tx.send(Event::Synced(false));
            }
            listen(&mut c, &tx, &mut seen)
        });
        if result.is_err() {
            if started.elapsed().as_secs() > 60 {
                delay = 2;
            }
            thread::sleep(Duration::from_secs(delay));
            delay = (delay * 2).min(60);
        }
    }
}
