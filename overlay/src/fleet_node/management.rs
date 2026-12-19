use super::*;
use chrono::DateTime;

#[derive(Serialize, Deserialize, Default)]
pub(super) struct Management {
    pub(super) limits: Option<Limits>,
    pub(super) draining: bool,
    pub(super) maintenance_until: i64,
    #[serde(default)]
    pub(super) stopped: bool,
    #[serde(default)]
    pub(super) selected: String,
    #[serde(default)]
    pub(super) selected_digest: String,
    #[serde(default)]
    pub(super) previous: String,
    #[serde(default)]
    pub(super) previous_digest: String,
    #[serde(default)]
    pub(super) recovery: String,
    #[serde(default)]
    pub(super) detail: Option<Value>,
    #[serde(default)]
    pub(super) receipt_v2: bool,
    completed: Vec<String>,
    receipt: Option<Value>,
    #[serde(default)]
    receipt_deadline: i64,
}

#[derive(Deserialize)]
pub(super) struct Command {
    id: String,
    state: String,
    action: String,
    expires_at: String,
    until: Option<String>,
    version: Option<String>,
    max_sessions: Option<usize>,
    bandwidth_mbps: Option<usize>,
    single_mbps: Option<usize>,
    #[serde(flatten)]
    extra: std::collections::BTreeMap<String, Value>,
}

impl Management {
    #[cfg(target_os = "linux")]
    pub(super) fn failed_selection(&mut self, reason: &str) {
        self.draining = true;
        self.recovery = reason.to_owned();
        if let Some(r) = &mut self.receipt {
            if self
                .detail
                .as_ref()
                .is_some_and(|d| d["action"] == "upgrade")
            {
                r["ok"] = json!(false);
                r["reason"] = json!(reason);
            }
        }
    }
    // Never let a negotiation-only v1 exchange acknowledge a v2-only
    // receipt. In particular this preserves the interrupted-command record.
    pub(super) fn sent_receipt(&self, v2: bool) -> bool {
        v2 || !self.receipt_v2
    }

    pub(super) fn on_boot(&mut self) {
        if let (Some(detail), Some(receipt)) = (&mut self.detail, &mut self.receipt) {
            if detail["action"] == "upgrade_check" && receipt["ok"] == true {
                detail.as_object_mut().unwrap().remove("valid_until");
                receipt["ok"] = json!(false);
                receipt["reason"] = json!("CHECK_REQUIRED");
            }
        }
    }

    pub(super) fn acknowledged(&mut self) {
        self.receipt_v2 = false;
        self.detail = None;
        self.receipt = None;
        self.receipt_deadline = 0;
    }

    pub(super) fn prune_receipt(&mut self, now: i64) {
        if self.receipt_deadline <= now {
            self.acknowledged();
        }
    }

    fn reserve(&mut self, id: &str, deadline: i64) {
        self.completed.push(id.to_owned());
        if self.completed.len() > 512 {
            self.completed.remove(0);
        }
        self.detail = None;
        self.receipt_deadline = deadline;
        self.receipt = Some(json!({"id": id, "ok": false, "reason": "INTERRUPTED"}));
    }
}

pub(super) fn allowed(feature: &str) -> bool {
    env::var("STARRY_FLEET_ALLOW")
        .unwrap_or_default()
        .split(',')
        .any(|s| s.trim() == feature)
}

fn seconds(s: &str) -> i64 {
    DateTime::parse_from_rfc3339(s).map_or(0, |v| v.timestamp())
}

impl Reporter {
    pub(super) fn configure(&mut self, reply: &Reply) -> ResultType<()> {
        let features = &reply.features;
        ensure!(
            features.len() <= 9
                && features.iter().any(|s| s == "native")
                && features.iter().any(|s| s == "metrics"),
            "missing mandatory Fleet feature"
        );
        ensure!(
            self.features.is_empty() || self.features == *features,
            "Fleet features changed, re-pair required"
        );
        if !self.checks.is_empty() {
            return Ok(());
        }
        self.features = features.clone();
        for (idx, name) in features.iter().enumerate() {
            ensure!(
                safe_label(name) && !features[..idx].contains(name),
                "invalid Fleet feature"
            );
            let reason = match name.as_str() {
                "native" if !valid_address(&reply.address) => "BAD_NATIVE_ADDRESS",
                "wss" if !valid_wss(&reply.wss_url) => "BAD_WSS_URL",
                "metrics" | "native" | "wss" => "",
                "limits" | "drain" | "logs" if allowed(name) => "",
                "system" if allowed(name) => {
                    if self.diagnostics.system(&self.dir).is_some() {
                        ""
                    } else {
                        "SYSTEM_DATA_UNAVAILABLE"
                    }
                }
                #[cfg(target_os = "linux")]
                "service" if allowed(name) && self.supervisor.is_some() => "",
                #[cfg(target_os = "linux")]
                "upgrade" if allowed(name) && self.supervisor.is_some() => {
                    if supervisor::upgrade_capable() {
                        ""
                    } else {
                        "UPGRADE_ALLOWLIST_MISSING"
                    }
                }
                "service" | "upgrade" => "SERVICE_HELPER_MISSING",
                _ => "LOCAL_PERMISSION_REQUIRED",
            };
            if !reason.is_empty() {
                log::error!("Fleet feature {name} failed ({reason}). Check local STARRY_FLEET_ALLOW, address or helper, then re-pair.");
            }
            self.checks.push(Check {
                feature: name.clone(),
                ok: reason.is_empty(),
                reason: reason.into(),
            });
        }
        Ok(())
    }

    pub(super) fn enrich(&mut self, body: &mut Value, metrics: Metrics, online: bool) {
        if allowed("logs") && self.features.iter().any(|f| f == "logs") {
            self.diagnostics
                .sample(metrics, online, admitting(false) && !metrics.draining);
        }
        if online && allowed("system") && self.features.iter().any(|f| f == "system") {
            if let Some(Value::Object(values)) = self.diagnostics.system(&self.dir) {
                if let Some(sample) = body["sample"].as_object_mut() {
                    sample.extend(values);
                }
            }
        }
        if self.state.management.sent_receipt(self.v2) {
            if let Some(receipt) = &self.state.management.receipt {
                body["receipt"] = receipt.clone();
            }
        }
    }

    pub(super) fn command(&mut self, node: &Node, cmd: Command) -> ResultType<bool> {
        ensure!(
            cmd.id.len() == 36 && Uuid::parse_str(&cmd.id).is_ok(),
            "invalid command ID"
        );
        if self.state.management.completed.contains(&cmd.id) {
            return Ok(false);
        }
        // Reserve the ID before an irreversible operation. A crash between
        // this write and result persistence returns a negative receipt,
        // never a duplicate stop, restart, or install.
        let expires = seconds(&cmd.expires_at);
        self.state
            .management
            .reserve(&cmd.id, expires.min(unix_time() + 390));
        let target = cmd.version.as_deref().unwrap_or_default();
        let release = target.strip_prefix('v').unwrap_or(target);
        let upgrade = matches!(cmd.action.as_str(), "upgrade" | "upgrade_check");
        self.state.management.receipt_v2 = upgrade && self.v2;
        if upgrade {
            let mut detail = json!({"id":cmd.id,"action":cmd.action,"generation":node.id.generation,
                "before_process_id":self.process_id});
            #[cfg(target_os = "linux")]
            if supervisor::valid_version(release) {
                detail["version"] = json!(release);
            }
            self.state.management.detail = Some(detail);
        }
        persist(&self.dir, &self.state)?;
        #[cfg(target_os = "linux")]
        let finalizer = final_meter::Finalizer::new(self);
        let m = &mut self.state.management;
        let mut lines = vec![];
        let now = unix_time();
        let permitted = |name| allowed(name) && self.features.iter().any(|s| s == name);
        let reason = if cmd.state != "pending" || expires <= now || expires > now + 390 {
            "COMMAND_EXPIRED"
        } else {
            match cmd.action.as_str() {
                "drain" | "resume" if permitted("drain") => {
                    m.draining = cmd.action == "drain";
                    m.maintenance_until = 0;
                    ""
                }
                "maintenance" if permitted("drain") => {
                    let until = seconds(cmd.until.as_deref().unwrap_or_default());
                    if until > now && until - now <= 366 * 86400 + 90 {
                        m.draining = false;
                        m.maintenance_until = until;
                        ""
                    } else {
                        "BAD_MAINTENANCE_WINDOW"
                    }
                }
                "limits" if permitted("limits") => {
                    let limits = Limits {
                        max_sessions: cmd.max_sessions.unwrap_or_default(),
                        single_mbps: cmd.single_mbps.unwrap_or_default(),
                        bandwidth_mbps: cmd.bandwidth_mbps.unwrap_or_default(),
                    };
                    if limits.valid() {
                        m.limits = Some(limits);
                        ""
                    } else {
                        "BAD_LIMITS"
                    }
                }
                "logs" if permitted("logs") => {
                    lines = self.diagnostics.snapshot();
                    ""
                }
                #[cfg(target_os = "linux")]
                "start" | "stop" | "restart" if permitted("service") => self
                    .supervisor
                    .as_mut()
                    .map_or("SERVICE_HELPER_MISSING", |s| {
                        s.apply(node, m, &cmd.action, "", None, finalizer.as_ref())
                    }),
                #[cfg(target_os = "linux")]
                "upgrade_check"
                    if self.v2
                        && permitted("upgrade")
                        && permitted("drain")
                        && backend() == "approved_worker" =>
                {
                    self.checked = None;
                    if !cmd.extra.is_empty()
                        || cmd.until.is_some()
                        || cmd.max_sessions.is_some()
                        || cmd.bandwidth_mbps.is_some()
                        || cmd.single_mbps.is_some()
                    {
                        "INVALID_CHECK"
                    } else if let Some(s) = &self.supervisor {
                        match s.preflight(m, release) {
                            Err(reason) => reason,
                            Ok(digest) => {
                                let until = expires.min(now + 60);
                                if let Some(detail) = &mut m.detail {
                                    detail["valid_until"] = json!(until);
                                }
                                self.checked = Some(Preflight {
                                    version: release.to_owned(),
                                    process: self.process_id.clone(),
                                    digest,
                                    until,
                                    deadline: boot_ms().saturating_add(60_000),
                                });
                                ""
                            }
                        }
                    } else {
                        "SERVICE_HELPER_MISSING"
                    }
                }
                #[cfg(target_os = "linux")]
                "upgrade"
                    if permitted("upgrade")
                        && permitted("drain")
                        && backend() == "approved_worker" =>
                {
                    self.supervisor
                        .as_mut()
                        .map_or("SERVICE_HELPER_MISSING", |s| {
                            let checked = self.checked.take();
                            let pin = checked
                                .as_ref()
                                .filter(|c| {
                                    c.version == release
                                        && c.until > now
                                        && c.deadline > boot_ms()
                                        && s.process() == Some(c.process.as_str())
                                })
                                .map(|c| c.digest.as_str());
                            if self.v2 && pin.is_none() {
                                return "CHECK_REQUIRED";
                            }
                            s.apply(node, m, "upgrade", target, pin, finalizer.as_ref())
                        })
                }
                _ => "ACTION_NOT_ALLOWED",
            }
        };
        let mut receipt = json!({"id": cmd.id, "ok": reason.is_empty(), "reason": reason});
        if !lines.is_empty() {
            receipt["lines"] = json!(lines);
        }
        #[cfg(target_os = "linux")]
        if let Some(detail) = &mut m.detail {
            if let Some(id) = self.supervisor.as_ref().and_then(|s| s.process()) {
                detail["after_process_id"] = json!(id);
            }
        }
        m.receipt = Some(receipt);
        Ok(true)
    }
}

pub(super) fn valid_address(addr: &str) -> bool {
    let Ok(url) = url::Url::parse(&format!("tcp://{addr}")) else {
        return false;
    };
    url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && url.has_host()
        && url.path().is_empty()
        && url.port().is_some_and(|port| port > 0)
}

pub(super) fn valid_wss(addr: &str) -> bool {
    url::Url::parse(addr).is_ok_and(|u| {
        u.scheme() == "wss"
            && u.has_host()
            && u.path() == "/ws/relay"
            && u.username().is_empty()
            && u.password().is_none()
            && u.query().is_none()
            && u.fragment().is_none()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reboot_preserves_failed_receipt_but_invalidates_check() {
        let mut m = Management::default();
        m.reserve("test", 100);
        m.receipt_v2 = true;
        m.detail = Some(json!({"action":"upgrade_check","valid_until":95}));
        m.receipt = Some(json!({"id":"test","ok":true,"reason":""}));
        let mut m: Management = serde_json::from_slice(&serde_json::to_vec(&m).unwrap()).unwrap();
        m.on_boot();
        assert!(!m.sent_receipt(false) && m.sent_receipt(true));
        assert_eq!(m.receipt.as_ref().unwrap()["reason"], "CHECK_REQUIRED");
        assert!(m.detail.as_ref().unwrap().get("valid_until").is_none());
        m.prune_receipt(101);
        assert!(m.detail.is_none() && m.sent_receipt(false));
    }

    #[test]
    fn interrupted_action_is_not_replayed_and_expired_receipt_is_pruned() {
        let mut state = Management::default();
        let id = Uuid::new_v4().to_string();
        state.reserve(&id, 1000);
        let bytes = serde_json::to_vec(&state).unwrap();
        let mut restored: Management = serde_json::from_slice(&bytes).unwrap();
        assert!(restored.completed.contains(&id));
        restored.prune_receipt(999);
        assert_eq!(restored.receipt.as_ref().unwrap()["reason"], "INTERRUPTED");
        restored.prune_receipt(1000);
        assert!(restored.receipt.is_none());
        assert!(restored.completed.contains(&id));
    }
}
