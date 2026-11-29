//! Agent-local log ring + notification fan-out to socket clients.
//!
//! The daemon and the in-process CLI/GUI each write `hagibis.log` via
//! [`crate::logging`] (single flock'd writer). With the agent architecture
//! the *agent* is that writer. The ring buffer here backs `LogTail` and the
//! `LogLine` push events; it holds the agent's own annotated lines (startup,
// TOFU decisions, config writes, daemon replies) — subsystem traces that
// go straight to the log file are intentionally not duplicated in memory.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;

use crate::logging::LogLevel;
use crate::protocol::{Event, Notification, encode};

/// Lines retained for late `LogTail` readers.
const RING_CAP: usize = 500;

#[derive(Debug, Clone)]
pub struct RingLine {
    pub level: &'static str,
    pub line: String,
}

#[derive(Default)]
pub struct LogRing {
    lines: Mutex<VecDeque<RingLine>>,
}

impl LogRing {
    pub fn push(&self, level: &'static str, line: String) {
        let mut q = self.lines.lock().unwrap_or_else(|e| e.into_inner());
        if q.len() >= RING_CAP {
            q.pop_front();
        }
        q.push_back(RingLine { level, line });
    }

    pub fn snapshot(&self) -> Vec<RingLine> {
        self.lines
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }
}

/// One socket subscriber; `log_follow` connections also receive `LogLine`.
/// The channel carries pre-encoded NDJSON lines (responses ride the same
/// queue, so exactly one writer thread ever touches the socket).
pub struct Subscriber {
    pub id: u64,
    pub tx: SyncSender<String>,
    pub log_follow: bool,
}

/// Fan-out of push [`Notification`]s; delivery is best-effort (a full/closed
/// channel drops the event — a stalled client must never block the engine).
#[derive(Default)]
pub struct PushBus {
    subs: Mutex<Vec<Subscriber>>,
    next_id: AtomicU64,
}

impl PushBus {
    pub fn subscribe(&self, tx: SyncSender<String>, log_follow: bool) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        self.subs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Subscriber { id, tx, log_follow });
        id
    }

    pub fn set_log_follow(&self, id: u64, follow: bool) {
        let mut subs = self.subs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = subs.iter_mut().find(|s| s.id == id) {
            s.log_follow = follow;
        }
    }

    pub fn unsubscribe(&self, id: u64) {
        let mut subs = self.subs.lock().unwrap_or_else(|e| e.into_inner());
        subs.retain(|s| s.id != id);
    }

    /// Broadcast `event`, skipping `LogLine` for non-following subscribers.
    pub fn publish(&self, event: Event, payload: Option<serde_json::Value>) {
        let line = match encode(&Notification::new(event, payload)) {
            Ok(l) => l,
            Err(_) => return, // unserialisable payload is a bug, not a reason
                              // to block other subscribers
        };
        let mut subs = self.subs.lock().unwrap_or_else(|e| e.into_inner());
        let is_log = event == Event::LogLine;
        subs.retain(|s| {
            if is_log && !s.log_follow {
                return true; // keep, just skip delivery
            }
            // Err ⇒ the connection is gone → drop the subscriber (and its
            // writer thread, whose channel closes).
            match s.tx.try_send(line.clone()) {
                Ok(()) => true,
                Err(std::sync::mpsc::TrySendError::Full(_)) if is_log => true,
                Err(std::sync::mpsc::TrySendError::Full(_)) => false,
                Err(std::sync::mpsc::TrySendError::Disconnected(_)) => false,
            }
        });
    }

    pub fn subscriber_count(&self) -> usize {
        self.subs.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}

/// Render one log line the way `logging` would, for ring + push use.
pub(crate) fn render(level: LogLevel, cat: &str, msg: &str) -> (&'static str, String) {
    let name = match level {
        LogLevel::Error => "error",
        LogLevel::Warn => "warn",
        LogLevel::Info => "info",
        LogLevel::Debug => "debug",
    };
    (name, format!("{cat}: {msg}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::sync_channel;

    #[test]
    fn ring_keeps_last_cap_lines_in_order() {
        let r = LogRing::default();
        for i in 0..(RING_CAP + 50) {
            r.push("info", format!("line {i}"));
        }
        let snap = r.snapshot();
        assert_eq!(snap.len(), RING_CAP);
        assert_eq!(snap.first().unwrap().line, "line 50");
        assert_eq!(snap.last().unwrap().line, format!("line {}", RING_CAP + 49));
    }

    #[test]
    fn publish_skips_loglines_without_follow_and_drops_closed_subs() {
        let bus = PushBus::default();
        let (tx, rx) = sync_channel(8);
        let (tx2, rx2) = sync_channel(8);
        let plain = bus.subscribe(tx, false);
        bus.subscribe(tx2, true);

        bus.publish(
            Event::DeviceAttached,
            Some(serde_json::json!({"device_id": "x"})),
        );
        assert!(
            rx.try_recv()
                .unwrap()
                .contains(r#""event":"DeviceAttached""#)
        );
        assert!(
            rx2.try_recv()
                .unwrap()
                .contains(r#""event":"DeviceAttached""#)
        );

        bus.publish(
            Event::LogLine,
            Some(serde_json::json!({"level": "info", "line": "hi"})),
        );
        let rest: Vec<String> = rx.try_iter().collect();
        assert!(rest.is_empty()); // no follow → not delivered
        assert!(rx2.try_recv().unwrap().contains(r#""event":"LogLine""#));

        bus.set_log_follow(plain, true);
        bus.publish(Event::LogLine, None);
        assert!(rx.try_recv().is_ok());

        drop(rx); // simulate a gone peer
        bus.publish(Event::EngineStateChanged, None);
        assert_eq!(bus.subscriber_count(), 1);
    }
}
