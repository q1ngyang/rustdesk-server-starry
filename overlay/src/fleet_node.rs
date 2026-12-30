//! Outbound-only Fleet v1 enrolment and admission for hbbr. Nothing in a
//! persisted identity grants a lease. Only a live HTTPS response may do so.
use fs2::FileExt;
use hbb_common::{
    anyhow::{anyhow, ensure, Context},
    log, tokio, ResultType,
};
use once_cell::sync::OnceCell;
use serde_derive::{Deserialize, Serialize};
use serde_json::{json, Value};
use sodiumoxide::crypto::sign;
use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        RwLock,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

mod diagnostics;
mod final_meter;
mod readiness;
pub use final_meter::flush_on_exit;
mod management;
mod operations;
pub mod paths;
use operations::{backend, Preflight};
#[cfg(target_os = "linux")]
mod supervisor;
use management::{Command, Management};

pub const CHALLENGE: &[u8] = b"starry-fleet/v1/challenge\n";
const REPORT: &[u8] = b"starry-fleet/v1/report\n";
const BODY_LIMIT: usize = 65_536;
const LEASE_MAX: u64 = 90;
static NODE: OnceCell<Node> = OnceCell::new();
static RX: AtomicU64 = AtomicU64::new(0);
static TX: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct Metrics {
    pub sessions: usize,
    pub bandwidth_bps: usize,
    pub draining: bool,
    pub limits: Limits,
}

#[derive(Clone, Copy, Serialize, Deserialize, Debug, PartialEq)]
pub struct Limits {
    pub max_sessions: usize,
    pub bandwidth_mbps: usize,
    pub single_mbps: usize,
}

impl Limits {
    fn valid(self) -> bool {
        (1..=1_000_000).contains(&self.max_sessions)
            && (1..=1_000_000).contains(&self.bandwidth_mbps)
            && (1..=self.bandwidth_mbps).contains(&self.single_mbps)
            && self.bandwidth_mbps.checked_mul(1_000_000).is_some()
    }
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct Identity {
    center_id: String,
    node_id: String,
    generation: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    identity: Identity,
    origin: String,
    seed: String,
    counter: u64,
    paired: bool,
    server_key: String,
    management: Management,
}

struct Node {
    id: Identity,
    signing: sign::SecretKey,
    gate: RwLock<Gate>,
}

#[derive(Default, Serialize, Deserialize)]
struct Gate {
    key: String,
    wss: bool,
    checking_or_active: bool,
    until: Option<u64>,
    epoch: u64,
    draining: bool,
    maintenance_until: i64,
    limits: Option<Limits>,
}

impl Gate {
    fn valid(&self, ws: bool) -> bool {
        self.checking_or_active
            && (!ws || self.wss)
            && !self.key.is_empty()
            && !self.is_draining()
            && self.until.is_some_and(|t| boot_ms() < t)
    }

    fn is_draining(&self) -> bool {
        self.draining || self.maintenance_until > unix_time()
    }
}

pub fn managed() -> bool {
    NODE.get().is_some()
}

pub fn draining() -> bool {
    NODE.get()
        .is_some_and(|n| n.gate.read().map_or(true, |g| g.is_draining()))
}

pub fn limits() -> Option<Limits> {
    NODE.get()?.gate.read().ok()?.limits
}

/// Retain the current admission generation with the first leg of a
/// pending pair. A new grant after expiry or drain cannot revive a waiter.
pub fn authorization(ws: bool, licence_key: &str) -> Option<u64> {
    let Some(node) = NODE.get() else {
        return Some(0);
    };
    let g = node.gate.read().ok()?;
    (g.valid(ws) && g.key == licence_key).then_some(g.epoch)
}

pub fn admitting(ws: bool) -> bool {
    NODE.get()
        .is_none_or(|n| n.gate.read().is_ok_and(|g| g.valid(ws)))
}

pub fn received(bytes: usize) {
    RX.fetch_add(bytes as u64, Ordering::Relaxed);
}

pub fn forwarded(bytes: usize) {
    TX.fetch_add(bytes as u64, Ordering::Relaxed);
}

/// Static and managed accounting are mutually exclusive, including workers.
pub fn static_totals() -> Option<(u64, u64)> {
    (!managed()).then(|| (RX.load(Ordering::Relaxed), TX.load(Ordering::Relaxed)))
}

pub fn challenge(bytes: &[u8], ws: bool, available: bool) -> Option<Vec<u8>> {
    NODE.get()?.challenge(bytes, ws, available)
}

impl Node {
    fn challenge(&self, bytes: &[u8], ws: bool, available: bool) -> Option<Vec<u8>> {
        if bytes.len() > 200 {
            return None;
        }
        let tail = std::str::from_utf8(bytes.strip_prefix(CHALLENGE)?).ok()?;
        let mut parts = tail.split('\n');
        if parts.next()? != self.id.center_id
            || parts.next()? != self.id.node_id
            || parts.next()? != self.id.generation.to_string()
            || parts.next()? != if ws { "wss" } else { "native" }
        {
            return None;
        }
        let nonce = parts.next()?;
        if parts.next().is_some() || !key32(nonce) {
            return None;
        }
        let gate = self.gate.read().ok()?;
        if !gate.checking_or_active || (ws && !gate.wss) {
            return None;
        }
        let flag = u8::from(available && gate.valid(ws));
        let mut message = bytes.to_vec();
        message.push(flag);
        let mut response = sign::sign_detached(&message, &self.signing)
            .to_bytes()
            .to_vec();
        response.push(flag);
        Some(response)
    }

    fn close(&self) {
        if let Ok(mut gate) = self.gate.write() {
            gate.until = None;
            gate.checking_or_active = false;
        }
    }
}

// The boot clock is monotonic across the optional worker boundary and
// includes time spent suspended. Deadlines never survive a process restart.
#[cfg(target_os = "linux")]
fn boot_ms() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: ts points to an initialized writable timespec.
    if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) } != 0 {
        return u64::MAX;
    }
    (ts.tv_sec as u64)
        .saturating_mul(1000)
        .saturating_add(ts.tv_nsec as u64 / 1_000_000)
}

#[cfg(not(target_os = "linux"))]
fn boot_ms() -> u64 {
    static START: OnceCell<std::time::Instant> = OnceCell::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as u64
}

fn key32(s: &str) -> bool {
    s.len() == 44 && base64::decode(s).is_ok_and(|v| v.len() == 32 && base64::encode(&v) == s)
}

fn unix_time() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn parse_code(code: &str) -> ResultType<Identity> {
    let parts: Vec<_> = code.split('.').collect();
    ensure!(
        code.len() <= 160
            && parts.len() == 4
            && !parts[3].is_empty()
            && parts[3]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')),
        "invalid Fleet pairing code format"
    );
    let center_id = Uuid::parse_str(parts[0])?.to_string();
    let node_id = Uuid::parse_str(parts[1])?.to_string();
    let generation: u64 = parts[2].parse()?;
    ensure!(
        generation > 0
            && parts[0] == center_id
            && parts[1] == node_id
            && parts[2] == generation.to_string(),
        "invalid Fleet pairing identity"
    );
    Ok(Identity {
        center_id,
        node_id,
        generation,
    })
}

fn origin(raw: &str) -> ResultType<String> {
    let url = url::Url::parse(raw).context("invalid KESSOKU_URL")?;
    ensure!(
        url.scheme() == "https"
            && url.has_host()
            && url.path() == "/"
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "KESSOKU_URL must be an HTTPS origin"
    );
    Ok(url.origin().ascii_serialization())
}

fn read_small(path: &Path, limit: usize) -> ResultType<Vec<u8>> {
    let f = File::open(path)?;
    ensure!(f.metadata()?.is_file(), "expected a regular file");
    let mut bytes = Vec::new();
    f.take((limit + 1) as u64).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= limit, "Fleet input too long");
    Ok(bytes)
}

fn private_file(path: &Path, create_new: bool) -> ResultType<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).create_new(create_new);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    Ok(options.open(path)?)
}

fn persist(dir: &Path, state: &Stored) -> ResultType<()> {
    write_private(dir, "node.json", state)
}

fn write_private(dir: &Path, name: &str, state: &impl serde::Serialize) -> ResultType<()> {
    let temp = dir.join(format!("{}.tmp", Uuid::new_v4()));
    let result = (|| -> ResultType<()> {
        let mut file = private_file(&temp, true)?;
        serde_json::to_writer(&mut file, state)?;
        file.flush()?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, dir.join(name))?;
        #[cfg(unix)]
        File::open(dir)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

fn lock(dir: &Path) -> ResultType<File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        if !dir.try_exists()? {
            fs::DirBuilder::new().mode(0o700).create(dir)?;
        }
        let metadata = dir.symlink_metadata()?;
        ensure!(
            metadata.is_dir() && metadata.permissions().mode() & 0o077 == 0,
            "Fleet state directory must be private (0700) and not a symlink"
        );
    }
    #[cfg(not(unix))]
    fs::create_dir_all(dir)?;
    let lock = private_file(&dir.join("node.lock"), false)?;
    FileExt::try_lock_exclusive(&lock).context("another hbbr owns this Fleet identity")?;
    Ok(lock)
}

fn load(dir: &Path, origin: String, code: &str, repair: bool) -> ResultType<Stored> {
    let path = dir.join("node.json");
    if path.try_exists()? {
        ensure!(
            path.symlink_metadata()?.is_file(),
            "expected a regular Fleet state file"
        );
        let saved: Stored = serde_json::from_slice(&read_small(&path, 256 * 1024)?)
            .map_err(|_| anyhow!("invalid Fleet state, refusing implicit re-pair"))?;
        ensure!(
            saved.origin == origin,
            "Fleet origin changed, refusing to switch centres"
        );
        if !repair {
            if !saved.paired && !code.is_empty() {
                ensure!(
                    saved.identity == parse_code(code)?,
                    "Fleet code belongs to another identity"
                );
            }
            return Ok(saved);
        }
        // A read-only mount, an emptied code file or a restarted container
        // must not mint a second identity for a generation already reserved.
        if code.is_empty() || parse_code(code)? == saved.identity {
            return Ok(saved);
        }
        let id = parse_code(code)?;
        ensure!(
            id.center_id == saved.identity.center_id
                && id.node_id == saved.identity.node_id
                && id.generation > saved.identity.generation,
            "re-pair requires a newer code for this node"
        );
    }
    let identity = parse_code(code)?;
    let seed = sodiumoxide::randombytes::randombytes(sign::SEEDBYTES);
    let state = Stored {
        origin,
        identity,
        seed: base64::encode(seed),
        counter: 0,
        paired: false,
        server_key: String::new(),
        management: Management::default(),
    };
    persist(dir, &state)?;
    Ok(state)
}

#[derive(Deserialize)]
struct Reply {
    #[serde(skip)]
    supports_final: bool,
    final_ack: Option<final_meter::Ack>,
    node_id: String,
    generation: u64,
    address: String,
    wss_url: String,
    features: Vec<String>,
    server_key: String,
    state: String,
    lease_seconds: u64,
    command: Option<Command>,
    #[serde(default)]
    checks: Option<Vec<Check>>,
}

#[derive(Deserialize, Serialize)]
struct Check {
    feature: String,
    ok: bool,
    reason: String,
}

struct Reporter {
    binding: Option<readiness::Binding>,
    sampled_at: Option<i64>,
    last_metrics: Option<Metrics>,
    last_report_at: Option<i64>,
    final_status: &'static str,
    supports_final: bool,
    v2: bool,
    checked: Option<Preflight>,
    _lock: File,
    dir: PathBuf,
    state: Stored,
    public_key: String,
    client: reqwest::Client,
    code: String,
    send_code: bool,
    process_id: String,
    metrics: fn() -> Metrics,
    features: Vec<String>,
    checks: Vec<Check>,
    diagnostics: diagnostics::Diagnostics,
    #[cfg(target_os = "linux")]
    supervisor: Option<supervisor::Supervisor>,
}

fn http_client() -> ResultType<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .https_only(true)
        .no_proxy()
        .no_gzip()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .connect_timeout(Duration::from_secs(5));
    if let Some(path) = env::var_os("STARRY_FLEET_CA_FILE") {
        let pem = read_small(Path::new(&path), 256 * 1024)?;
        builder = builder.add_root_certificate(reqwest::Certificate::from_pem(&pem)?);
    }
    Ok(builder.build()?)
}

fn state_directory() -> PathBuf {
    env::var_os("STARRY_FLEET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| ".starry-fleet".into())
}

fn keys(state: &Stored) -> ResultType<(sign::PublicKey, sign::SecretKey)> {
    let mut seed = base64::decode(&state.seed)?;
    let seed_key = sign::Seed::from_slice(&seed).ok_or_else(|| anyhow!("invalid Fleet seed"))?;
    seed.fill(0);
    Ok(sign::keypair_from_seed(&seed_key))
}

#[cfg(target_os = "linux")]
pub fn supervising() -> bool {
    !supervisor::is_worker() && (management::allowed("service") || management::allowed("upgrade"))
}

#[cfg(not(target_os = "linux"))]
pub fn supervising() -> bool {
    false
}

/// Called before accepting traffic. A supervised parent never binds a listener.
/// Incomplete configuration and a lost code must never start a static relay.
pub fn start(metrics: fn() -> Metrics, port: u16) -> ResultType<()> {
    #[cfg(target_os = "linux")]
    if supervisor::is_worker() {
        return supervisor::worker(metrics);
    }

    let dir = state_directory();
    if env::var_os("KESSOKU_URL").is_none()
        && env::var_os("STARRY_PAIR_CODE_FILE").is_none()
        && env::var_os("STARRY_FLEET_DIR").is_none()
        && env::var_os("STARRY_FLEET_ALLOW").is_none()
        && env::var_os("STARRY_FLEET_BINDING_FILE").is_none()
        && env::var_os("STARRY_FLEET_STATUS_DIR").is_none()
        && !dir.join("node.json").try_exists()?
    {
        return Ok(());
    }
    let origin = origin(&env::var("KESSOKU_URL").context("Fleet node requires KESSOKU_URL")?)?;
    let lock = lock(&dir)?;
    let code = match env::var_os("STARRY_PAIR_CODE_FILE") {
        Some(path) => String::from_utf8(read_small(Path::new(&path), 256)?)
            .map_err(|_| anyhow!("non-UTF8 Fleet code"))?
            .trim()
            .to_owned(),
        None => String::new(),
    };
    let binding = readiness::Binding::read(&origin, &code)?;
    let mut state = load(
        &dir,
        origin,
        &code,
        env::var("STARRY_FLEET_REPAIR").as_deref() == Ok("1"),
    )?;
    if let Some(b) = &binding {
        b.check_id(&state.identity)?;
    }
    state.management.on_boot();
    let (public, signing) = keys(&state)?;
    #[cfg(target_os = "linux")]
    let supervisor = if supervising() {
        Some(supervisor::Supervisor::new(port, &mut state.management)?)
    } else {
        None
    };
    ensure!(
        supervising() || (!state.management.stopped && state.management.selected.is_empty()),
        "restore local supervisor permission before running this node"
    );
    let node = Node {
        id: Identity {
            center_id: state.identity.center_id.clone(),
            node_id: state.identity.node_id.clone(),
            generation: state.identity.generation,
        },
        signing,
        gate: RwLock::new(Gate {
            limits: state.management.limits,
            draining: state.management.draining,
            maintenance_until: state.management.maintenance_until,
            ..Gate::default()
        }),
    };
    let client = http_client()?;
    NODE.set(node)
        .map_err(|_| anyhow!("Fleet already running"))?;
    let reporter = Reporter {
        binding,
        sampled_at: None,
        last_metrics: None,
        last_report_at: None,
        final_status: "UNCONFIRMED",
        supports_final: false,
        v2: false,
        checked: None,
        _lock: lock,
        dir,
        public_key: base64::encode(public.as_ref()),
        client,
        send_code: !state.paired && state.counter == 0,
        code: if state.paired { String::new() } else { code },
        state,
        metrics,
        process_id: Uuid::new_v4().to_string(),
        features: vec![],
        checks: vec![],
        diagnostics: Default::default(),
        #[cfg(target_os = "linux")]
        supervisor,
    };
    final_meter::install(&reporter)?;
    log::info!("Fleet admission closed pending signed report and active lease");
    tokio::spawn(reporter.run(NODE.get().unwrap()));
    Ok(())
}

fn version() -> String {
    format!(
        "{}-patch-v{}",
        env!("CARGO_PKG_VERSION"),
        include_str!("../PATCH_VERSION").trim()
    )
}

enum Exchange {
    Reply(Reply, bool),
    Unsupported,
    Rejected,
    Retry,
    Conflict,
}

impl Reporter {
    fn prepare(&mut self, n: &Node) -> ResultType<Vec<u8>> {
        ensure!(
            self.state.counter < i64::MAX as u64,
            "Fleet counter exhausted"
        );
        self.state.counter += 1;
        self.state.management.prune_receipt(unix_time());
        // Reserve before any network operation. A dropped response cannot reuse a counter.
        persist(&self.dir, &self.state)?;
        let counter = self.state.counter;
        let mut m = (self.metrics)();
        let mut current_version = version();
        let mut online = true;
        let mut rx = RX.load(Ordering::Relaxed);
        let mut tx = TX.load(Ordering::Relaxed);
        #[cfg(target_os = "linux")]
        if let Some(supervisor) = &mut self.supervisor {
            match supervisor.refresh(n) {
                Ok(Some(status)) => {
                    m = status.metrics;
                    self.process_id = status.process_id;
                    rx = status.rx;
                    tx = status.tx;
                    current_version = status.version;
                }
                Ok(None) => {
                    online = false;
                    if !self.state.management.stopped {
                        n.close();
                        supervisor.restart_failed(&mut self.state.management);
                    }
                }
                Err(_) => {
                    online = false;
                    n.close();
                    supervisor.restart_failed(&mut self.state.management);
                }
            }
        }
        self.last_metrics = online.then_some(m);
        self.sampled_at = Some(unix_time());
        let mut body = json!({
            "center_id": self.state.identity.center_id,
            "node_id": self.state.identity.node_id,
            "generation": self.state.identity.generation,
            "public_key": self.public_key,
            "counter": counter,
            "version": current_version, "timestamp": unix_time(),
            "limits": m.limits,
            "draining": m.draining,
            "sample": {
                "online": true, "process_id": self.process_id, "sequence": counter,
                "rx_bytes": rx, "tx_bytes": tx,
                "bandwidth_bps": m.bandwidth_bps, "sessions": m.sessions,
            },
        });
        if !online {
            body["sample"] = json!({"online": false});
        }
        if self.send_code && !self.state.paired {
            ensure!(
                !self.code.is_empty(),
                "Fleet initial pairing requires a code"
            );
            body["code"] = json!(self.code);
        }
        if !self.checks.is_empty() {
            body["checks"] = json!(self.checks);
        }
        self.enrich(&mut body, m, online);
        if self.v2 {
            body["operations"] = self.operations(&body);
        }
        let encoded = serde_json::to_vec(&body)?;
        ensure!(encoded.len() <= BODY_LIMIT, "Fleet report too large");
        Ok(encoded)
    }

    async fn exchange(
        client: &reqwest::Client,
        origin: &str,
        v2: bool,
        n: &Node,
        body: Vec<u8>,
    ) -> ResultType<Exchange> {
        let (path, domain) = if v2 {
            ("v2", operations::DOMAIN)
        } else {
            ("v1", REPORT)
        };
        let signed = [domain, &body].concat();
        let signature = sign::sign_detached(&signed, &n.signing);
        let request = client
            .post(format!("{}/api/fleet/{path}/report", origin))
            .header(operations::HEADER, "1")
            .header("X-Starry-Signature", base64::encode(signature.to_bytes()))
            .header("Content-Type", "application/json")
            .body(body);
        let request = if final_meter::requested() {
            request.header(final_meter::HEADER, "1")
        } else {
            request
        };
        let mut response = request.send().await?;
        match response.status().as_u16() {
            200 => {}
            403 => return Ok(Exchange::Rejected),
            409 => return Ok(Exchange::Conflict),
            404 | 405 if v2 => return Ok(Exchange::Unsupported),
            status => {
                log::warn!("Fleet report HTTP {status}, retry without extending lease");
                return Ok(Exchange::Retry);
            }
        }
        let mut data = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                data.len() + chunk.len() <= BODY_LIMIT,
                "Fleet response too long"
            );
            data.extend_from_slice(&chunk);
        }
        let mut values = response.headers().get_all(operations::HEADER).iter();
        let agreed = values.next().is_some_and(|v| v == "1") && values.next().is_none();
        let mut reply: Reply = serde_json::from_slice(&data)?;
        let mut flags = response.headers().get_all(final_meter::HEADER).iter();
        reply.supports_final = final_meter::requested()
            && flags.next().is_some_and(|v| v == "1")
            && flags.next().is_none();
        Ok(Exchange::Reply(reply, agreed))
    }

    fn accept(&mut self, n: &Node, reply: Reply, sent: u64, agreed: bool) -> ResultType<bool> {
        ensure!(
            reply.node_id == n.id.node_id
                && reply.generation == n.id.generation
                && reply.lease_seconds <= LEASE_MAX
                && matches!(reply.state.as_str(), "checking" | "active" | "failed"),
            "invalid Fleet response identity, lease or state"
        );
        if let Some(b) = &self.binding {
            b.check_reply(&reply)?;
        }
        if !reply.server_key.is_empty() {
            ensure!(key32(&reply.server_key), "invalid Fleet server key");
            ensure!(
                self.state.server_key.is_empty() || self.state.server_key == reply.server_key,
                "changed Fleet server key, explicit migration required"
            );
            self.state.server_key = reply.server_key.clone();
        }
        let first = !self.state.paired;
        self.state.paired = true;
        self.code.clear();
        self.send_code = false;
        if first {
            log::info!("Fleet identity bound. Clear the pairing code file now.");
        }
        self.configure(&reply)?;
        let ok = self.checks.iter().all(|check| check.ok);
        let active = ok && reply.state == "active" && !reply.server_key.is_empty();
        if reply.state == "failed" {
            for check in reply.checks.unwrap_or_default().iter().filter(|c| !c.ok) {
                if safe_label(&check.feature) && safe_label(&check.reason) {
                    log::error!(
                        "Fleet {} failed ({}). Check routing and permission, then re-pair.",
                        check.feature,
                        check.reason
                    );
                }
            }
        }
        self.supports_final = reply.supports_final && active;
        if !self.supports_final {
            self.final_status = "UNCONFIRMED";
        }
        let mut immediate = first || agreed != self.v2;
        if !agreed || !active {
            self.checked = None;
        }
        if let Some(command) = reply.command {
            // Defer commands across a protocol transition until the centre has
            // received the correctly signed report in that protocol.
            if active && self.v2 == agreed {
                immediate |= self.command(n, command)?;
            }
        } else if self.state.management.sent_receipt(self.v2) {
            self.state.management.acknowledged();
        }
        persist(&self.dir, &self.state)?;
        let mut g = n
            .gate
            .write()
            .map_err(|_| anyhow!("Fleet gate unavailable"))?;
        if !g.valid(false) && active && reply.lease_seconds > 0 {
            g.epoch = g.epoch.wrapping_add(1);
        }
        g.wss = self.features.iter().any(|f| f == "wss");
        g.checking_or_active = ok && matches!(reply.state.as_str(), "checking" | "active");
        g.key = reply.server_key;
        g.draining = self.state.management.draining;
        g.maintenance_until = self.state.management.maintenance_until;
        g.limits = self.state.management.limits;
        if !active || g.is_draining() || self.state.management.stopped {
            g.until = None;
        } else if reply.lease_seconds > 0 {
            g.until = sent.checked_add(reply.lease_seconds * 1000);
        }
        if self.dir.join(final_meter::SUPERVISED).try_exists()? {
            g.until = None;
            g.checking_or_active = false;
            self.final_status = "PENDING";
            immediate = true;
        }
        self.v2 = agreed;
        if active && !supervising() {
            final_meter::confirmed_active();
        }
        Ok(immediate)
    }

    fn notify_worker(&mut self, n: &Node) {
        #[cfg(target_os = "linux")]
        if let Some(supervisor) = &mut self.supervisor {
            if supervisor.refresh(n).is_err() {
                n.close();
                supervisor.restart_failed(&mut self.state.management);
            }
        }
    }

    async fn run(mut self, n: &'static Node) {
        self.observe(None);
        let mut backoff = 2;
        let mut ready = false;
        loop {
            // Never let the next process advance the accounting stream before
            // the old process is confirmed. Final replies do not grant a lease.
            if final_meter::replay(&mut self, n).await.is_err() {
                n.close();
                self.notify_worker(n);
                self.observe(Some(if self.final_status == "REJECTED" {
                    "FINAL_REJECTED"
                } else {
                    "FINAL_PENDING"
                }));
                log::warn!("Fleet final sample unconfirmed, admission closed");
                tokio::time::sleep(Duration::from_secs(backoff)).await;
                backoff = (backoff * 2).min(30);
                continue;
            }
            let data = match self.prepare(n) {
                Ok(body) => body,
                Err(_) => {
                    n.close();
                    self.notify_worker(n);
                    self.observe(Some("STATE_UNAVAILABLE"));
                    log::error!(
                        "Fleet state unavailable, check persistent directory and pairing input"
                    );
                    tokio::time::sleep(Duration::from_secs(15)).await;
                    continue;
                }
            };
            let sent = boot_ms();
            let reply = Self::exchange(&self.client, &self.state.origin, self.v2, n, data).await;
            // Lost first reply: next try uses only the same key. Only an explicit
            // rejection of that probe allows a retry of the original pairing code.
            let sent_code = self.send_code;
            self.send_code = false;
            let mut failure = Some("REPORT_TIMEOUT");
            let delay = match reply {
                Ok(Exchange::Reply(reply, agreed)) => match self.accept(n, reply, sent, agreed) {
                    Ok(immediate) => {
                        self.last_report_at = Some(unix_time());
                        failure = None;
                        backoff = 2;
                        if immediate {
                            1
                        } else {
                            15 + u64::from(hbb_common::rand::random::<u8>() % 6)
                        }
                    }
                    Err(error) => {
                        n.close();
                        failure = Some(match error.to_string().as_str() {
                            "FEATURE_MISMATCH" => "FEATURE_MISMATCH",
                            "BINDING_MISMATCH" => "BINDING_MISMATCH",
                            _ => "INVALID_REPLY",
                        });
                        log::error!("Fleet admission closed: {error}");
                        15
                    }
                },
                Ok(Exchange::Unsupported) => {
                    self.v2 = false;
                    self.checked = None;
                    1
                }
                Ok(Exchange::Rejected) => {
                    failure = Some(if self.state.paired {
                        "REPORT_REJECTED"
                    } else {
                        "PAIR_REJECTED"
                    });
                    self.checked = None;
                    n.close();
                    self.send_code = !self.state.paired && !sent_code && !self.code.is_empty();
                    log::warn!("Fleet 403, admission closed. Verify clock, generation, permissions and pairing.");
                    if self.send_code {
                        2
                    } else {
                        15
                    }
                }
                _ => {
                    log::warn!("Fleet unavailable, retry in {backoff}s without renewing lease");
                    let delay = backoff;
                    backoff = (backoff * 2).min(30);
                    delay
                }
            };
            self.notify_worker(n);
            self.observe(failure);
            let now = admitting(false);
            if ready != now {
                ready = now;
                log::info!(
                    "Fleet admission {}",
                    if ready { "leased" } else { "closed" }
                );
            }
            tokio::time::sleep(Duration::from_secs(delay)).await;
        }
    }
}

fn safe_label(value: &str) -> bool {
    (1..=80).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'))
}

#[cfg(test)]
mod tests;
