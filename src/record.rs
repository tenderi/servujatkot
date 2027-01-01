//! `serve --record FILE`: keeps GSI payloads as JSON lines for later
//! analysis (real captures replace the hand-written sample, and show what the
//! client actually sends). Writes a line whenever the game state or draft
//! changes, and at least every 30 s otherwise, so a full match stays small.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::dota::{gsi, players};

const EVERY: Duration = Duration::from_secs(30);

pub struct Recorder {
    inner: Mutex<Inner>,
}

struct Inner {
    file: File,
    last_key: Option<String>,
    last_write: Option<Instant>,
}

impl Recorder {
    pub fn open(path: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .with_context(|| format!("opening {}", path.display()))?;
        Ok(Recorder {
            inner: Mutex::new(Inner {
                file,
                last_key: None,
                last_write: None,
            }),
        })
    }

    pub fn offer(&self, payload: &Value) {
        // Ignore rapidly changing HP, gold, etc. but capture swaps after the draft.
        let roster = players::parse_roster(payload);
        let side = |team: &[players::Player]| {
            team.iter()
                .map(|p| json!([p.account_id, p.name, p.hero.map(|h| h.id)]))
                .collect::<Vec<_>>()
        };
        let key = json!([
            gsi::game_state(payload),
            payload.pointer("/map/matchid"),
            payload.get("draft"),
            payload.get("league"),
            roster.as_ref().map(|r| [side(&r.radiant), side(&r.dire)])
        ])
        .to_string();
        let mut inner = self.inner.lock().expect("recorder lock");
        let due = inner.last_write.is_none_or(|t| t.elapsed() >= EVERY);
        if !due && inner.last_key.as_ref() == Some(&key) {
            return;
        }
        // The token is a credential; it has no place in a capture.
        let mut payload = payload.clone();
        if let Some(obj) = payload.as_object_mut() {
            obj.remove("auth");
        }
        let t_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let line = json!({ "t_ms": t_ms, "payload": payload }).to_string();
        if let Err(e) = writeln!(inner.file, "{line}") {
            tracing::warn!("recording GSI payload failed: {e}");
            return;
        }
        inner.last_key = Some(key);
        inner.last_write = Some(Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_changes_only_and_strips_auth() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rec.jsonl");
        let r = Recorder::open(&path).unwrap();
        let a =
            json!({"map": {"game_state": "X"}, "draft": {"activeteam": 2}, "auth": {"token": "s"}});
        let b =
            json!({"map": {"game_state": "X"}, "draft": {"activeteam": 3}, "auth": {"token": "s"}});
        r.offer(&a);
        r.offer(&a);
        r.offer(&b);
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 2);
        assert!(!text.contains("token"));
    }

    #[test]
    fn captures_hero_swaps_and_roster_changes_but_not_health() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("frames");
        let recorder = Recorder::open(&path).unwrap();
        let mut p: Value =
            serde_json::from_str(include_str!("../data/dota/sample_draft.json")).unwrap();
        recorder.offer(&p);
        p["hero"]["team2"]["player0"]["id"] = json!(7);
        recorder.offer(&p);
        p["hero"]["team2"]["player0"]["health"] = json!(100);
        recorder.offer(&p);
        p["player"]["team2"]["player0"]["name"] = json!("Sub");
        recorder.offer(&p);
        assert_eq!(std::fs::read_to_string(path).unwrap().lines().count(), 3);
    }

    #[test]
    fn complete_draft_can_be_replayed_through_hero_selection() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("draft.jsonl");
        let recorder = Recorder::open(&path).unwrap();
        let mut frame: Value =
            serde_json::from_str(include_str!("../data/dota/sample_draft.json")).unwrap();
        frame["draft"] = json!({"team2":{},"team3":{}});
        let heroes = crate::dota::heroes::all();
        for (i, hero) in heroes.iter().take(24).enumerate() {
            let side = if i % 2 == 0 { "team2" } else { "team3" };
            let key = if i < 14 {
                format!("ban{}_id", i / 2)
            } else {
                format!("pick{}_id", (i - 14) / 2)
            };
            frame["draft"][side][key] = json!(hero.id);
            recorder.offer(&frame);
        }
        for i in 0..10 {
            let side = if i < 5 { "team2" } else { "team3" };
            frame["hero"][side][format!("player{i}")]["id"] =
                frame["draft"][side][format!("pick{}_id", i % 5)].clone();
            recorder.offer(&frame);
        }
        let lines = std::fs::read_to_string(path).unwrap();
        assert_eq!(lines.lines().count(), 34);
        let last: Value = serde_json::from_str(lines.lines().last().unwrap()).unwrap();
        let roster = players::parse_roster(&last["payload"]).unwrap();
        assert_eq!(roster.all().filter(|p| p.hero.is_some()).count(), 10);
        let d = gsi::parse_draft(&last["payload"]).unwrap();
        for team in [d.radiant, d.dire] {
            assert_eq!(team.picks.iter().flatten().count(), 5);
            assert_eq!(team.bans.iter().flatten().count(), 7);
        }
    }
}
