//! Optional non-secret enrollment constraints and private local observations.
//! Neither this file nor the report can grant any host permission.
use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Binding {
    format: u8,
    origin: String,
    center_id: String,
    node_id: String,
    generation: u64,
    address: String,
    #[serde(default)]
    wss_url: String,
    features: Vec<String>,
}

impl Binding {
    pub(super) fn read(origin: &str, code: &str) -> ResultType<Option<Self>> {
        let Some(path) = env::var_os("STARRY_FLEET_BINDING_FILE") else {
            return Ok(None);
        };
        let b: Self = serde_json::from_slice(&read_small(Path::new(&path), 4096)?)
            .map_err(|_| anyhow!("BINDING_MISMATCH"))?;
        ensure!(
            b.format == 1
                && b.origin == origin
                && management::valid_address(&b.address)
                && (b.wss_url.is_empty() || management::valid_wss(&b.wss_url)),
            "BINDING_MISMATCH"
        );
        if !code.is_empty() {
            b.check_id(&parse_code(code)?)?;
        }
        b.check_features()?;
        Ok(Some(b))
    }

    pub(super) fn check_id(&self, id: &Identity) -> ResultType<()> {
        ensure!(
            self.center_id == id.center_id
                && self.node_id == id.node_id
                && self.generation == id.generation,
            "BINDING_MISMATCH"
        );
        Ok(())
    }

    fn check_features(&self) -> ResultType<()> {
        let has = |name| self.features.iter().any(|f| f == name);
        ensure!(
            has("native")
                && has("metrics")
                && has("wss") == !self.wss_url.is_empty()
                && self.features.len() <= 9,
            "FEATURE_MISMATCH"
        );
        for (i, name) in self.features.iter().enumerate() {
            ensure!(
                !self.features[..i].contains(name)
                    && match name.as_str() {
                        "native" | "metrics" | "wss" => true,
                        "system" | "service" | "drain" | "logs" | "limits" | "upgrade" =>
                            management::allowed(name),
                        _ => false,
                    },
                "FEATURE_MISMATCH"
            );
        }
        Ok(())
    }

    pub(super) fn check_reply(&self, r: &Reply) -> ResultType<()> {
        ensure!(
            r.address == self.address && r.wss_url == self.wss_url,
            "BINDING_MISMATCH"
        );
        ensure!(
            r.features.len() == self.features.len()
                && self.features.iter().all(|f| r.features.contains(f)),
            "FEATURE_MISMATCH"
        );
        Ok(())
    }
}

impl Reporter {
    /// Optional private runtime directory, ideally tmpfs. No write on lightweight
    /// installations unless the operator explicitly requests an observation file.
    pub(super) fn observe(&self, failure: Option<&str>) {
        let Some(dir) = env::var_os("STARRY_FLEET_STATUS_DIR") else {
            return;
        };
        let m = &self.state.management;
        let current = self.last_metrics;
        let now = unix_time();
        let reason = failure.unwrap_or_else(|| {
            if !self.state.paired {
                "PENDING_PAIR"
            } else if self.checks.iter().any(|c| !c.ok) {
                "FEATURE_MISMATCH"
            } else if m.stopped {
                "STOPPED"
            } else if m.draining || m.maintenance_until > now {
                "DRAINING"
            } else if current.is_none() {
                "WORKER_UNAVAILABLE"
            } else if !admitting(false) {
                "PENDING_CENTER"
            } else if current.is_some_and(|s| s.sessions >= s.limits.max_sessions) {
                "FULL"
            } else {
                "READY_LOCAL"
            }
        });
        let lease = NODE
            .get()
            .and_then(|n| n.gate.read().ok()?.until)
            .map(|end| now + (end.saturating_sub(boot_ms()) / 1000) as i64);
        let value = json!({"format":1,"source":"fleet_node","observed_at":now,
            "sampled_at":self.sampled_at,"stale_after":self.sampled_at.map(|t|t+45),
            "generation":self.state.identity.generation,"bound":self.state.paired,
            "supervised":supervising(),"worker_online":current.is_some() && !m.stopped,
            "reason":reason,"retryable":matches!(reason,"REPORT_TIMEOUT"|"PENDING_CENTER"|"WORKER_UNAVAILABLE"|"FULL"|"FINAL_PENDING"),
            "lease_until":lease,"draining":m.draining,"stopped":m.stopped,
            "sample_sessions":current.map(|s|s.sessions),"center_eligible":Value::Null,
            "features":self.features,"checks":self.checks,"last_report_at":self.last_report_at,
            "final_meter":self.final_status});
        if write_private(Path::new(&dir), "status.json", &value).is_err() {
            log::warn!("Fleet local status write failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn binding_does_not_approve_features_or_accept_other_generations() {
        let id = parse_code(
            "12345678-1234-1234-1234-123456789abc.99887766-0000-1111-2222-444455556666.1.test-only",
        )
        .unwrap();
        let mut b = Binding {
            format: 1,
            origin: "https://center.test".into(),
            center_id: id.center_id.clone(),
            node_id: id.node_id.clone(),
            generation: 1,
            address: "relay.test:21117".into(),
            wss_url: String::new(),
            features: vec!["native".into(), "metrics".into()],
        };
        b.check_id(&id).unwrap();
        b.check_features().unwrap();
        b.generation = 2;
        assert!(b.check_id(&id).is_err());
        b.features.push("wss".into());
        assert!(b.check_features().is_err());
        b.features.pop();
        b.features.push("unknown".into());
        assert!(b.check_features().is_err());
    }
}
