//! Optional Linux service controller. The parent keeps the Ed25519 report
//! counter and ownership lock alive even when the data-plane process is down.
//! The child receives only admission snapshots on a private inherited socket.
//! No network control port, shell, Docker API or caller-selected path.
use super::*;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{fs::MetadataExt, net::UnixStream},
    },
    process::{Child, Command, Stdio},
};

const WORKER: &str = "STARRY_FLEET_SUPERVISED";
const RELEASES: &str = "STARRY_FLEET_RELEASES";
const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Serialize, Deserialize)]
pub(super) struct Status {
    pub(super) version: String,
    pub(super) metrics: Metrics,
    pub(super) rx: u64,
    pub(super) tx: u64,
    pub(super) process_id: String,
}

pub(super) struct Supervisor {
    worker: Option<Worker>,
    port: u16,
}

struct Worker {
    process: String,
    child: Child,
    channel: UnixStream,
}

impl Drop for Worker {
    fn drop(&mut self) {
        // Close the control socket first. The child follows a disconnected
        // parent out of service even if the parent is killed without cleanup.
        let _ = self.channel.shutdown(std::net::Shutdown::Both);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn send<T: serde::Serialize>(s: &mut UnixStream, value: &T) -> ResultType<()> {
    let data = serde_json::to_vec(value)?;
    ensure!(data.len() <= 4096, "helper frame too large");
    s.write_all(&(data.len() as u16).to_be_bytes())?;
    s.write_all(&data)?;
    Ok(())
}

fn receive<T: serde::de::DeserializeOwned>(s: &mut UnixStream) -> ResultType<T> {
    let mut len = [0; 2];
    s.read_exact(&mut len)?;
    let n = u16::from_be_bytes(len) as usize;
    ensure!((1..=4096).contains(&n), "invalid helper frame");
    let mut data = vec![0; n];
    s.read_exact(&mut data)?;
    Ok(serde_json::from_slice(&data)?)
}

pub(super) fn is_worker() -> bool {
    env::var_os(WORKER).is_some()
}

pub(super) fn worker(metrics: fn() -> Metrics) -> ResultType<()> {
    let dir = state_directory();
    let saved: Stored = serde_json::from_slice(&read_small(&dir.join("node.json"), 256 * 1024)?)?;
    let (_, signing) = keys(&saved)?;
    let node = Node {
        id: saved.identity,
        signing,
        gate: RwLock::new(Gate::default()),
    };
    NODE.set(node)
        .map_err(|_| anyhow!("worker already started"))?;
    // Duplicate stdin. stdin is an inherited Unix socketpair, never an
    // untrusted network listener. Reject ordinary stdin or external sockets.
    use std::os::fd::AsFd;
    let mut channel = UnixStream::from(std::io::stdin().as_fd().try_clone_to_owned()?);
    ensure!(
        channel.local_addr()?.is_unnamed() && channel.peer_addr()?.is_unnamed(),
        "missing private supervisor channel"
    );
    channel.set_write_timeout(Some(TIMEOUT))?;
    std::thread::Builder::new()
        .name("fleet-worker".into())
        .spawn(move || {
            let id = Uuid::new_v4().to_string();
            let mut run = || -> ResultType<()> {
                loop {
                    let gate: Gate = receive(&mut channel)?;
                    *NODE
                        .get()
                        .unwrap()
                        .gate
                        .write()
                        .map_err(|_| anyhow!("worker gate unavailable"))? = gate;
                    send(
                        &mut channel,
                        &Status {
                            version: version(),
                            metrics: metrics(),
                            process_id: id.clone(),
                            rx: RX.load(Ordering::Relaxed),
                            tx: TX.load(Ordering::Relaxed),
                        },
                    )?;
                }
            };
            let _ = run();
            std::process::exit(0);
        })?;
    Ok(())
}

fn trusted(path: &Path, is_dir: bool) -> ResultType<()> {
    let m = path.symlink_metadata()?;
    // SAFETY: geteuid has no pointer inputs or preconditions.
    let uid = unsafe { libc::geteuid() };
    ensure!(
        if is_dir { m.is_dir() } else { m.is_file() },
        "wrong release file type"
    );
    ensure!(
        (m.uid() == 0 || m.uid() == uid) && m.mode() & 0o022 == 0,
        "unsafe release owner or permissions"
    );
    Ok(())
}

fn releases() -> ResultType<(PathBuf, BTreeMap<String, String>)> {
    let root = PathBuf::from(env::var_os(RELEASES).context("missing local release directory")?);
    ensure!(
        root.is_absolute(),
        "use an absolute local release directory"
    );
    trusted(&root, true)?;
    let manifest = root.join("approved.json");
    trusted(&manifest, false)?;
    let entries: BTreeMap<String, String> = serde_json::from_slice(&read_small(&manifest, 65536)?)?;
    ensure!(
        !entries.is_empty()
            && entries.iter().all(|(v, hash)| valid_version(v)
                && hash.len() == 64
                && hash
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())),
        "invalid release allowlist"
    );
    Ok((root, entries))
}

pub(super) fn upgrade_capable() -> bool {
    super::backend() == "approved_worker" && releases().is_ok()
}

pub(super) fn valid_version(version: &str) -> bool {
    let valid = |s: &str| {
        s.split('.').count() == 3
            && s.split('.')
                .all(|n| (1..=4).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit()))
    };
    match version.split_once("-patch-v") {
        None => valid(version),
        Some((base, patch)) => valid(base) && valid(patch),
    }
}

type Checked<T> = Result<T, &'static str>;

struct Image {
    file: File,
    digest: String,
}

fn image(release: &str, pinned: &str) -> Checked<Image> {
    use std::os::unix::fs::{FileExt, OpenOptionsExt};
    let (mut file, expected) = if release.is_empty() {
        (
            File::open("/proc/self/exe").map_err(|_| "INSTALLED_UNAVAILABLE")?,
            None,
        )
    } else {
        if !valid_version(release) {
            return Err("INVALID_VERSION");
        }
        let (dir, entries) = releases().map_err(|_| "INVALID_MANIFEST")?;
        let hash = entries.get(release).ok_or("UNAPPROVED_RELEASE")?;
        let path = dir.join(format!("hbbr-{release}"));
        if !path.try_exists().unwrap_or(false) {
            return Err("PACKAGE_MISSING");
        }
        trusted(&path, false).map_err(|_| "UNSAFE_PACKAGE")?;
        let f = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .map_err(|_| "PACKAGE_UNREADABLE")?;
        let m = f.metadata().map_err(|_| "PACKAGE_UNREADABLE")?;
        // SAFETY: geteuid takes no arguments.
        let uid = unsafe { libc::geteuid() };
        if !m.is_file() || (m.uid() != 0 && m.uid() != uid) || m.mode() & 0o6022 != 0 {
            return Err("UNSAFE_PACKAGE");
        }
        let fd = std::ffi::CString::new(format!("/proc/self/fd/{}", f.as_raw_fd())).unwrap();
        // SAFETY: the C string is NUL terminated and lives through faccessat.
        if unsafe { libc::faccessat(libc::AT_FDCWD, fd.as_ptr(), libc::X_OK, libc::AT_EACCESS) }
            != 0
        {
            return Err("NOT_EXECUTABLE");
        }
        (f, Some(hash.clone()))
    };
    let mut hash = Sha256::new();
    std::io::copy(&mut file, &mut hash).map_err(|_| "PACKAGE_UNREADABLE")?;
    let digest = format!("{:x}", hash.finalize());
    if expected.is_some_and(|h| h != digest) || (!pinned.is_empty() && pinned != digest) {
        return Err("DIGEST_MISMATCH");
    }
    // Compare ELF class, byte order, version and machine to the installed executable.
    let mut candidate = [0; 20];
    let mut host = [0; 20];
    if file.read_exact_at(&mut candidate, 0).is_err()
        || File::open("/proc/self/exe")
            .and_then(|f| f.read_exact_at(&mut host, 0))
            .is_err()
        || candidate[..7] != host[..7]
        || candidate[18..] != host[18..]
        || !matches!(u16::from_ne_bytes([candidate[16], candidate[17]]), 2 | 3)
    {
        return Err("WRONG_PLATFORM");
    }
    Ok(Image { file, digest })
}

impl Supervisor {
    pub(super) fn new(port: u16, state: &mut Management) -> ResultType<Self> {
        let mut this = Self { port, worker: None };
        if !state.stopped {
            this.restore(state).map_err(|e| anyhow!("{}", e))?;
        }
        Ok(this)
    }

    fn launch(&mut self, release: &str, pin: &str) -> Checked<String> {
        if !release.is_empty() && backend() != "approved_worker" {
            return Err("BACKEND_CHANGED");
        }
        let candidate = image(release, pin)?;
        self.spawn(release, candidate.file)
            .map_err(|_| "START_FAILED")?;
        Ok(candidate.digest)
    }

    // A previously selected package may have been removed or replaced while
    // the container was down. Never accept an unapproved replacement on boot.
    fn restore(&mut self, state: &mut Management) -> Checked<()> {
        let reason = match self.launch(&state.selected, &state.selected_digest) {
            Ok(hash) => {
                if !state.selected.is_empty() {
                    state.selected_digest = hash;
                }
                return Ok(());
            }
            Err(e) if state.selected.is_empty() => return Err(e),
            Err(e) => e,
        };
        state.failed_selection(reason);
        if !state.previous.is_empty()
            && self.launch(&state.previous, &state.previous_digest).is_ok()
        {
            state.selected = std::mem::take(&mut state.previous);
            state.selected_digest = std::mem::take(&mut state.previous_digest);
        } else {
            self.launch("", "")?;
            state.selected.clear();
            state.selected_digest.clear();
            state.previous.clear();
            state.previous_digest.clear();
        }
        log::warn!("Fleet selection failed ({reason}), restored fallback under drain");
        Ok(())
    }

    pub(super) fn preflight(&self, state: &Management, target: &str) -> Checked<String> {
        if state.stopped || self.worker.is_none() {
            return Err("WORKER_UNAVAILABLE");
        }
        if target.is_empty() {
            return Err("INVALID_VERSION");
        }
        let candidate = image(target, "")?;
        image(&state.selected, &state.selected_digest).map_err(|_| "ROLLBACK_UNAVAILABLE")?;
        Ok(candidate.digest)
    }

    pub(super) fn process(&self) -> Option<&str> {
        self.worker.as_ref().map(|w| w.process.as_str())
    }

    fn spawn(&mut self, release: &str, image: File) -> ResultType<()> {
        let (channel, other) = UnixStream::pair()?;
        channel.set_read_timeout(Some(TIMEOUT))?;
        channel.set_write_timeout(Some(TIMEOUT))?;
        let child = Command::new(format!("/proc/self/fd/{}", image.as_raw_fd()))
            .arg("--fleet-worker")
            .arg("--port")
            .arg(self.port.to_string())
            .env(WORKER, "1")
            .env_remove("STARRY_FLEET_REPAIR")
            .env_remove("STARRY_PAIR_CODE_FILE")
            .stdin(Stdio::from(OwnedFd::from(other)))
            .spawn()?;
        let mut worker = Worker {
            child,
            channel,
            process: String::new(),
        };
        let status = worker.exchange(&Gate::default())?;
        let expected = if release.is_empty() {
            version()
        } else {
            release.to_owned()
        };
        ensure!(status.version == expected, "unexpected hbbr worker version");
        ensure!(
            Uuid::parse_str(&status.process_id).is_ok(),
            "invalid worker instance"
        );
        worker.process = status.process_id;
        self.worker = Some(worker);
        Ok(())
    }

    pub(super) fn refresh(&mut self, node: &Node) -> ResultType<Option<Status>> {
        let Some(worker) = self.worker.as_mut() else {
            return Ok(None);
        };
        let gate = node
            .gate
            .read()
            .map_err(|_| anyhow!("admission state unavailable"))?;
        Ok(Some(worker.exchange(&gate)?))
    }

    pub(super) fn restart_failed(&mut self, state: &mut Management) {
        self.worker.take();
        if !state.stopped && self.restore(state).is_err() {
            log::error!("Fleet worker unavailable, admission remains closed");
        }
    }

    pub(super) fn apply(
        &mut self,
        node: &Node,
        state: &mut Management,
        action: &str,
        target: &str,
        checked_digest: Option<&str>,
        finalizer: Option<&final_meter::Finalizer>,
    ) -> &'static str {
        let release = target.strip_prefix('v').unwrap_or(target);
        if action == "start" {
            if self.worker.is_none() && self.restore(state).is_err() {
                return "START_FAILED";
            }
            state.stopped = false;
            return "";
        }
        let mut change = None;
        if action == "upgrade" {
            if !state.draining || state.stopped {
                return "DRAIN_REQUIRED";
            }
            if release.is_empty() {
                return "UNTRUSTED_RELEASE";
            }
            let next = match image(release, checked_digest.unwrap_or_default()) {
                Ok(f) => f,
                Err(e) => {
                    return if checked_digest.is_some() {
                        e
                    } else {
                        "UNTRUSTED_RELEASE"
                    }
                }
            };
            let Ok(old) = image(&state.selected, &state.selected_digest) else {
                return "ROLLBACK_UNAVAILABLE";
            };
            change = Some((next, old));
        }
        node.close();
        match self.refresh(node) {
            Ok(Some(status)) if status.metrics.sessions == 0 => {
                if let Some(f) = finalizer {
                    if f.store(&status).is_err() {
                        return "FINAL_PERSIST_FAILED";
                    }
                }
            }
            Ok(Some(_)) => return "ACTIVE_SESSIONS",
            Ok(None) if action == "stop" => (),
            _ => return "WORKER_UNAVAILABLE",
        }
        self.worker.take();
        if action == "stop" {
            state.stopped = true;
            return "";
        }
        if let Some((next, old)) = change {
            if self.spawn(release, next.file).is_err() {
                state.recovery = "START_FAILED".into();
                if self.spawn(&state.selected, old.file).is_err() {
                    return "ROLLBACK_FAILED";
                }
                return "WORKER_ROLLED_BACK";
            }
            if release != state.selected {
                state.previous = std::mem::replace(&mut state.selected, release.to_owned());
                state.previous_digest = std::mem::replace(&mut state.selected_digest, next.digest);
            } else {
                state.selected_digest = next.digest;
            }
            state.recovery.clear();
        } else if self.restore(state).is_err() {
            return "START_FAILED";
        }
        state.stopped = false;
        ""
    }
}

impl Worker {
    fn exchange(&mut self, gate: &Gate) -> ResultType<Status> {
        send(&mut self.channel, gate)?;
        receive(&mut self.channel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_input_is_only_a_version() {
        for v in [
            "",
            "1.2",
            "1.2.3;id",
            "../2.3.4",
            "https://example.invalid",
            "1.2.3-patch-v1.4.0/",
        ] {
            assert!(!valid_version(v));
        }
        assert!(valid_version("1.1.16-patch-v1.4.0"));
    }
}
