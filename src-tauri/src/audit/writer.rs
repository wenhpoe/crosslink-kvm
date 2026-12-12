use super::{counters::Counters, storage::Store};
use chrono::{DateTime, Local, SecondsFormat};
use serde_json::{json, Value};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub(super) enum Message {
    Event(DateTime<Local>, Value),
    Exit,
}

struct Batch<'a> {
    store: &'a Store,
    run: Uuid,
    day: chrono::NaiveDate,
    data: Vec<u8>,
    lost: usize,
    device: Option<u64>,
    session: Option<Uuid>,
}

impl Batch<'_> {
    fn log(&mut self, at: DateTime<Local>, mut value: Value) {
        if at.date_naive() != self.day || self.data.len() >= 128 * 1024 {
            self.flush();
            self.day = at.date_naive();
        }
        match value["event"].as_str() {
            Some("device.ready") => self.device = value["device"].as_u64(),
            Some("host.started" | "client.started") => self.session = Some(Uuid::new_v4()),
            _ => (),
        }
        if let Some(id) = self.device {
            value["device"] = id.into();
        }
        if let Some(session) = self.session {
            value["session"] = json!(session);
        }
        if value["event"] == "session.stop" {
            self.session = None;
        }
        value["time"] = at.to_rfc3339_opts(SecondsFormat::Millis, false).into();
        value["run"] = json!(self.run);
        if value.get("level").is_none() {
            value["level"] = "INFO".into();
        }
        self.data.extend_from_slice(value.to_string().as_bytes());
        self.data.push(b'\n');
    }

    fn flush(&mut self) {
        if self.data.is_empty() {
            return;
        }
        if let Err(e) = self.store.write(self.day, false, &self.data) {
            if self.lost == 0 {
                eprintln!("CrossLink log unavailable: {:?}", e.kind());
            }
            self.lost += self.data.iter().filter(|&&b| b == b'\n').count();
        } else if self.lost > 0 {
            self.data.clear();
            let lost = std::mem::take(&mut self.lost);
            self.log(
                Local::now(),
                json!({"event":"log.recovered","level":"WARN","lost":lost}),
            );
            return;
        }
        self.data.clear();
    }
}

#[cfg(test)]
#[test]
fn failed_directory_recovers_and_reports_loss() {
    let dir = std::env::temp_dir().join(format!("audit-{}", Uuid::new_v4()));
    std::fs::write(&dir, b"not a directory").unwrap();
    let store = Store::new(dir.clone());
    let mut batch = Batch {
        store: &store,
        run: Uuid::new_v4(),
        day: Local::now().date_naive(),
        data: Vec::new(),
        lost: 0,
        device: None,
        session: None,
    };
    batch.log(Local::now(), json!({"event":"before"}));
    batch.flush();
    assert_eq!(batch.lost, 1);
    std::fs::remove_file(&dir).unwrap();
    batch.log(Local::now(), json!({"event":"after"}));
    batch.flush();
    batch.flush();
    let contents =
        std::fs::read_to_string(dir.join(format!("crosslink-{}-000000.log", batch.day))).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    let recovered: Value = serde_json::from_str(contents.lines().last().unwrap()).unwrap();
    assert_eq!(recovered["event"], "log.recovered");
    assert_eq!(recovered["lost"], 1);
}

pub(super) fn run(store: &Store, run: Uuid, rx: Receiver<Message>, counts: &Counters) {
    let mut batch = Batch {
        store,
        run,
        day: Local::now().date_naive(),
        data: Vec::new(),
        lost: 0,
        device: None,
        session: None,
    };
    let mut marker = None;
    let mut retry = Instant::now();
    let mut stats = Instant::now();
    let mut last_flush = stats;
    batch.log(
        Local::now(),
        json!({"event":"app.start", "version":env!("CARGO_PKG_VERSION"),
        "os":std::env::consts::OS,"arch":std::env::consts::ARCH,"pid":std::process::id()}),
    );
    loop {
        if marker.is_none() && Instant::now() >= retry {
            retry = Instant::now() + Duration::from_secs(5);
            if let Ok((file, prior)) = store.mark(run) {
                marker = Some(file);
                for id in prior {
                    batch.log(
                        Local::now(),
                        json!({"level":"WARN","event":"app.interrupted","previous_run":id}),
                    );
                }
            }
        }
        let wait = if batch.data.is_empty() && marker.is_some() {
            Duration::from_secs(10).saturating_sub(stats.elapsed())
        } else {
            Duration::from_millis(200)
        };
        let stop = match rx.recv_timeout(wait) {
            Ok(Message::Event(at, value)) => {
                batch.log(at, value);
                false
            }
            Err(RecvTimeoutError::Timeout) => false,
            Ok(Message::Exit) | Err(RecvTimeoutError::Disconnected) => true,
        };
        if stats.elapsed() >= Duration::from_secs(10) || stop {
            let totals = counts.take();
            if batch.lost > 0 || batch.day != Local::now().date_naive() {
                batch.log(Local::now(), json!({"event":"log.check"}));
            }
            if totals != json!({}) {
                batch.log(Local::now(),json!({"event":"activity","window_ms":stats.elapsed().as_millis(),"counts":totals}));
            }
            stats = Instant::now();
        }
        if stop {
            break;
        }
        if last_flush.elapsed() >= Duration::from_millis(200) {
            batch.flush();
            last_flush = Instant::now();
        }
    }
    batch.log(Local::now(), json!({"event":"app.exit"}));
    batch.flush();
    if !batch.data.is_empty() {
        batch.flush();
    }
    if let Some(file) = marker {
        if let Err(e) = store.finish(run, file) {
            eprintln!("CrossLink log marker: {:?}", e.kind());
        }
    }
}

pub(super) fn panic_report(store: &Store, run: Uuid, info: &std::panic::PanicHookInfo<'_>) {
    let at = Local::now();
    // Keep symbols, never panic payloads, thread names, or source paths.
    let trace = std::backtrace::Backtrace::force_capture().to_string();
    let stack: Vec<_> = trace
        .lines()
        .filter_map(|s| {
            let (n, symbol) = s.trim().split_once(": ")?;
            n.parse::<u32>().ok()?;
            (!symbol.contains(['/', '\\'])).then(|| symbol.chars().take(160).collect::<String>())
        })
        .take(48)
        .collect();
    let location = info.location().map(|loc| {
        let file = loc.file().rsplit(['/', '\\']).next();
        json!({"file":file,"line":loc.line(),"column":loc.column()})
    });
    let record = json!({"time":at.to_rfc3339(),"run":run,"event":"panic","level":"ERROR",
        "thread":format!("{:?}",std::thread::current().id()),"location":location,"stack":stack});
    let line = format!("{record}\n");
    if let Err(e) = store.write(at.date_naive(), true, line.as_bytes()) {
        eprintln!("CrossLink panic report: {:?}", e.kind());
    }
}
