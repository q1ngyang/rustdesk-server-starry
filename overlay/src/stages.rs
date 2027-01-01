//! Optional per-process diagnostic window. No wire values are serialized.
//! Counters reflect signalling events, never an inference about the winning path.
use once_cell::sync::Lazy;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, VecDeque},
    hash::{BuildHasher, RandomState},
    net::SocketAddr,
    sync::Mutex,
    time::{Duration, Instant},
};

const TTL: Duration = Duration::from_secs(30);
const CAP: usize = 128;
static ACTIVE: Lazy<bool> =
    Lazy::new(|| std::env::var("STARRY_STAGE_DIAGNOSTICS").as_deref() == Ok("true"));
static WINDOW: Lazy<Mutex<Window>> = Lazy::new(Default::default);

#[derive(Default)]
struct Window {
    salt: RandomState,
    next: u64,
    routes: VecDeque<(Instant, u64, u64)>,
    recent: VecDeque<(Instant, Value)>,
    totals: BTreeMap<&'static str, u64>,
}

impl Window {
    fn prune(&mut self) {
        while self.routes.front().is_some_and(|e| e.0.elapsed() >= TTL) {
            self.routes.pop_front();
        }
        while self.recent.front().is_some_and(|e| e.0.elapsed() >= TTL) {
            self.recent.pop_front();
        }
    }

    fn event(
        &mut self,
        route: Option<SocketAddr>,
        step: &'static str,
        begin: bool,
        detail: Option<(u64, i64)>,
    ) {
        self.prune();
        let now = Instant::now();
        let count = self.totals.entry(step).or_default();
        *count = count.saturating_add(1);
        let mut entry = json!({"phase":step,"at_ms":chrono::Utc::now().timestamp_millis()});
        if let Some(addr) = route {
            let key = self.salt.hash_one(hbb_common::try_into_v4(addr));
            if begin {
                self.next = self.next.wrapping_add(1);
                if self.routes.len() == CAP {
                    self.routes.pop_front();
                }
                self.routes.push_back((now, key, self.next));
            }
            if let Some((start, _, id)) = self.routes.iter().rev().find(|e| e.1 == key) {
                entry["attempt"] = json!(id);
                entry["elapsed_ms"] = json!(start.elapsed().as_millis());
            }
        }
        if let Some((generation, age)) = detail {
            entry["endpoint_revision"] = json!(generation);
            entry["heartbeat_age_ms"] = json!(age);
        }
        if self.recent.len() == CAP {
            self.recent.pop_front();
        }
        self.recent.push_back((now, entry));
    }

    fn snapshot(&mut self) -> Value {
        self.prune();
        json!({"totals":self.totals,"ttl_seconds":TTL.as_secs(),
            "recent":self.recent.iter().map(|e|&e.1).collect::<Vec<_>>()})
    }
}

pub(crate) fn record(
    route: Option<SocketAddr>,
    step: &'static str,
    begin: bool,
    detail: Option<(u64, i64)>,
) {
    if *ACTIVE {
        if let Ok(mut w) = WINDOW.try_lock() {
            w.event(route, step, begin, detail);
        }
    }
}

pub(crate) fn snapshot() -> Value {
    if !*ACTIVE {
        return Value::Null;
    }
    WINDOW.lock().map(|mut w| w.snapshot()).unwrap_or_default()
}

// HBBR is a separate process. Emit one bounded line per sampled close, without
// attaching the session UUID or guessing when the remote TCP stacks sent FIN.
pub fn relay_end(generation: u64, first: &'static str, reason: &'static str, elapsed: Duration) {
    if !*ACTIVE {
        return;
    }
    static LAST: Lazy<Mutex<Option<(Instant, u32)>>> = Lazy::new(Default::default);
    if let Ok(mut last) = LAST.try_lock() {
        let (at, used) = last.get_or_insert_with(|| (Instant::now(), 0));
        if at.elapsed() >= TTL {
            *at = Instant::now();
            *used = 0;
        }
        if *used < CAP as u32 {
            *used += 1;
            hbb_common::log::info!(
                "STARRY_RELAY_END first={} reason={} next=release_pair elapsed_ms={} generation={}",
                first,
                reason,
                elapsed.as_millis(),
                generation
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn window_is_ephemeral_correlated_and_redacted() {
        let mut w = Window::default();
        let addr = Some("192.0.2.10:3333".parse().unwrap());
        for _ in 0..300 {
            w.event(addr, "request", true, None);
        }
        w.event(addr, "dispatch", false, Some((2, 100)));
        let v = w.snapshot();
        assert_eq!(w.routes.len(), CAP);
        assert_eq!(v["recent"].as_array().unwrap().len(), CAP);
        assert_eq!(v["recent"][CAP - 1]["attempt"], 300);
        assert!(!v.to_string().contains("192.0.2"));
        for e in &mut w.recent {
            e.0 -= TTL;
        }
        for e in &mut w.routes {
            e.0 -= TTL;
        }
        assert_eq!(w.snapshot()["recent"], json!([]));
        assert!(w.routes.is_empty());
    }
}
