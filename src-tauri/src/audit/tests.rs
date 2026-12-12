use super::*;
use std::fs;

struct Temp(std::path::PathBuf);
impl Temp {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("crosslink-test-{}", Uuid::new_v4())))
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        if self.0.exists() {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
}

#[test]
fn rotates_by_date_and_size_without_removing_foreign_files() {
    let tmp = Temp::new();
    let store = storage::Store::new(tmp.0.clone()).with_limits(6, 12);
    let day = chrono::Local::now().date_naive();
    let old = day - chrono::Duration::days(7);
    let keep = day - chrono::Duration::days(6);
    store.write(old, false, b"first").unwrap();
    let unrelated = tmp.0.join(format!("crosslink-{old}-backup.log"));
    fs::write(&unrelated, b"user").unwrap();
    store.write(keep, true, b"crash").unwrap();
    store.write(day, false, b"test").unwrap();
    assert!(!tmp.0.join(format!("crosslink-{old}-000000.log")).exists());
    let crash = tmp.0.join(format!("crash-{keep}-000000.log"));
    assert!(crash.exists());
    store.write(day, false, b"second").unwrap();
    assert!(!crash.exists());
    assert_eq!(
        fs::read(tmp.0.join(format!("crosslink-{day}-000001.log"))).unwrap(),
        b"second"
    );
    assert!(store.write(day, true, &[0; 13]).is_err());
    assert_eq!(fs::read(unrelated).unwrap(), b"user");
}

#[test]
fn every_desktop_command_has_a_span_or_a_counter() {
    let source = include_str!("../lib.rs");
    let commands = source
        .split_once("tauri::generate_handler![")
        .unwrap()
        .1
        .split_once("])")
        .unwrap()
        .0;
    for name in commands
        .lines()
        .map(|line| line.trim().trim_end_matches(','))
    {
        if name.is_empty() || name == "audit::frontend::frontend_event" {
            continue;
        }
        let (module, function) = match name.strip_prefix("desktop::") {
            Some(function) => (include_str!("../desktop.rs"), function),
            None => (source, name),
        };
        let start = module.split_once(&format!("fn {function}("))
            .unwrap_or_else(|| panic!("missing command {name}"));
        let attr = start.0.rsplit_once("#[tauri::command]").unwrap().1;
        let body = start.1.split_once("\n}").unwrap().0;
        assert!(
            attr.contains("target = \"command\", skip_all") || body.contains("crosslink_count"),
            "{name}"
        );
    }
}

#[test]
fn saturated_queue_never_blocks_producer() {
    let (tx, _rx) = mpsc::sync_channel(1);
    let audit = Audit {
        tx,
        counts: Arc::default(),
    };
    for _ in 0..3 {
        audit.send("INFO", None, json!({}));
    }
    assert_eq!(audit.counts.take()["dropped"], 2);
    assert_eq!(audit.counts.take(), json!({}));
}

#[test]
fn installed_logger_handles_restart_panic_and_private_payloads() {
    // Isolate the process-wide hook and registry from concurrent tests.
    const CHILD: &str = "CROSSLINK_AUDIT_TEST_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let tmp = Temp::new();
        let guard = install_at(tmp.0.clone()).unwrap();
        tracing::info!(target:"crosslink_audit",event="device.ready",device=1234u64);
        tracing::info!(target:"crosslink_audit",event="host.started");
        let _ = sample("PRIVATE_SAMPLE");
        tracing::trace!(target:"crosslink_count",frame_sent=8u64);
        let caught = std::panic::catch_unwind(|| panic!("PRIVATE_PANIC"));
        assert!(caught.is_err());
        tracing::info!(target:"crosslink_audit",event="session.stop");
        guard.shutdown();
        let mut rows = Vec::new();
        for entry in fs::read_dir(&tmp.0).unwrap().flatten() {
            let path = entry.path();
            if !path.extension().is_some_and(|v| v == "log") {
                continue;
            }
            let contents = fs::read_to_string(path).unwrap();
            assert!(!contents.contains("PRIVATE"));
            rows.extend(
                contents
                    .lines()
                    .map(|row| serde_json::from_str::<Value>(row).unwrap()),
            );
        }
        let get = |name: &str| rows.iter().find(|v| v["event"] == name).unwrap();
        assert_eq!(get("command.end")["status"], "failed");
        assert_eq!(get("probe")["device"], 1234);
        assert_eq!(get("activity")["counts"]["frame_sent"], 8);
        assert!(get("host.started")["session"].is_string());
        assert_eq!(
            get("host.started")["session"],
            get("session.stop")["session"]
        );
        assert_eq!(get("panic")["run"], get("app.exit")["run"]);
        return;
    }
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "audit::tests::installed_logger_handles_restart_panic_and_private_payloads",
        ])
        .env(CHILD, "1")
        .env("RUST_LOG", "off")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stdout)
    );
}

#[test]
fn distinguishes_concurrent_and_interrupted_runs() {
    let tmp = Temp::new();
    let store = storage::Store::new(tmp.0.clone());
    let (a, b, c) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let (marker, _) = store.mark(a).unwrap();
    let (other, stale) = store.mark(b).unwrap();
    assert!(stale.is_empty());
    drop(marker);
    let (current, stale) = store.mark(c).unwrap();
    assert_eq!(stale, vec![a]);
    store.finish(b, other).unwrap();
    store.finish(c, current).unwrap();
}

#[tracing::instrument(target = "command", skip_all, err)]
fn sample(private: &str) -> Result<(), String> {
    tracing::info!(target:"crosslink_audit",event="probe",bytes=12u64);
    Err(format!("permission denied {private}"))
}

#[test]
fn writes_safe_correlated_json_and_flushes_at_exit() {
    let tmp = Temp::new();
    let store = storage::Store::new(tmp.0.clone());
    let (tx, rx) = mpsc::sync_channel(16);
    let counts = Arc::new(Counters::default());
    let subscriber = tracing_subscriber::registry().with(Audit {
        tx: tx.clone(),
        counts: counts.clone(),
    });
    tracing::subscriber::with_default(subscriber, || {
        let secret = "PRIVATE_CLIPBOARD_142577";
        tracing::warn!("{secret}");
        tracing::info!(target:"crosslink_audit",event="redacted",message=secret, path=secret);
        assert!(sample(secret).is_err());
        for _ in 0..50 {
            tracing::trace!(target:"crosslink_count",mouse_udp=1u64);
        }
    });
    tx.send(writer::Message::Exit).unwrap();
    writer::run(&store, Uuid::new_v4(), rx, &counts);
    let path = fs::read_dir(&tmp.0)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "log"))
        .unwrap();
    let content = fs::read_to_string(path).unwrap();
    assert!(!content.contains("PRIVATE"));
    let events: Vec<Value> = content
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let find = |name: &str| events.iter().find(|e| e["event"] == name).unwrap();
    assert_eq!(find("command.end")["reason"], "permission");
    assert_eq!(find("command.start")["op"], find("probe")["op"]);
    assert_eq!(find("activity")["counts"]["mouse_udp"], 50);
    assert_eq!(events.last().unwrap()["event"], "app.exit");
}
