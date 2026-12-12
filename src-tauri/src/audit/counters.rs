use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use tracing::field::{Field, Visit};

// The producer path for frame/audio/input events is only a relaxed increment.
macro_rules! counters {
    ($($key:ident),+) => {
        #[derive(Default)]
        pub(super) struct Counters { $(pub $key: AtomicU64),+ }

        impl Counters {
            pub fn take(&self) -> serde_json::Value {
                let mut values = serde_json::Map::new();
                $(let n = self.$key.swap(0, Relaxed);
                if n != 0 { values.insert(stringify!($key).into(), n.into()); })+
                values.into()
            }
        }

        impl Visit for &Counters {
            fn record_u64(&mut self, field: &Field, n: u64) {
                match field.name() {
                    $(stringify!($key) => { self.$key.fetch_add(n, Relaxed); })+
                    _ => (),
                }
            }
            fn record_debug(&mut self, _: &Field, _: &dyn std::fmt::Debug) {}
        }
    };
}

counters!(
    dropped,
    mouse_udp,
    mouse_tcp,
    keyboard,
    inject_failed,
    input_captured,
    audio_sent,
    audio_received,
    audio_dropped,
    frame_received,
    frame_sent,
    frame_dropped,
    encode_us,
    frames_encoded,
    udp_rejected,
    udp_gap,
    udp_reordered,
    udp_send_failed,
    bridge_errors,
    discovery_errors,
    frame_skipped,
    mouse_blocked,
    keyboard_blocked,
    audio_samples_discarded,
    sidecar_input,
    gain_updates,
    snapshot,
    clipboard_echo,
    edge_probe,
    transfer_updates,
    queue_full,
    audio_errors,
    capture_errors
);
