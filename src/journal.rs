use crate::account;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

pub type SharedJournal = Arc<Mutex<Journal>>;

const MAX_RECENT_SESSIONS: usize = 20;
const MAX_DAILY_ENTRIES: usize = 35;
const PET_SESSION_GAP_SEC: u64 = 4;

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn jst_parts_from_days(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let mut y = yoe as i32 + (era as i32) * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 {
        y += 1;
    }
    (y, m, d)
}

pub fn format_jst_iso(unix_sec: u64) -> String {
    let jst = unix_sec as i64 + 9 * 3600;
    let days = jst.div_euclid(86_400);
    let rem = jst.rem_euclid(86_400) as u32;
    let (y, m, d) = jst_parts_from_days(days);
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let ss = rem % 60;
    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}+09:00")
}

fn jst_date_from_days(days: i64) -> String {
    let (y, m, d) = jst_parts_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

fn jst_day_index(unix_sec: u64) -> i64 {
    (unix_sec as i64 + 9 * 3600).div_euclid(86_400)
}

fn jst_date(unix_sec: u64) -> String {
    jst_date_from_days(jst_day_index(unix_sec))
}

#[derive(Clone, Default)]
struct DailyStats {
    pet_sessions: u32,
    pet_count: u32,
    poke_count: u32,
}

#[derive(Clone)]
struct PetSession {
    started_at: u64,
    duration_sec: u64,
    count: u32,
}

#[derive(Clone)]
struct ActivePet {
    started_at: u64,
    last_at: u64,
    strokes: u32,
    dist_accum: f32,
}

pub struct Journal {
    app_started_at: u64,
    activity: String,
    label_ja: String,
    expression: String,
    state_since: u64,
    avatar_revision: String,
    custom_sleep_enabled: bool,
    custom_walk_enabled: bool,
    last_pet_at: Option<u64>,
    last_poke_at: Option<u64>,
    daily: BTreeMap<String, DailyStats>,
    recent_pet_sessions: Vec<PetSession>,
    active_pet: Option<ActivePet>,
}

fn store_path() -> Option<PathBuf> {
    account::directory()
        .ok()
        .map(|d| d.join("interactions.json"))
}

fn read_outfit_note() -> Option<String> {
    let path = account::directory().ok()?.join("outfit.txt");
    let text = fs::read_to_string(path).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.chars().take(120).collect())
    }
}

impl Journal {
    pub fn load(
        avatar_revision: String,
        custom_sleep_enabled: bool,
        custom_walk_enabled: bool,
    ) -> SharedJournal {
        let now = now_unix();
        let mut j = Self {
            app_started_at: now,
            activity: "greeting".into(),
            label_ja: "挨拶".into(),
            expression: "waking".into(),
            state_since: now,
            avatar_revision,
            custom_sleep_enabled,
            custom_walk_enabled,
            last_pet_at: None,
            last_poke_at: None,
            daily: BTreeMap::new(),
            recent_pet_sessions: Vec::new(),
            active_pet: None,
        };
        if let Some(path) = store_path()
            && let Ok(text) = fs::read_to_string(path)
            && let Ok(v) = serde_json::from_str::<Value>(&text)
        {
            j.last_pet_at = v["last_pet_at"].as_u64();
            j.last_poke_at = v["last_poke_at"].as_u64();
            if let Some(map) = v["daily"].as_object() {
                for (date, entry) in map {
                    j.daily.insert(
                        date.clone(),
                        DailyStats {
                            pet_sessions: entry["pet_sessions"].as_u64().unwrap_or(0) as u32,
                            pet_count: entry["pet_count"].as_u64().unwrap_or(0) as u32,
                            poke_count: entry["poke_count"].as_u64().unwrap_or(0) as u32,
                        },
                    );
                }
            }
            if let Some(arr) = v["recent_pet_sessions"].as_array() {
                for item in arr {
                    if let Some(started_at) = item["started_at"].as_u64() {
                        j.recent_pet_sessions.push(PetSession {
                            started_at,
                            duration_sec: item["duration_sec"].as_u64().unwrap_or(1).max(1),
                            count: item["count"].as_u64().unwrap_or(1).max(1) as u32,
                        });
                    }
                }
                if j.recent_pet_sessions.len() > MAX_RECENT_SESSIONS {
                    let drop_n = j.recent_pet_sessions.len() - MAX_RECENT_SESSIONS;
                    j.recent_pet_sessions.drain(0..drop_n);
                }
            }
        }
        Arc::new(Mutex::new(j))
    }

    pub fn set_appearance(
        &mut self,
        avatar_revision: String,
        custom_sleep_enabled: bool,
        custom_walk_enabled: bool,
    ) {
        self.avatar_revision = avatar_revision;
        self.custom_sleep_enabled = custom_sleep_enabled;
        self.custom_walk_enabled = custom_walk_enabled;
    }

    pub fn set_custom_walk(&mut self, enabled: bool) {
        self.custom_walk_enabled = enabled;
    }

    pub fn set_state(&mut self, activity: &str, label_ja: &str, expression: &str) {
        if self.activity != activity || self.expression != expression {
            self.activity = activity.into();
            self.label_ja = label_ja.into();
            self.expression = expression.into();
            self.state_since = now_unix();
        }
    }

    pub fn on_pet_motion(&mut self, dist: f32) {
        let now = now_unix();
        self.last_pet_at = Some(now);
        match &mut self.active_pet {
            Some(ap) if now.saturating_sub(ap.last_at) <= PET_SESSION_GAP_SEC => {
                ap.last_at = now;
                ap.dist_accum += dist;
                while ap.dist_accum >= 110.0 {
                    ap.dist_accum -= 110.0;
                    ap.strokes = ap.strokes.saturating_add(1);
                }
            }
            _ => {
                // Close previous session if any, then start a new one.
                self.commit_active_pet();
                self.active_pet = Some(ActivePet {
                    started_at: now,
                    last_at: now,
                    strokes: 1,
                    dist_accum: dist,
                });
            }
        }
    }

    pub fn on_poke(&mut self) {
        let now = now_unix();
        self.last_poke_at = Some(now);
        let key = jst_date(now);
        self.daily.entry(key).or_default().poke_count += 1;
        self.save();
    }

    pub fn flush_if_idle(&mut self, force: bool) {
        let Some(ap) = &self.active_pet else {
            return;
        };
        let now = now_unix();
        if force || now.saturating_sub(ap.last_at) >= PET_SESSION_GAP_SEC {
            self.commit_active_pet();
        }
    }

    fn commit_active_pet(&mut self) {
        let Some(ap) = self.active_pet.take() else {
            return;
        };
        let duration_sec = ap.last_at.saturating_sub(ap.started_at).max(1);
        let count = ap.strokes.max(1);
        let date = jst_date(ap.started_at);
        let entry = self.daily.entry(date).or_default();
        entry.pet_sessions = entry.pet_sessions.saturating_add(1);
        entry.pet_count = entry.pet_count.saturating_add(count);

        self.recent_pet_sessions.push(PetSession {
            started_at: ap.started_at,
            duration_sec,
            count,
        });
        if self.recent_pet_sessions.len() > MAX_RECENT_SESSIONS {
            let drop_n = self.recent_pet_sessions.len() - MAX_RECENT_SESSIONS;
            self.recent_pet_sessions.drain(0..drop_n);
        }
        self.save();
    }

    fn save(&mut self) {
        while self.daily.len() > MAX_DAILY_ENTRIES {
            if let Some(first_key) = self.daily.keys().next().cloned() {
                self.daily.remove(&first_key);
            } else {
                break;
            }
        }
        let Some(path) = store_path() else {
            return;
        };
        let daily_obj: serde_json::Map<String, Value> = self
            .daily
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    json!({
                        "pet_sessions": v.pet_sessions,
                        "pet_count": v.pet_count,
                        "poke_count": v.poke_count,
                    }),
                )
            })
            .collect();
        let sessions: Vec<Value> = self
            .recent_pet_sessions
            .iter()
            .map(|s| {
                json!({
                    "started_at": s.started_at,
                    "duration_sec": s.duration_sec,
                    "count": s.count,
                })
            })
            .collect();
        let root = json!({
            "last_pet_at": self.last_pet_at,
            "last_poke_at": self.last_poke_at,
            "daily": daily_obj,
            "recent_pet_sessions": sessions,
        });
        if let Ok(bytes) = serde_json::to_vec_pretty(&root) {
            let tmp = path.with_extension("json.tmp");
            if fs::write(&tmp, &bytes).is_ok() {
                if fs::rename(&tmp, &path).is_err() {
                    let _ = fs::write(&path, &bytes);
                    let _ = fs::remove_file(&tmp);
                }
            }
        }
    }

    pub fn status_payload(&mut self) -> Value {
        self.flush_if_idle(false);
        let now = now_unix();
        let today_idx = jst_day_index(now);
        let today_key = jst_date_from_days(today_idx);

        let mut today = self.daily.get(&today_key).cloned().unwrap_or_default();
        let mut last7_pet_sessions: u32 = 0;
        let mut last7_poke_count: u32 = 0;
        for d in (today_idx - 6)..=today_idx {
            let key = jst_date_from_days(d);
            if let Some(st) = self.daily.get(&key) {
                last7_pet_sessions = last7_pet_sessions.saturating_add(st.pet_sessions);
                last7_poke_count = last7_poke_count.saturating_add(st.poke_count);
            }
        }

        // Reflect an in-progress petting session in real-time without double-counting.
        let mut recent: Vec<Value> = self
            .recent_pet_sessions
            .iter()
            .map(|s| {
                json!({
                    "started_at": format_jst_iso(s.started_at),
                    "duration_sec": s.duration_sec,
                    "count": s.count,
                })
            })
            .collect();
        let petting_now = self.active_pet.is_some();
        if let Some(ap) = &self.active_pet {
            let dur = ap.last_at.saturating_sub(ap.started_at).max(1);
            let cnt = ap.strokes.max(1);
            if jst_date(ap.started_at) == today_key {
                today.pet_sessions = today.pet_sessions.saturating_add(1);
                today.pet_count = today.pet_count.saturating_add(cnt);
            }
            last7_pet_sessions = last7_pet_sessions.saturating_add(1);
            recent.push(json!({
                "started_at": format_jst_iso(ap.started_at),
                "duration_sec": dur,
                "count": cnt,
                "in_progress": true,
            }));
            if recent.len() > MAX_RECENT_SESSIONS {
                recent.remove(0);
            }
        }

        let (activity, label_ja, since) = if petting_now {
            let s = self.active_pet.as_ref().map_or(now, |a| a.started_at);
            ("being_petted", "撫でられ中", s)
        } else {
            (self.activity.as_str(), self.label_ja.as_str(), self.state_since)
        };

        let last_any = match (self.last_pet_at, self.last_poke_at) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };

        json!({
            "now": format_jst_iso(now),
            "app_started_at": format_jst_iso(self.app_started_at),
            "state": {
                "activity": activity,
                "label_ja": label_ja,
                "since": format_jst_iso(since),
                "elapsed_sec": now.saturating_sub(since),
            },
            "appearance": {
                "expression": self.expression,
                "outfit": read_outfit_note(),
                "avatar_revision": self.avatar_revision,
                "custom_sleep_enabled": self.custom_sleep_enabled,
                "custom_walk_enabled": self.custom_walk_enabled,
            },
            "last_interaction": {
                "pet_at": self.last_pet_at.map(format_jst_iso),
                "poke_at": self.last_poke_at.map(format_jst_iso),
                "any_at": last_any.map(format_jst_iso),
            },
            "today_jst": {
                "date": today_key,
                "pet_sessions": today.pet_sessions,
                "pet_count": today.pet_count,
                "poke_count": today.poke_count,
            },
            "last_7_days_jst": {
                "pet_sessions": last7_pet_sessions,
                "poke_count": last7_poke_count,
            },
            "recent_pet_sessions": recent,
        })
    }
}
