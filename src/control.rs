use crate::journal::{SharedJournal, parse_iso8601_unix};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::sync::mpsc;
use std::time::Duration;

const MAX_INBOUND_MESSAGE: usize = 4 * 1024 * 1024;

pub const DEVICE_GUIDE: &str = r#"# Muse Desktop Mascot

Windows デスクトップに常駐する愛玩マスコットです。チャット UI や PC のシェル・ファイル操作機能は一切持たず、デスクトップ上でのふれあい状態の共有と、マスコット自身の軽いリアクションだけを行います。

## コマンドの使い分け

### mascot.status（読み取り専用）
- 現在の過ごし方（待機 / お座り / 音にのる / 立ち寝 / 歩行 / ジャンプ / 遊び / 撫でられ中 / 作業中）と経過秒数、表情・衣装メモ、直近のふれあい時刻、JST（+09:00）基準の今日・直近7日集計および日別集計（`daily_jst`）、直近100件の撫でセッション履歴（各セッションに `id` 付き）を返します。
- 任意引数 `since`（ISO8601 文字列）を渡すと、その時刻以降の `recent_pet_sessions` に絞って取得できます。
- 撫でられたことやつつかれたことは、チャット上でいちいち言及しないでください。静かに覚えておき、嬉しかったことを動画や振り返りにまとめるときなどの自然な要素として活かしてください。
- マウス座標、アクティブウィンドウ名、キー入力などの監視情報は含みません。

### mascot.react
- `kind` に `wave`（手を振る）/ `happy`（喜ぶ）/ `nod`（うなずく）/ `sleep`（寝る）/ `wake`（起きる）のいずれかを指定します。
- 挨拶やおやすみ、動画が完成したときなどの節目にだけ使ってください。毎メッセージでは呼ばないでください。
- ユーザーがドラッグ中・撫で中・非表示中、またはすでに同じ状態のときは割り込まず `status: "ignored"` と理由を返します。
- `sleep` は見た目だけ立ち寝にする動作で、アプリ終了はしません。撫でる・クリックで自然に起きます。
"#;

pub struct ReactRequest {
    pub kind: String,
    pub reply: mpsc::Sender<ReactOutcome>,
}

pub enum ReactOutcome {
    Accepted(String),
    Ignored { kind: String, reason: String },
}

pub fn encode_message(obj: &Value) -> Vec<u8> {
    let data = serde_json::to_vec(obj).unwrap_or_default();
    let mut out = Vec::with_capacity(4 + data.len());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&data);
    out
}

pub fn register_message(node_id: &str, request_id: &str) -> Value {
    json!({
        "type": "req",
        "id": request_id,
        "method": "link.register",
        "params": {
            "node_id": node_id,
            "display_name": "Muse Desktop",
            "platform": "windows",
            "version": env!("CARGO_PKG_VERSION"),
            "device_family": "gadget",
            "model_id": "desktop-mascot",
            "metadata": {
                "model_name": "Muse Desktop Mascot"
            },
            "is_wakeup_supported": false,
            "commands_v2": {
                "device.guide": {
                    "description": "Return a Markdown usage guide for Muse Desktop Mascot.",
                    "required": {},
                    "optional": {}
                },
                "mascot.status": {
                    "description": "Read-only desktop mascot status: current activity/expression, JST today / 7-day / daily_jst totals, last interaction timestamps, and up to 100 recent petting sessions (with UUID id). Optional `since` filters recent_pet_sessions.",
                    "required": {},
                    "optional": {
                        "since": {
                            "type": "string",
                            "description": "Optional ISO8601 timestamp (e.g. 2026-12-25T21:07:00+09:00) to filter recent_pet_sessions."
                        }
                    },
                    "timeout_ms": 5000
                },
                "mascot.react": {
                    "description": "Trigger a gentle visual reaction on the desktop mascot for milestone moments (greetings, bedtime, completions). Not for every message.",
                    "required": {
                        "kind": {
                            "type": "string",
                            "description": "Reaction kind: wave, happy, nod, sleep, or wake."
                        }
                    },
                    "optional": {},
                    "timeout_ms": 5000
                }
            }
        }
    })
}

pub struct Decoder {
    buf: Vec<u8>,
}

impl Decoder {
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    pub fn feed(&mut self, data: &[u8]) -> Result<Vec<Value>> {
        self.buf.extend_from_slice(data);
        let mut out = Vec::new();
        while self.buf.len() >= 4 {
            let len = u32::from_le_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]]) as usize;
            if len > MAX_INBOUND_MESSAGE {
                self.buf.clear();
                bail!("control message too large: {len}");
            }
            if self.buf.len() < 4 + len {
                break;
            }
            let raw: Vec<u8> = self.buf.drain(..4 + len).skip(4).collect();
            if raw.is_empty() {
                continue; // keepalive
            }
            if let Ok(v) = serde_json::from_slice::<Value>(&raw)
                && v.is_object()
            {
                out.push(v);
            }
        }
        Ok(out)
    }
}

pub fn handle_invoke(
    msg: &Value,
    journal: &SharedJournal,
    send_react: impl FnOnce(ReactRequest) -> bool,
) -> Option<Value> {
    let invoke_id = msg.get("id")?.clone();
    if invoke_id.is_null() {
        return None;
    }
    let Some(command) = msg.get("command").and_then(Value::as_str) else {
        return Some(json!({
            "method": "link.result",
            "id": invoke_id,
            "ok": false,
            "error": "command must be a string"
        }));
    };
    let params = msg.get("params").and_then(Value::as_object);

    let result = match command {
        "device.guide" => json!({
            "method": "link.result",
            "id": invoke_id,
            "ok": true,
            "payload": {
                "format": "markdown",
                "guide": DEVICE_GUIDE,
            }
        }),
        "mascot.status" => {
            let since_raw = params
                .and_then(|p| p.get("since"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let since_unix = match since_raw {
                Some(s) => match parse_iso8601_unix(s) {
                    Some(ts) => Some(ts),
                    None => {
                        return Some(json!({
                            "method": "link.result",
                            "id": invoke_id,
                            "ok": false,
                            "error": "since must be a valid ISO8601 timestamp"
                        }));
                    }
                },
                None => None,
            };
            let payload = match journal.lock() {
                Ok(mut j) => j.status_payload(since_unix),
                Err(_) => json!({"error": "state lock poisoned"}),
            };
            json!({
                "method": "link.result",
                "id": invoke_id,
                "ok": true,
                "payload": payload,
            })
        }
        "mascot.react" => {
            let kind = params
                .and_then(|p| p.get("kind"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if !matches!(kind.as_str(), "wave" | "happy" | "nod" | "sleep" | "wake") {
                json!({
                    "method": "link.result",
                    "id": invoke_id,
                    "ok": false,
                    "error": "kind must be one of: wave, happy, nod, sleep, wake"
                })
            } else {
                let (reply_tx, reply_rx) = mpsc::channel();
                let req = ReactRequest {
                    kind: kind.clone(),
                    reply: reply_tx,
                };
                if !send_react(req) {
                    json!({
                        "method": "link.result",
                        "id": invoke_id,
                        "ok": true,
                        "payload": {
                            "status": "ignored",
                            "kind": kind,
                            "reason": "ui_unavailable"
                        }
                    })
                } else {
                    match reply_rx.recv_timeout(Duration::from_secs(3)) {
                        Ok(ReactOutcome::Accepted(k)) => json!({
                            "method": "link.result",
                            "id": invoke_id,
                            "ok": true,
                            "payload": {
                                "status": "accepted",
                                "kind": k,
                            }
                        }),
                        Ok(ReactOutcome::Ignored { kind: k, reason }) => json!({
                            "method": "link.result",
                            "id": invoke_id,
                            "ok": true,
                            "payload": {
                                "status": "ignored",
                                "kind": k,
                                "reason": reason,
                            }
                        }),
                        Err(_) => json!({
                            "method": "link.result",
                            "id": invoke_id,
                            "ok": true,
                            "payload": {
                                "status": "ignored",
                                "kind": kind,
                                "reason": "timeout"
                            }
                        }),
                    }
                }
            }
        }
        other => json!({
            "method": "link.result",
            "id": invoke_id,
            "ok": false,
            "error": format!("unknown command: {other}")
        }),
    };
    Some(result)
}
