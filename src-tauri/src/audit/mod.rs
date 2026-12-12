mod counters;
mod legacy;
pub mod frontend;
pub use frontend::window_kind;
mod storage;
#[cfg(test)]
mod tests;
mod writer;

use counters::Counters;
use crosslink_engine::audit::reason;
use serde_json::{json, Value};
use std::sync::{atomic::Ordering::Relaxed, mpsc, Arc};
use std::time::{Duration, Instant};
use tracing::{
    field::{Field, Visit},
    span::{Attributes, Id},
    Event, Subscriber,
};
use tracing_subscriber::{layer::Context, prelude::*, registry::LookupSpan, Layer};
use uuid::Uuid;

struct Command {
    start: Instant,
    failure: Option<String>,
}

struct Fields(Value);

// No free-form messages or arguments. Only the dedicated audit target may
// supply structured fields. Error text is reduced to a fixed category.
impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let name = field.name();
        match name {
            "error" => self.0["reason"] = reason(&format!("{value:?}")).into(),
            "kind" | "status" | "role" | "direction" | "edge" | "before" | "after" | "quality"
            | "action" | "os" | "target_kind" | "phase" | "mode" => {
                self.0[name] = format!("{value:?}").into();
            }
            _ => (),
        }
    }
    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "event" | "reason" | "setting" | "window" | "action" | "kind" | "phase" => {
                self.0[field.name()] = value.into();
            }
            "error" => self.0["reason"] = reason(value).into(),
            _ => (),
        }
    }
    fn record_u64(&mut self, field: &Field, value: u64) {
        self.0[field.name()] = value.into();
    }
    fn record_i64(&mut self, field: &Field, value: i64) {
        self.0[field.name()] = value.into();
    }
    fn record_bool(&mut self, field: &Field, value: bool) {
        self.0[field.name()] = value.into();
    }
    fn record_f64(&mut self, field: &Field, value: f64) {
        self.0[field.name()] = value.into();
    }
}

struct Audit {
    tx: mpsc::SyncSender<writer::Message>,
    counts: Arc<Counters>,
}

impl Audit {
    fn send(&self, level: &str, operation: Option<&Id>, mut fields: Value) {
        fields["level"] = level.into();
        if let Some(id) = operation {
            fields["op"] = id.into_u64().to_string().into();
        }
        let msg = writer::Message::Event(chrono::Local::now(), fields);
        if self.tx.try_send(msg).is_err() {
            self.counts.dropped.fetch_add(1, Relaxed);
        }
    }
}

impl<S: Subscriber + for<'a> LookupSpan<'a>> Layer<S> for Audit {
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        let meta = attrs.metadata();
        if meta.target() != "command" {
            return;
        }
        if let Some(span) = ctx.span(id) {
            span.extensions_mut().insert(Command {
                start: Instant::now(),
                failure: None,
            });
            self.send(
                "DEBUG",
                Some(id),
                json!({"event":"command.start", "command":meta.name()}),
            );
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        let meta = event.metadata();
        match meta.target() {
            "crosslink_count" => return event.record(&mut self.counts.as_ref()),
            "command" | "crosslink_audit" => (),
            _ => return,
        }
        let mut fields = Fields(json!({}));
        event.record(&mut fields);
        let span = ctx
            .lookup_current()
            .filter(|s| s.metadata().target() == "command");
        if meta.target() == "command" {
            if let Some(s) = span {
                if let Some(cmd) = s.extensions_mut().get_mut::<Command>() {
                    cmd.failure = Some(fields.0["reason"].as_str().unwrap_or("unknown").to_owned());
                }
            }
            return;
        }
        fields.0["module"] = meta.module_path().into();
        fields.0["line"] = meta.line().into();
        self.send(
            meta.level().as_str(),
            span.as_ref().map(|s| s.id()).as_ref(),
            fields.0,
        );
    }

    fn on_close(&self, id: Id, ctx: Context<'_, S>) {
        let Some(span) = ctx.span(&id) else {
            return;
        };
        if let Some(cmd) = span.extensions().get::<Command>() {
            let mut data = json!({"event":"command.end", "command":span.name(),
                "elapsed_us":cmd.start.elapsed().as_micros(), "status":"returned"});
            if let Some(cause) = &cmd.failure {
                data["status"] = "failed".into();
                data["reason"] = cause.as_str().into();
            }
            self.send(
                if cmd.failure.is_some() {
                    "ERROR"
                } else {
                    "INFO"
                },
                Some(&id),
                data,
            );
        };
    }
}

pub struct Guard {
    run: Uuid,
    tx: mpsc::SyncSender<writer::Message>,
    done: mpsc::Receiver<()>,
}

impl Guard {
    pub fn shutdown(self) {
        let until = Instant::now() + Duration::from_secs(2);
        while let Err(mpsc::TrySendError::Full(_)) = self.tx.try_send(writer::Message::Exit) {
            if Instant::now() >= until {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = self
            .done
            .recv_timeout(until.saturating_duration_since(Instant::now()));
    }
}

pub fn install() -> Option<Guard> {
    let dir = dirs::data_local_dir()?.join("CrossLink").join("logs");
    install_at(dir)
}

fn install_at(dir: std::path::PathBuf) -> Option<Guard> {
    let run = Uuid::new_v4();
    let (tx, rx) = mpsc::sync_channel(4096);
    let (finished, done) = mpsc::channel();
    let counts = Arc::new(Counters::default());
    let store = Arc::new(storage::Store::new(dir));
    let sink = store.clone();
    let metrics = counts.clone();
    std::thread::Builder::new()
        .name("audit-writer".into())
        .spawn(move || {
            writer::run(&sink, run, rx, &metrics);
            let _ = finished.send(());
        })
        .ok()?;
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let console = tracing_subscriber::fmt::layer()
        .with_filter(filter)
        .with_filter(tracing_subscriber::filter::filter_fn(|m| {
            !matches!(
                m.target(),
                "command" | "crosslink_audit" | "crosslink_count"
            )
        }));
    let layer = Audit {
        tx: tx.clone(),
        counts,
    }
    .with_filter(tracing_subscriber::filter::filter_fn(|m| {
        matches!(
            m.target(),
            "command" | "crosslink_audit" | "crosslink_count"
        )
    }));
    if tracing_subscriber::registry()
        .with(layer)
        .with(console)
        .try_init()
        .is_err()
    {
        eprintln!("CrossLink audit subscriber unavailable");
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        writer::panic_report(&store, run, info);
        previous(info);
    }));
    Some(Guard { run, tx, done })
}
