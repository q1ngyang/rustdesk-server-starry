//! One outstanding cumulative sample for an external-image relay. This
//! outbox never carries a pairing code, private key, lease or operation.
use super::*;

const NAME: &str = "closing.json";
static EXIT: OnceCell<Exit> = OnceCell::new();

struct Exit {
    _lock: File,
    dir: PathBuf,
    origin: String,
    process: String,
    public: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Closing {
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
    if backend() == "external_image" && !supervising() {
        EXIT.set(Exit {
            _lock: r._lock.try_clone()?,
            dir: r.dir.clone(),
            origin: r.state.origin.clone(),
            process: r.process_id.clone(),
            public: r.public_key.clone(),
        })
        .map_err(|_| anyhow!("duplicate Fleet meter"))?;
    }
    Ok(())
}

impl Closing {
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
        ensure!(state.counter < i64::MAX as u64, "Fleet counter exhausted");
        self.reserved = state.counter + 1;
        write_private(dir, NAME, self)?;
        state.counter = self.reserved;
        persist(dir, state)?;
        let body = serde_json::to_vec(&json!({
            "center_id": self.identity.center_id, "node_id": self.identity.node_id,
            "generation": self.identity.generation, "public_key": self.public,
            "counter": self.reserved, "version": self.version, "timestamp": unix_time(),
            "draining": true,
            "sample": {"online": true, "process_id": self.process, "sequence": self.sequence,
                "rx_bytes": self.rx, "tx_bytes": self.tx, "bandwidth_bps": 0, "sessions": 0}
        }))?;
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
                    && reply.lease_seconds <= LEASE_MAX =>
            {
                fs::remove_file(dir.join(NAME))?;
                #[cfg(unix)]
                File::open(dir)?.sync_all()?;
                log::info!("Fleet final sample acknowledged");
                Ok(())
            }
            _ => Err(anyhow!("Fleet final sample unconfirmed")),
        }
    }
}

pub(super) async fn replay(r: &mut Reporter, n: &Node) -> ResultType<()> {
    let path = r.dir.join(NAME);
    if !path.try_exists()? {
        return Ok(());
    }
    ensure!(path.symlink_metadata()?.is_file(), "invalid Fleet outbox");
    let mut last: Closing = serde_json::from_slice(&read_small(&path, 4096)?)?;
    if !last.matches(&r.state, &r.public_key) {
        log::warn!("Discarding superseded Fleet final sample");
        fs::remove_file(path)?;
        return Ok(());
    }
    last.send(&r.dir, &mut r.state, &r.client, n).await
}

impl Exit {
    fn finish(&self, n: &Node) -> ResultType<()> {
        let rx = RX.load(Ordering::Relaxed);
        let tx = TX.load(Ordering::Relaxed);
        if rx == 0 && tx == 0 {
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
        let mut last = Closing {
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
        };
        write_private(&self.dir, NAME, &last)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let result = runtime.block_on(async {
            tokio::time::timeout(
                Duration::from_secs(3),
                last.send(&self.dir, &mut state, &http_client()?, n),
            )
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
            log::warn!("Fleet final sample unconfirmed, check outbox and connectivity");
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
