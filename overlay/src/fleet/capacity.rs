//! Final capacity check for an offer which already needs a relay.
//! Never adds a candidate or extends a path proof. Native punches and RTC
//! races must not pay an extra round trip to an otherwise unused relay.
use super::*;
use hbb_common::tokio::sync::{Mutex, Semaphore};
use std::sync::Arc;

const DEADLINE: Duration = Duration::from_millis(300);
static IN_FLIGHT: Semaphore = Semaphore::const_new(16);

#[derive(Default)]
pub(super) struct Checks {
    gate: Arc<Mutex<Budget>>,
    closed_at: Option<Instant>,
}

#[derive(Default)]
struct Budget {
    next: Option<Instant>,
    finished: Option<Instant>,
}

impl Budget {
    // Concurrent callers share the just-finished check. Permit a burst of
    // three and one further check per second per live member. Leave room
    // for regular health updates even during a burst of new sessions.
    fn claim(&mut self, queued: Instant, now: Instant) -> bool {
        if self.finished.is_some_and(|t| t >= queued) {
            return false;
        }
        let next = self.next.unwrap_or(now).max(now);
        if next.duration_since(now) > Duration::from_secs(2) {
            return false;
        }
        self.next = Some(next + Duration::from_secs(1));
        true
    }
}

struct Check {
    center: String,
    member: Member,
    gate: Arc<Mutex<Budget>>,
}

impl Live {
    fn prepare_check(&mut self, address: &str) -> Option<Check> {
        let current = self.current()?;
        let member = current
            .members
            .iter()
            .find(|m| m.address == address && m.available && !m.checking)?;
        let center = current.center_id.clone();
        let member = member.clone();
        let gate = self
            .checks
            .entry(member.id.clone())
            .or_default()
            .gate
            .clone();
        Some(Check {
            center,
            member,
            gate,
        })
    }

    fn close_if_current(&mut self, check: &Check, now: Instant) {
        let id = &check.member.id;
        if !self.current().is_some_and(|s| {
            s.center_id == check.center
                && s.member(id).is_some_and(|m| m.same_identity(&check.member))
        }) {
            return;
        }
        let Some(slot) = self.checks.get_mut(id) else {
            return;
        };
        if !Arc::ptr_eq(&slot.gate, &check.gate) {
            return;
        }
        let Some(obs) = self.health.get_mut(id) else {
            return;
        };
        // Both listeners share the worker session and bandwidth counters.
        // Gate::valid(true) also requires every condition of valid(false).
        // A closed native gate thus rules out both paths. An open one does
        // not imply WSS readiness and cannot reopen anything here.
        obs.native.admission = false;
        if let Some(ws) = &mut obs.wss {
            ws.admission = false;
        }
        slot.closed_at = Some(now);
        self.serial = self.serial.wrapping_add(1);
    }

    pub(super) fn record_periodic(&mut self, m: &Member, started: Instant, sample: Observation) {
        if !self
            .current()
            .and_then(|s| s.member(&m.id))
            .is_some_and(|a| m.same_identity(a))
        {
            return;
        }
        // Quality collection can finish after a more recent rejection.
        if self
            .checks
            .get(&m.id)
            .and_then(|x| x.closed_at)
            .is_some_and(|t| t >= started)
        {
            return;
        }
        self.health.insert(m.id.clone(), sample);
        self.serial = self.serial.wrapping_add(1);
    }
}

impl Check {
    async fn confirm(&self, live: &RwLock<Live>) {
        let queued = Instant::now();
        let mut budget = self.gate.lock().await;
        let Ok(_permit) = IN_FLIGHT.try_acquire() else {
            return;
        };
        if !budget.claim(queued, Instant::now()) {
            return;
        }
        if matches!(
            probe::exchange(&self.center, &self.member, false).await,
            Ok(false)
        ) {
            if let Ok(mut l) = live.write() {
                l.close_if_current(self, Instant::now());
            }
        }
        budget.finished = Some(Instant::now());
    }
}

pub(crate) fn needed(req: RelayRequirement, browser: bool, forced: bool, rtc_offer: bool) -> bool {
    !browser
        && (forced
            || match req {
                RelayRequirement::NativeOnly => false,
                RelayRequirement::WebSocketOnly => !rtc_offer,
                RelayRequirement::Mixed | RelayRequirement::MixedControllerWs => true,
            })
}

// Query the same read-only pool used for a dry run. Selecting an offer
// here would create a fictitious history row and pin a rejected address
// as the handshake winner before the actual decision.
pub(crate) fn preview(
    snapshot: &crate::relay_observer::RelayRuntimeSnapshot,
    a: IpAddr,
    b: IpAddr,
    req: RelayRequirement,
) -> Option<String> {
    if !snapshot.is_consistent() {
        return None;
    }
    snapshot.routing_pool(a, b, req, false).into_iter().next()
}

pub(crate) async fn review(needed: bool, a: IpAddr, b: IpAddr, req: RelayRequirement) {
    let Some(c) = CENTER.get().filter(|_| needed) else {
        return;
    };
    let deadline = tokio::time::Instant::now() + DEADLINE;
    // Only the preferred worker and at most one replacement. Re-evaluate
    // policy on a fresh snapshot after a rejection. Live selection still
    // happens exactly once in the caller for every path (including v1).
    let mut previous = None;
    for _ in 0..2 {
        let Some(address) = preview(&crate::relay_observer::snapshot(), a, b, req) else {
            break;
        };
        if previous.as_ref() == Some(&address) {
            break;
        }
        let Some(check) = c
            .live
            .write()
            .ok()
            .and_then(|mut l| l.prepare_check(&address))
        else {
            break;
        };
        if tokio::time::timeout_at(deadline, check.confirm(&c.live))
            .await
            .is_err()
        {
            break;
        }
        previous = Some(address);
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::ready_pool;
    use super::*;
    use RelayRequirement::{Mixed, MixedControllerWs, NativeOnly, WebSocketOnly};

    fn serving() -> (Live, Member, Observation) {
        let pool = ready_pool();
        let snap = pool.snapshot.unwrap();
        let node = snap.members[1].clone();
        let obs = pool.outcomes[&node.address].observation.clone().unwrap();
        let mut l = Live {
            data: Journal::default().advance(snap).unwrap(),
            deadline: Some(Instant::now() + Duration::from_secs(60)),
            ..Default::default()
        };
        l.record_periodic(&node, obs.at, obs.clone());
        (l, node, obs)
    }

    #[test]
    fn closed_capacity_overrides_old_open_path_proofs_until_a_new_periodic_check() {
        let (mut live, worker, open) = serving();
        let plan = live.prepare_check(&worker.address).unwrap();
        let start = open.at;
        let closed = start + Duration::from_millis(1);
        let serial = live.serial;
        live.close_if_current(&plan, closed);
        assert_eq!(live.serial, serial + 1);
        for prior in [start, closed] {
            live.record_periodic(&worker, prior, open.clone());
            let obs = live.health[&worker.id].clone();
            assert_eq!((obs.at, obs.wall), (open.at, open.wall));
            let state = Status {
                observation: Some(obs),
                excluded: None,
            };
            for req in [NativeOnly, WebSocketOnly, Mixed, MixedControllerWs] {
                assert_eq!(state.reason(req), Some("admission_closed"));
            }
        }
        assert_eq!(live.serial, serial + 1);
        let stamp = closed + Duration::from_millis(1);
        live.record_periodic(&worker, stamp, Observation { at: stamp, ..open });
        let obs = &live.health[&worker.id];
        assert!(obs.native.admission && obs.wss.unwrap().admission);
        assert_eq!(live.serial, serial + 2);
    }

    #[test]
    fn delayed_confirmation_cannot_change_a_replacement_or_an_expired_lease() {
        let (mut live, worker, open) = serving();
        let previous = live.prepare_check(&worker.address).unwrap();
        let mut next = live.current().unwrap().clone();
        let new = &mut next.members[1];
        new.generation += 1;
        let new = new.clone();
        live.retain_members(&next);
        live.data.current = Some(next);
        assert!(live.checks.is_empty() && live.health.is_empty());
        live.record_periodic(&new, Instant::now(), open.clone());
        let replacement = live.prepare_check(&new.address).unwrap();
        let serial = live.serial;
        live.close_if_current(&previous, Instant::now());
        live.record_periodic(
            &worker,
            Instant::now(),
            Observation {
                native: probe::PathState {
                    admission: false,
                    ..open.native
                },
                ..open
            },
        );
        live.deadline = None;
        assert!(live.prepare_check(&new.address).is_none());
        live.close_if_current(&replacement, Instant::now());
        assert_eq!(live.serial, serial);
        assert!(live.health[&new.id].native.admission);
    }

    #[test]
    fn recheck_budget_coalesces_concurrent_requests_and_limits_bursts() {
        let mut budget = Budget::default();
        let start = Instant::now();
        assert!(budget.claim(start, start));
        budget.finished = Some(start + Duration::from_millis(10));
        let queued = start + Duration::from_millis(1);
        let now = start + Duration::from_millis(15);
        assert!(!budget.claim(queued, now));
        assert!(budget.claim(now, now));
        assert!(budget.claim(now, now));
        assert!(!budget.claim(now, now));
        let refill = start + Duration::from_secs(1);
        assert!(budget.claim(refill, refill));
        assert!(!budget.claim(refill, refill));
    }

    #[test]
    fn do_not_delay_punches_direct_ice_or_browser_static_routes() {
        assert!(!needed(NativeOnly, false, false, false));
        assert!(!needed(WebSocketOnly, false, false, true));
        assert!(needed(WebSocketOnly, false, false, false));
        for req in [NativeOnly, WebSocketOnly, Mixed, MixedControllerWs] {
            assert!(needed(req, false, true, true));
            assert!(!needed(req, true, true, false));
        }
        assert!(needed(Mixed, false, false, true));
        assert!(needed(MixedControllerWs, false, false, true));
        let (mut live, _, _) = serving();
        assert!(live.prepare_check("static.test:21117").is_none());
        assert!(live.checks.is_empty());
    }
}
