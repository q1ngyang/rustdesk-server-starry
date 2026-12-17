//! Bounded, structured node journal. Only locally generated status lines are
//! retained; no external log file, identifiers, addresses or user input enter it.
use super::*;
use std::collections::VecDeque;

const MAX_CHUNKS: usize = 5;
const CHUNK_BYTES: usize = 8192;
const LIFETIME: i64 = 24 * 3600;

#[derive(Default)]
struct Chunk {
    started: i64,
    bytes: usize,
    lines: Vec<String>,
}

#[derive(Default)]
pub(super) struct Diagnostics {
    chunks: VecDeque<Chunk>,
    cpu: Option<(u64, u64)>,
}

impl Diagnostics {
    fn expire(&mut self, now: i64) {
        while self
            .chunks
            .front()
            .is_some_and(|c| c.started > now || now.saturating_sub(c.started) >= LIFETIME)
        {
            self.chunks.pop_front();
        }
    }

    fn append(&mut self, now: i64, line: String) {
        self.expire(now);
        if self
            .chunks
            .back()
            .is_none_or(|c| c.bytes + line.len() + 1 > CHUNK_BYTES)
        {
            self.chunks.push_back(Chunk {
                started: now,
                ..Chunk::default()
            });
            if self.chunks.len() > MAX_CHUNKS {
                self.chunks.pop_front();
            }
        }
        let c = self.chunks.back_mut().unwrap();
        c.bytes += line.len() + 1;
        c.lines.push(line);
    }

    pub(super) fn sample(&mut self, m: Metrics, online: bool, admitted: bool) {
        let now = unix_time();
        self.append(
            now,
            format!(
                "{now} online={online} admitted={admitted} sessions={} bandwidth={} draining={}",
                m.sessions, m.bandwidth_bps, m.draining
            ),
        );
    }

    pub(super) fn snapshot(&mut self) -> Vec<String> {
        self.expire(unix_time());
        let mut out = self
            .chunks
            .iter()
            .rev()
            .flat_map(|c| c.lines.iter().rev())
            .take(200)
            .cloned()
            .collect::<Vec<_>>();
        out.reverse();
        out
    }

    #[cfg(target_os = "linux")]
    pub(super) fn system(&mut self, dir: &Path) -> Option<Value> {
        use std::{ffi::CString, os::unix::ffi::OsStrExt};
        let stat = fs::read_to_string("/proc/stat").ok()?;
        let ticks = stat
            .lines()
            .next()?
            .split_whitespace()
            .skip(1)
            .take(8)
            .map(str::parse::<u64>)
            .collect::<Result<Vec<_>, _>>()
            .ok()?;
        if ticks.len() < 5 {
            return None;
        }
        let total = ticks.iter().sum::<u64>();
        let idle = ticks[3] + ticks[4];
        let (old_total, old_idle) = self.cpu.replace((total, idle)).unwrap_or_default();
        let span = total.saturating_sub(old_total);
        let busy = span.saturating_sub(idle.saturating_sub(old_idle));
        let mem = fs::read_to_string("/proc/meminfo").ok()?;
        let read = |s| {
            mem.lines()
                .find_map(|l| l.strip_prefix(s))?
                .split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()
        };
        let ram = read("MemTotal:")?;
        let available = read("MemAvailable:")?;
        let path = CString::new(dir.as_os_str().as_bytes()).ok()?;
        let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: the path is terminated and the kernel fills the entire
        // structure on success. No uninitialized memory is read on failure.
        let disk = unsafe {
            if libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) != 0 {
                return None;
            }
            stats.assume_init()
        };
        fn percent(used: u64, total: u64) -> f64 {
            100.0 * used.min(total) as f64 / total.max(1) as f64
        }
        Some(json!({
            "cpu_percent": percent(busy, span),
            "memory_percent": percent(ram.saturating_sub(available), ram),
            "disk_percent": percent(disk.f_blocks.saturating_sub(disk.f_bfree) as u64, disk.f_blocks as u64)
        }))
    }

    #[cfg(not(target_os = "linux"))]
    pub(super) fn system(&mut self, _: &Path) -> Option<Value> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn journal_enforces_chunk_count_size_rows_and_age() {
        let mut d = Diagnostics::default();
        let now = unix_time();
        for _ in 0..1500 {
            d.append(now, "service ready".repeat(7));
        }
        assert_eq!(d.snapshot().len(), 200);
        assert_eq!(d.chunks.len(), MAX_CHUNKS);
        assert!(d.chunks.iter().all(|c| c.bytes <= CHUNK_BYTES));
        d.expire(now + LIFETIME);
        assert!(d.chunks.is_empty());
    }
}
