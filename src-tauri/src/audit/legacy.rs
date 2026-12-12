//! One-time migration for versions where Stop left the previous role in config.
//! Only consider a matching device and an unambiguous session in the latest run.
use super::Guard;
use crosslink_engine::audit::id;
use crosslink_protocol::DeviceRole;
use serde::Deserialize;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use uuid::Uuid;

#[derive(Deserialize)]
struct Record {
    run: Uuid,
    device: Option<u64>,
    event: String,
    action: Option<String>,
}

#[derive(Default)]
struct History {
    run: Option<Uuid>,
    active: Option<(DeviceRole, bool)>,
    quitting: bool,
}

impl History {
    fn apply(&mut self, row: Record, device: u64) {
        if self.run != Some(row.run) || row.event == "app.start" {
            *self = Self {
                run: Some(row.run),
                ..Self::default()
            };
        }
        if row.device != Some(device) {
            self.active = None;
            return;
        }
        match row.event.as_str() {
            "host.started" => self.active = Some((DeviceRole::Host, false)),
            "client.started" => self.active = Some((DeviceRole::Client, false)),
            "session.pause" | "session.resume" => {
                if let Some((_, paused)) = &mut self.active {
                    *paused = row.event == "session.pause";
                }
            }
            "tray.action" if row.action.as_deref() == Some("quit") => self.quitting = true,
            "tray.action" if row.action.as_deref() == Some("stop") => self.active = None,
            "session.stop" if !self.quitting => self.active = None,
            "log.recovered" => self.active = None,
            _ => (),
        }
    }
}

impl Guard {
    pub(crate) fn previous_session(&self, device: &str, role: DeviceRole) -> Option<bool> {
        let dir = dirs::data_local_dir()?.join("CrossLink/logs");
        previous(&dir, self.run, id(device), role)
    }
}

fn previous(dir: &Path, current: Uuid, device: u64, role: DeviceRole) -> Option<bool> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(dir).ok()? {
        let entry = entry.ok()?;
        let name = entry.file_name();
        let name = name.to_str()?;
        if name.starts_with("crosslink-")
            && name.ends_with(".log")
            && entry.file_type().ok()?.is_file()
        {
            paths.push(entry.path());
        }
    }
    // Read at most two 5 MiB segments, including a possible rotation at startup.
    paths.sort();
    let mut history = History::default();
    for path in paths.iter().rev().take(2).rev() {
        let file = File::open(path).ok()?;
        if file.metadata().ok()?.len() > 5 * 1024 * 1024 {
            return None;
        }
        for line in BufReader::new(file.take(5 * 1024 * 1024)).split(b'\n') {
            let row: Record = serde_json::from_slice(&line.ok()?).ok()?;
            if row.run != current {
                history.apply(row, device);
            }
        }
    }
    let (last_role, paused) = history.active?;
    (last_role == role).then_some(paused)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_tray_quit_and_explicit_stop_have_different_restore_intent() {
        let dir = std::env::temp_dir().join(format!("crosslink-legacy-{}", Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let run = Uuid::new_v4();
        let new = Uuid::new_v4();
        let path = dir.join("crosslink-2026-01-01-000000.log");
        let event = |name: &str| serde_json::json!({"run":run,"device":42,"event":name});
        for (action, expected) in [("stop", None), ("quit", Some(true))] {
            let mut tray = event("tray.action");
            tray["action"] = action.into();
            let lines = [
                event("app.start"),
                event("client.started"),
                event("session.pause"),
                tray,
                event("session.stop"),
                event("app.exit"),
                serde_json::json!({"run":new,"event":"app.start"}),
            ];
            fs::write(&path, lines.map(|v| v.to_string()).join("\n")).unwrap();
            assert_eq!(previous(&dir, new, 42, DeviceRole::Client), expected);
            assert_eq!(previous(&dir, new, 7, DeviceRole::Client), None);
            assert_eq!(previous(&dir, new, 42, DeviceRole::Host), None);
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
