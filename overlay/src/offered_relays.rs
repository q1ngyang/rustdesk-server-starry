// A retry can arrive on a fresh controller socket. Keep each short-lived
// choice scoped to the target registration and both signaling transports.
use std::{
    collections::{BTreeSet, HashMap},
    net::{IpAddr, SocketAddr},
    time::{Duration, Instant},
};

const RETRY_WINDOW: Duration = Duration::from_secs(30);
const MAX_OFFERS: usize = 4096;

#[derive(Clone, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) struct Scope {
    pub source: IpAddr,
    pub target: IpAddr,
    pub target_route: SocketAddr,
    pub controller_ws: bool,
    pub target_ws: bool,
    pub id: String,
}

struct Choice {
    offered: Instant,
    generation: u64,
    relay: String,
}

#[derive(Default)]
pub(crate) struct Offers {
    choices: HashMap<Scope, Choice>,
    expiry: BTreeSet<(Instant, Scope)>,
}

impl Offers {
    fn remove_oldest(&mut self) {
        if let Some((_, scope)) = self.expiry.pop_first() {
            self.choices.remove(&scope);
        }
    }

    pub fn select(
        &mut self,
        scope: Scope,
        generation: u64,
        eligible: &[String],
        geo: Option<&str>,
        now: Instant,
        pick: impl FnOnce() -> String,
    ) -> String {
        while self
            .expiry
            .first()
            .is_some_and(|(at, _)| now.saturating_duration_since(*at) >= RETRY_WINDOW)
        {
            self.remove_oldest();
        }
        if let Some(old) = self.choices.get(&scope) {
            if old.generation == generation
                && geo.is_none_or(|required| required == old.relay)
                && eligible.contains(&old.relay)
            {
                return old.relay.clone();
            }
            self.expiry.remove(&(old.offered, scope.clone()));
            self.choices.remove(&scope);
        }
        let relay = geo.map_or_else(pick, str::to_owned);
        if scope.id.len() <= 128 && !relay.is_empty() {
            if self.choices.len() == MAX_OFFERS {
                self.remove_oldest();
            }
            self.expiry.insert((now, scope.clone()));
            self.choices.insert(
                scope,
                Choice {
                    offered: now,
                    generation,
                    relay: relay.clone(),
                },
            );
        }
        relay
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> Scope {
        Scope {
            source: [192, 0, 2, 1].into(),
            target: [192, 0, 2, 2].into(),
            target_route: ([192, 0, 2, 2], 30000).into(),
            controller_ws: true,
            target_ws: false,
            id: "desktop".into(),
        }
    }

    #[test]
    fn retries_keep_the_original_endpoint_until_expiry() {
        let mut offers = Offers::default();
        let now = Instant::now();
        let relays = ["a".into(), "b".into()];
        assert_eq!(
            offers.select(scope(), 1, &relays, None, now, || "a".into()),
            "a"
        );
        assert_eq!(
            offers.select(
                scope(),
                1,
                &relays,
                None,
                now + Duration::from_secs(29),
                || panic!("rotated again")
            ),
            "a"
        );
        assert_eq!(
            offers.select(scope(), 1, &relays, None, now + RETRY_WINDOW, || "b".into()),
            "b"
        );
    }

    #[test]
    fn different_routes_and_transports_cannot_reuse_the_choice() {
        let now = Instant::now();
        let mut offers = Offers::default();
        let relays = ["a".into(), "b".into()];
        offers.select(scope(), 1, &relays, None, now, || "a".into());
        for other in [
            Scope {
                id: "another".into(),
                ..scope()
            },
            Scope {
                source: [192, 0, 2, 3].into(),
                ..scope()
            },
            Scope {
                target: [192, 0, 2, 4].into(),
                ..scope()
            },
            Scope {
                target_route: ([192, 0, 2, 2], 30001).into(),
                ..scope()
            },
            Scope {
                controller_ws: false,
                target_ws: true,
                ..scope()
            },
            Scope {
                controller_ws: false,
                ..scope()
            },
            Scope {
                target_ws: true,
                ..scope()
            },
        ] {
            assert_eq!(
                offers.select(other, 1, &relays, None, now, || "b".into()),
                "b"
            );
        }
    }

    #[test]
    fn current_health_geo_and_generation_take_precedence() {
        let now = Instant::now();
        let mut offers = Offers::default();
        let relays = ["a".into(), "b".into()];
        offers.select(scope(), 1, &relays, None, now, || "a".into());
        assert_eq!(
            offers.select(scope(), 1, &relays[1..], None, now, || "b".into()),
            "b"
        );
        assert_eq!(
            offers.select(scope(), 1, &relays, Some("a"), now, || panic!(
                "ignored GEO"
            )),
            "a"
        );
        assert_eq!(
            offers.select(scope(), 2, &relays, None, now, || "b".into()),
            "b"
        );
        assert_eq!(offers.expiry.len(), 1);
    }

    #[test]
    fn capacity_is_bounded() {
        let now = Instant::now();
        let mut offers = Offers::default();
        let relays = ["a".into()];
        for i in 0..=MAX_OFFERS {
            offers.select(
                Scope {
                    id: i.to_string(),
                    ..scope()
                },
                1,
                &relays,
                None,
                now + Duration::from_millis(i as u64),
                || "a".into(),
            );
        }
        assert_eq!(offers.choices.len(), MAX_OFFERS);
        assert_eq!(offers.expiry.len(), MAX_OFFERS);
        assert!(!offers.choices.contains_key(&Scope {
            id: "0".into(),
            ..scope()
        }));
    }
}
