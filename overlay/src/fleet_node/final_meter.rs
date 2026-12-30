//! A single durable closing sample for the previous process. This
//! outbox never carries a pairing code, private key, lease or operation.
use super::*;
use std::sync::atomic::AtomicBool;

pub(super) const HEADER: &str = "X-Starry-Fleet-Final";
pub(super) const SUPERVISED: &str = "supervised-closing.json";
pub(super) fn requested() -> bool {
    supervising() && env::var("STARRY_FLEET_FINAL_METER").as_deref() == Ok("1")
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Ack {
    process_id: String,
    sequence: u64,
    rx_bytes: u64,
    tx_bytes: u64,
}

const NAME: &str = "closing.json";
static EXIT: OnceCell<Exit> = OnceCell::new();

struct Exit {
    _lock: File,
    was_active: AtomicBool,
    dir: PathBuf,
    origin: String,
    process: String,
    public: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Closing {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    supervised: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    rejected: bool,
    identity: Identity,
    public: String,
    process: String,
    version: String,
    sequence: u64,
    reserved: u64,
    rx: u64,
    tx: u64,
}

pub(super) fn install(r: &Reporter) -> ResultType<()> {
    if requested() || (backend() == "external_image" && !supervising()) {
        EXIT.set(Exit {
            _lock: r._lock.try_clone()?,
            was_active: AtomicBool::new(false),
            dir: r.dir.clone(),
            origin: r.state.origin.clone(),
            process: r.process_id.clone(),
            public: r.public_key.clone(),
        })
        .map_err(|_| anyhow!("duplicate Fleet meter"))?;
    }
    Ok(())
}

pub(super) fn confirmed_active() {
    if let Some(exit) = EXIT.get() {
        exit.was_active.store(true, Ordering::Relaxed);
    }
}

impl Closing {
    fn name(&self) -> &'static str {
        if self.supervised {
            SUPERVISED
        } else {
            NAME
        }
    }

    fn acknowledged(&self, reply: &Reply) -> bool {
        !self.supervised
            || (reply.supports_final
                && reply.final_ack.as_ref().is_some_and(|a| {
                    a.process_id == self.process
                        && a.sequence == self.sequence
                        && a.rx_bytes == self.rx
                        && a.tx_bytes == self.tx
                }))
    }

    fn matches(&self, state: &Stored, public: &str) -> bool {
        state.paired && self.identity == state.identity && self.public == public
            && self.sequence > 0 && self.sequence <= self.reserved
            // Outbox is fsynced before node.json. A crash between the two
            // writes can leave exactly one uncommitted reservation.
            && (self.reserved == state.counter || state.counter.checked_add(1) == Some(self.reserved))
    }

    async fn send(
        &mut self,
        dir: &Path,
        state: &mut Stored,
        client: &reqwest::Client,
        n: &Node,
    ) -> ResultType<()> {
        ensure!(
            !self.rejected && (!self.supervised || requested()),
            "final sample held"
        );
        ensure!(state.counter < i64::MAX as u64, "Fleet counter exhausted");
        self.reserved = state.counter + 1;
        write_private(dir, self.name(), self)?;
        state.counter = self.reserved;
        persist(dir, state)?;
        let mut report = json!({
            "center_id": self.identity.center_id, "node_id": self.identity.node_id,
            "generation": self.identity.generation, "public_key": self.public,
            "counter": self.reserved, "version": self.version, "timestamp": unix_time(),
            "draining": true,
            "sample": {"online": true, "process_id": self.process, "sequence": self.sequence,
                "rx_bytes": self.rx, "tx_bytes": self.tx, "bandwidth_bps": 0, "sessions": 0}
        });
        if self.supervised {
            report["final_meter"] = json!(1);
        }
        let body = serde_json::to_vec(&report)?;
        ensure!(body.len() <= BODY_LIMIT, "Fleet final sample too large");
        // Deliberately never call accept(): no gate, operations, permission
        // or persistent drain changes can come from this response.
        match Reporter::exchange(client, &state.origin, false, n, body).await? {
            Exchange::Reply(reply, _)
                if reply.node_id == n.id.node_id
                    && reply.generation == n.id.generation
                    && reply.state == "active"
                    && key32(&reply.server_key)
                    && state.server_key == reply.server_key
                    && reply.lease_seconds <= LEASE_MAX
                    && self.acknowledged(&reply) =>
            {
                fs::remove_file(dir.join(self.name()))?;
                #[cfg(unix)]
                File::open(dir)?.sync_all()?;
                if self.supervised {
                    log::info!("Fleet final sample acknowledged");
                } else {
                    log::info!("Fleet final report accepted, exact final ACK unsupported");
                }
                Ok(())
            }
            Exchange::Rejected | Exchange::Conflict if self.supervised => {
                self.rejected = true;
                write_private(dir, self.name(), self)?;
                Err(anyhow!("final sample rejected"))
            }
            _ => Err(anyhow!("Fleet final sample unconfirmed")),
        }
    }
}

pub(super) async fn replay(r: &mut Reporter, n: &Node) -> ResultType<()> {
    for name in [SUPERVISED, NAME] {
        let path = r.dir.join(name);
        if !path.try_exists()? {
            continue;
        }
        ensure!(path.symlink_metadata()?.is_file(), "invalid Fleet outbox");
        let mut last: Closing = serde_json::from_slice(&read_small(&path, 4096)?)?;
        ensure!(last.name() == name, "invalid outbox type");
        if last.identity.center_id == n.id.center_id
            && last.identity.node_id == n.id.node_id
            && last.identity.generation < n.id.generation
        {
            // Explicit re-pair may supersede revoked work. Preserve it for audit.
            fs::rename(
                &path,
                r.dir
                    .join(format!("retired-{}-{}", last.identity.generation, name)),
            )?;
            continue;
        }
        ensure!(
            last.matches(&r.state, &r.public_key),
            "stale or foreign Fleet outbox"
        );
        if last.supervised {
            r.final_status = if last.rejected { "REJECTED" } else { "PENDING" };
        }
        last.send(&r.dir, &mut r.state, &r.client, n).await?;
        if last.supervised {
            r.final_status = "CONFIRMED";
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub(super) struct Finalizer {
    dir: PathBuf,
    public: String,
    counter: u64,
    id: Identity,
}

#[cfg(target_os = "linux")]
impl Finalizer {
    pub(super) fn new(r: &Reporter) -> Option<Self> {
        let id = &r.state.identity;
        (r.supports_final && r.state.paired && requested()).then(|| Self {
            dir: r.dir.clone(),
            public: r.public_key.clone(),
            counter: r.state.counter,
            id: Identity {
                center_id: id.center_id.clone(),
                node_id: id.node_id.clone(),
                generation: id.generation,
            },
        })
    }

    pub(super) fn store(&self, status: &supervisor::Status) -> ResultType<()> {
        ensure!(
            status.metrics.sessions == 0
                && !self.dir.join(SUPERVISED).try_exists()?
                && !self.dir.join(NAME).try_exists()?
                && self.counter < i64::MAX as u64,
            "unsafe final handoff"
        );
        let last = Closing {
            supervised: true,
            rejected: false,
            identity: Identity {
                center_id: self.id.center_id.clone(),
                node_id: self.id.node_id.clone(),
                generation: self.id.generation,
            },
            public: self.public.clone(),
            process: status.process_id.clone(),
            version: status.version.clone(),
            sequence: self.counter + 1,
            reserved: self.counter + 1,
            rx: status.rx,
            tx: status.tx,
        };
        write_private(&self.dir, SUPERVISED, &last)
    }
}

// Tokio cancels the reporter before the worker handle is dropped. Close its
// gate synchronously and read the old counters while the child still exists.
#[cfg(target_os = "linux")]
impl Drop for Reporter {
    fn drop(&mut self) {
        let (Some(f), Some(n)) = (Finalizer::new(self), NODE.get()) else {
            return;
        };
        let Some(supervisor) = self.supervisor.as_mut() else {
            return;
        };
        if self.state.management.stopped || self.dir.join(SUPERVISED).exists() {
            return;
        }
        n.close();
        self.final_status = match supervisor.refresh(n) {
            Ok(Some(status)) if f.store(&status).is_ok() => "PENDING",
            _ => "UNCONFIRMED",
        };
        self.observe(Some(if self.final_status == "PENDING" {
            "FINAL_PENDING"
        } else {
            "FINAL_UNCONFIRMED"
        }));
    }
}

impl Exit {
    // Only this running worker may surrender its place in the active set.
    // Reserve a normal report counter. Never replay a withdrawal on restart:
    // a delayed offline indication must not take a replacement out of service.
    async fn withdraw(&self, n: &Node, state: &mut Stored) -> ResultType<()> {
        ensure!(
            !self.dir.join(SUPERVISED).try_exists()?,
            "supervised final sample pending"
        );
        state.counter += 1;
        persist(&self.dir, state)?;
        let body = serde_json::to_vec(&json!({
            "center_id": n.id.center_id, "node_id": n.id.node_id,
            "generation": n.id.generation, "public_key": self.public,
            "counter": state.counter, "version": version(), "timestamp": unix_time(),
            "sample": {"online": false}
        }))?;
        ensure!(body.len() <= BODY_LIMIT, "Fleet withdrawal too large");
        // The ordinary v1 offline sample has no final meter, command receipt
        // or drain flag. Ignore commands and never reopen admission on exit.
        match Reporter::exchange(&http_client()?, &state.origin, false, n, body).await? {
            Exchange::Reply(reply, _)
                if reply.node_id == n.id.node_id
                    && reply.generation == n.id.generation
                    && reply.server_key == state.server_key
                    && reply.lease_seconds == 0 =>
            {
                log::info!("Fleet offline report accepted");
                Ok(())
            }
            _ => Err(anyhow!("Fleet withdrawal unconfirmed")),
        }
    }

    fn finish(&self, n: &Node) -> ResultType<()> {
        let rx = RX.load(Ordering::Relaxed);
        let tx = TX.load(Ordering::Relaxed);
        let idle = !supervising() && rx == 0 && tx == 0;
        if idle && !self.was_active.load(Ordering::Relaxed) {
            return Ok(());
        }
        let mut state = load(&self.dir, self.origin.clone(), "", false)?;
        ensure!(
            state.paired
                && state.identity == n.id
                && key32(&state.server_key)
                && base64::encode(keys(&state)?.0.as_ref()) == self.public
                && state.counter < i64::MAX as u64
                && !self.dir.join(NAME).try_exists()?,
            "Fleet identity changed or outbox busy"
        );
        let last = if idle {
            None
        } else if supervising() {
            let path = self.dir.join(SUPERVISED);
            if !path.try_exists()? {
                return Ok(());
            }
            ensure!(path.symlink_metadata()?.is_file(), "invalid final file");
            let last: Closing = serde_json::from_slice(&read_small(&path, 4096)?)?;
            ensure!(
                last.supervised && last.matches(&state, &self.public),
                "stale closing"
            );
            Some(last)
        } else {
            Some(Closing {
                supervised: false,
                rejected: false,
                identity: Identity {
                    center_id: n.id.center_id.clone(),
                    node_id: n.id.node_id.clone(),
                    generation: n.id.generation,
                },
                public: self.public.clone(),
                process: self.process.clone(),
                version: version(),
                sequence: state.counter + 1,
                reserved: state.counter + 1,
                rx,
                tx,
            })
        };
        if let Some(last) = &last {
            write_private(&self.dir, last.name(), last)?;
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let result = runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(3), async {
                match last {
                    Some(mut record) => {
                        record.send(&self.dir, &mut state, &http_client()?, n).await
                    }
                    None => self.withdraw(n, &mut state).await,
                }
            })
            .await?
        });
        runtime.shutdown_timeout(Duration::from_millis(200));
        result
    }
}

/// Called by hbbr once, after the relay runtime has stopped and prior to
/// dropping the process lock. A forced kill cannot invoke this hook.
pub fn flush_on_exit() {
    if let (Some(exit), Some(node)) = (EXIT.get(), NODE.get()) {
        if exit.finish(node).is_err() {
            log::warn!("Fleet exit report unconfirmed, check pending counters and lease expiry");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reservations_are_bound_to_the_old_generation_and_counter() {
        sodiumoxide::init().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let id =
            "12345678-1234-1234-1234-123456789abc.99887766-0000-1111-2222-444455556666.1.test-only";
        let mut state = load(temp.path(), "https://centre.test".into(), id, false).unwrap();
        let public = base64::encode(keys(&state).unwrap().0.as_ref());
        let last = Closing {
            supervised: false,
            rejected: false,
            identity: parse_code(id).unwrap(),
            public: public.clone(),
            process: Uuid::new_v4().to_string(),
            version: version(),
            sequence: 8,
            reserved: 10,
            rx: 360536,
            tx: 360536,
        };
        state.counter = 9;
        assert!(!last.matches(&state, &public));
        state.paired = true;
        for counter in [8, 9, 10, 11, u64::MAX] {
            state.counter = counter;
            assert_eq!(last.matches(&state, &public), matches!(counter, 9 | 10));
        }
        state.counter = 10;
        assert!(!last.matches(&state, "other"));
        state.identity.generation += 1;
        assert!(!last.matches(&state, &public));
        write_private(temp.path(), NAME, &last).unwrap();
        let data = fs::read_to_string(temp.path().join(NAME)).unwrap();
        assert!(!data.contains(&state.seed));
        let restored: Closing = serde_json::from_str(&data).unwrap();
        assert_eq!((restored.sequence, restored.reserved), (8, 10));
    }
}
