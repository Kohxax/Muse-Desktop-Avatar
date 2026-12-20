use crate::{avatar, client::Client, wire::Frame};
use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::mpsc::{Receiver, Sender},
    thread,
    time::{Duration, Instant},
};

pub enum Event {
    Online(bool),
    Reply(String),
    Working,
    Sent(bool),
}

fn message(event: &Value, seen: &mut VecDeque<String>) -> Option<Event> {
    if event["type"] != "event" {
        return None;
    }
    let p = &event["payload"];
    if p["role"] == "user" {
        return None;
    }
    match event["event"].as_str()? {
        "delta.message_start" => return Some(Event::Working),
        "delta.message_done" | "message.assistant" => {}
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
    if id.is_empty() || seen.iter().any(|v| v == id) {
        return None;
    }
    let t = &p["transcript"];
    let mut text = p["display_text"].as_str().or(t.as_str()).map(String::from);
    if text.is_none() {
        if let Some(rows) = t["messages"].as_array().or(t.as_array()) {
            if let Some(row) = rows.iter().find(|r| {
                r["role"] == "assistant"
                    && r["id"]
                        .as_str()
                        .is_some_and(|s| s.trim_start_matches("assistant-msg-") == id)
            }) {
                text = Some(
                    row["content"]
                        .as_array()?
                        .iter()
                        .filter(|b| b["type"] == "text")
                        .filter_map(|b| b["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("\n"),
                );
            }
        }
    }
    let text = text.as_deref().or(p["content"].as_str())?.trim();
    if text.is_empty() {
        return None;
    }
    if seen.len() == 256 {
        seen.pop_front();
    }
    seen.push_back(id.to_string());
    Some(Event::Reply(text.replace('\0', "")))
}

fn listen(
    c: &mut Client,
    tx: &Sender<Event>,
    input: &Receiver<String>,
    seen: &mut VecDeque<String>,
) -> Result<()> {
    let first = c.subscribe()?;
    let stream = first.id;
    let mut next = Some(first);
    let mut buf = Vec::new();
    let mut pending = None;
    let mut heartbeat = Instant::now();
    let start = Instant::now();
    tx.send(Event::Online(true))?;
    loop {
        if pending.is_none() {
            if let Ok(text) = input.try_recv() {
                let body = json!({"message":text,"device_id":c.node,"output_modality":"text"});
                pending = Some((
                    c.send("/chat/stream", Some(serde_json::to_vec(&body)?))?,
                    Instant::now(),
                ));
            }
        }
        if heartbeat.elapsed().as_secs() >= 20 {
            c.ping()?;
            heartbeat = Instant::now();
        }
        if pending.is_some_and(|(_, time)| time.elapsed().as_secs() > 60) {
            bail!("送信タイムアウト")
        }
        if start.elapsed().as_secs() > 3600 && pending.is_none() {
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
        if id != stream {
            if pending.is_some_and(|(k, _)| id == k) {
                let ok = response.is_some_and(|r| (200..300).contains(&r.status));
                tx.send(Event::Sent(ok))?;
                pending = None;
            }
            continue;
        }
        let (data, end) = if let Some(r) = response {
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
                if let Ok(v) = serde_json::from_slice::<Value>(&buf) {
                    if let Some(ev) = message(&v, seen) {
                        tx.send(ev)?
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

pub fn run(tx: Sender<Event>, input: Receiver<String>) {
    let mut seen = VecDeque::new();
    let mut delay = 2;
    loop {
        let started = Instant::now();
        let result = Client::open().and_then(|mut c| {
            if let Err(e) = avatar::sync(&mut c) {
                eprintln!("アバター同期失敗: {e}");
            }
            listen(&mut c, &tx, &input, &mut seen)
        });
        if tx.send(Event::Online(false)).is_err() {
            break;
        }
        if result.is_err() {
            if started.elapsed().as_secs() > 60 {
                delay = 2
            }
            thread::sleep(Duration::from_secs(delay));
            delay = (delay * 2).min(60);
        }
    }
}
