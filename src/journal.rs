use crate::account;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

pub type SharedJournal = Arc<Mutex<Journal>>;

const MAX_RECENT_SESSIONS: usize = 100;
const MAX_DAILY_ENTRIES: usize = 35;
const PET_SESSION_GAP_SEC: u64 = 4;

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = y as i64 - if m <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let m = m as u64;
    let d = d as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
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

/// Parse an ISO8601 timestamp (e.g. `2026-12-25T21:07:00+09:00` or `2026-12-25T12:07:00Z`)
/// into Unix seconds. Naive timestamps without a timezone suffix are interpreted as JST (+09:00).
pub fn parse_iso8601_unix(input: &str) -> Option<u64> {
    let s = input.trim();
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    if b[4] != b'-'
        || b[7] != b'-'
        || !(b[10] == b'T' || b[10] == b' ')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let y: i32 = s[0..4].parse().ok()?;
    let m: u32 = s[5..7].parse().ok()?;
    let d: u32 = s[8..10].parse().ok()?;
    let hh: u32 = s[11..13].parse().ok()?;
    let mm: u32 = s[14..16].parse().ok()?;
    let ss: u32 = s[17..19].parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    let mut rest = &s[19..];
    if let Some(frac) = rest.strip_prefix('.') {
        let digits = frac.bytes().take_while(|c| c.is_ascii_digit()).count();
        if digits == 0 {
            return None;
        }
        rest = &frac[digits..];
    }
    let offset_sec: i64 = if rest.is_empty() {
        9 * 3600
    } else if rest == "Z" || rest == "z" {
        0
    } else {
        let sign = match rest.as_bytes().first()? {
            b'+' => 1i64,
            b'-' => -1i64,
            _ => return None,
        };
        let tz = &rest[1..];
        let (oh, om): (i64, i64) = if tz.len() == 5 && tz.as_bytes()[2] == b':' {
            (tz[0..2].parse().ok()?, tz[3..5].parse().ok()?)
        } else if tz.len() == 4 {
            (tz[0..2].parse().ok()?, tz[2..4].parse().ok()?)
        } else {
            return None;
        };
        if oh > 23 || om > 59 {
            return None;
        }
        sign * (oh * 3600 + om * 60)
    };
    let days = days_from_civil(y, m, d);
    let local_sec = days * 86_400 + (hh as i64) * 3600 + (mm as i64) * 60 + ss.min(59) as i64;
    let unix = local_sec - offset_sec;
    u64::try_from(unix).ok()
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

/// Stable UUID-formatted fallback ID for legacy stored sessions that predate explicit UUIDs.
fn legacy_session_id(started_at: u64, duration_sec: u64, count: u32) -> String {
    let a = (started_at >> 32) as u32;
    let b = (started_at >> 16) as u16;
    let c = (started_at as u16 & 0x0fff) | 0x4000;
    let d = ((duration_sec as u16) & 0x3fff) | 0x8000;
    let e = ((duration_sec & 0xffff) << 32) | (count as u64);
    format!("{a:08x}-{b:04x}-{c:04x}-{d:04x}-{e:012x}")
}

#[derive(Clone, Default)]
struct DailyStats {
    pet_sessions: u32,
    pet_count: u32,
    poke_count: u32,
}

#[derive(Clone)]
struct PetSession {
    id: String,
    started_at: u64,
    duration_sec: u64,
    count: u32,
}

#[derive(Clone)]
struct ActivePet {
    id: String,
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
    persist: bool,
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
    fn new_empty(
        avatar_revision: String,
        custom_sleep_enabled: bool,
        custom_walk_enabled: bool,
        persist: bool,
    ) -> Self {
        let now = now_unix();
        Self {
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
            persist,
        }
    }

    fn load_from_json(&mut self, v: &Value) {
        self.last_pet_at = v["last_pet_at"].as_u64();
        self.last_poke_at = v["last_poke_at"].as_u64();
        if let Some(map) = v["daily"].as_object() {
            for (date, entry) in map {
                self.daily.insert(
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
                    let duration_sec = item["duration_sec"].as_u64().unwrap_or(1).max(1);
                    let count = item["count"].as_u64().unwrap_or(1).max(1) as u32;
                    let id = item["id"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| legacy_session_id(started_at, duration_sec, count));
                    self.recent_pet_sessions.push(PetSession {
                        id,
                        started_at,
                        duration_sec,
                        count,
                    });
                }
            }
            if self.recent_pet_sessions.len() > MAX_RECENT_SESSIONS {
                let drop_n = self.recent_pet_sessions.len() - MAX_RECENT_SESSIONS;
                self.recent_pet_sessions.drain(0..drop_n);
            }
        }
    }

    pub fn load(
        avatar_revision: String,
        custom_sleep_enabled: bool,
        custom_walk_enabled: bool,
    ) -> SharedJournal {
        let mut j = Self::new_empty(
            avatar_revision,
            custom_sleep_enabled,
            custom_walk_enabled,
            true,
        );
        if let Some(path) = store_path()
            && let Ok(text) = fs::read_to_string(path)
            && let Ok(v) = serde_json::from_str::<Value>(&text)
        {
            j.load_from_json(&v);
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
        self.on_pet_motion_at(now_unix(), dist);
    }

    fn on_pet_motion_at(&mut self, now: u64, dist: f32) {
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
                self.commit_active_pet();
                self.active_pet = Some(ActivePet {
                    id: Uuid::new_v4().to_string(),
                    started_at: now,
                    last_at: now,
                    strokes: 1,
                    dist_accum: dist,
                });
            }
        }
    }

    pub fn on_poke(&mut self) {
        self.on_poke_at(now_unix());
    }

    fn on_poke_at(&mut self, now: u64) {
        self.last_poke_at = Some(now);
        let key = jst_date(now);
        self.daily.entry(key).or_default().poke_count += 1;
        self.save();
    }

    pub fn flush_if_idle(&mut self, force: bool) {
        self.flush_if_idle_at(now_unix(), force);
    }

    fn flush_if_idle_at(&mut self, now: u64, force: bool) {
        let Some(ap) = &self.active_pet else {
            return;
        };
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
            id: ap.id,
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

    fn serialize_store(&self) -> Value {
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
                    "id": s.id,
                    "started_at": s.started_at,
                    "duration_sec": s.duration_sec,
                    "count": s.count,
                })
            })
            .collect();
        json!({
            "last_pet_at": self.last_pet_at,
            "last_poke_at": self.last_poke_at,
            "daily": daily_obj,
            "recent_pet_sessions": sessions,
        })
    }

    fn save(&mut self) {
        while self.daily.len() > MAX_DAILY_ENTRIES {
            if let Some(first_key) = self.daily.keys().next().cloned() {
                self.daily.remove(&first_key);
            } else {
                break;
            }
        }
        if !self.persist {
            return;
        }
        let Some(path) = store_path() else {
            return;
        };
        let root = self.serialize_store();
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

    pub fn status_payload(&mut self, since_unix: Option<u64>) -> Value {
        self.status_payload_at(now_unix(), since_unix)
    }

    fn status_payload_at(&mut self, now: u64, since_unix: Option<u64>) -> Value {
        self.flush_if_idle_at(now, false);
        let today_idx = jst_day_index(now);
        let today_key = jst_date_from_days(today_idx);

        let mut today = self.daily.get(&today_key).cloned().unwrap_or_default();
        let mut last7_pet_sessions: u32 = 0;
        let mut last7_poke_count: u32 = 0;
        let mut daily_jst: Vec<Value> = Vec::with_capacity(7);

        let active_date = self.active_pet.as_ref().map(|ap| jst_date(ap.started_at));
        let active_strokes = self.active_pet.as_ref().map(|ap| ap.strokes.max(1)).unwrap_or(0);

        for offset in 0..7 {
            let key = jst_date_from_days(today_idx - offset);
            let mut st = self.daily.get(&key).cloned().unwrap_or_default();
            if active_date.as_deref() == Some(key.as_str()) {
                st.pet_sessions = st.pet_sessions.saturating_add(1);
                st.pet_count = st.pet_count.saturating_add(active_strokes);
            }
            last7_pet_sessions = last7_pet_sessions.saturating_add(st.pet_sessions);
            last7_poke_count = last7_poke_count.saturating_add(st.poke_count);
            if offset == 0 {
                today = st.clone();
            }
            daily_jst.push(json!({
                "date": key,
                "pet_sessions": st.pet_sessions,
                "pet_count": st.pet_count,
                "poke_count": st.poke_count,
            }));
        }

        // Reflect an in-progress petting session in real-time without double-counting.
        let mut recent: Vec<Value> = self
            .recent_pet_sessions
            .iter()
            .filter(|s| since_unix.is_none_or(|cut| s.started_at >= cut))
            .map(|s| {
                json!({
                    "id": s.id,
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
            if since_unix.is_none_or(|cut| ap.started_at >= cut || ap.last_at >= cut) {
                recent.push(json!({
                    "id": ap.id,
                    "started_at": format_jst_iso(ap.started_at),
                    "duration_sec": dur,
                    "count": cnt,
                    "in_progress": true,
                }));
                if since_unix.is_none() && recent.len() > MAX_RECENT_SESSIONS {
                    recent.remove(0);
                }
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
            "daily_jst": daily_jst,
            "recent_pet_sessions": recent,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso8601_roundtrip_and_timezones() {
        let ts = 1_798_174_020u64; // 2026-12-25T13:47:00+09:00
        let formatted = format_jst_iso(ts);
        assert_eq!(parse_iso8601_unix(&formatted), Some(ts));
        assert_eq!(
            parse_iso8601_unix("2026-12-25T21:07:00+09:00"),
            parse_iso8601_unix("2026-12-25T12:07:00Z")
        );
        assert_eq!(
            parse_iso8601_unix("2026-12-25T21:07:00.123+09:00"),
            parse_iso8601_unix("2026-12-25T21:07:00+09:00")
        );
        assert_eq!(parse_iso8601_unix("not-a-timestamp"), None);
    }

    #[test]
    fn status_includes_daily_jst_uuids_and_since_filter() {
        let mut j = Journal::new_empty("rev1".into(), false, false, false);
        let day1 = parse_iso8601_unix("2026-12-24T10:00:00+09:00").unwrap();
        let day2 = parse_iso8601_unix("2026-12-25T15:00:00+09:00").unwrap();
        let now = parse_iso8601_unix("2026-12-25T21:07:00+09:00").unwrap();

        j.on_pet_motion_at(day1, 150.0);
        j.on_pet_motion_at(day1 + 2, 120.0);
        j.flush_if_idle_at(day1 + 10, false);
        j.on_poke_at(day1 + 20);

        j.on_pet_motion_at(day2, 130.0);
        j.flush_if_idle_at(day2 + 10, false);

        let full = j.status_payload_at(now, None);
        let daily = full["daily_jst"].as_array().unwrap();
        assert_eq!(daily.len(), 7);
        assert_eq!(daily[0]["date"], "2026-12-25");
        assert_eq!(daily[0]["pet_sessions"], 1);
        assert_eq!(daily[1]["date"], "2026-12-24");
        assert_eq!(daily[1]["pet_sessions"], 1);
        assert_eq!(daily[1]["poke_count"], 1);

        let sessions = full["recent_pet_sessions"].as_array().unwrap();
        assert_eq!(sessions.len(), 2);
        assert!(sessions[0]["id"].as_str().unwrap().len() >= 32);
        assert_ne!(sessions[0]["id"], sessions[1]["id"]);

        let filtered = j.status_payload_at(now, Some(day2));
        assert_eq!(filtered["recent_pet_sessions"].as_array().unwrap().len(), 1);
        assert_eq!(
            filtered["recent_pet_sessions"][0]["started_at"],
            "2026-12-25T15:00:00+09:00"
        );
    }

    #[test]
    fn retains_up_to_100_sessions_and_restores_legacy_ids() {
        let mut j = Journal::new_empty("rev1".into(), false, false, false);
        let base = parse_iso8601_unix("2026-12-25T00:00:00+09:00").unwrap();
        for i in 0..105u64 {
            j.on_pet_motion_at(base + i * 20, 50.0);
            j.flush_if_idle_at(base + i * 20 + 10, false);
        }
        assert_eq!(j.recent_pet_sessions.len(), 100);

        let legacy = json!({
            "recent_pet_sessions": [
                {"started_at": base, "duration_sec": 5, "count": 3}
            ]
        });
        let mut j2 = Journal::new_empty("rev1".into(), false, false, false);
        j2.load_from_json(&legacy);
        assert_eq!(j2.recent_pet_sessions.len(), 1);
        assert_eq!(
            j2.recent_pet_sessions[0].id,
            legacy_session_id(base, 5, 3)
        );
    }
}
