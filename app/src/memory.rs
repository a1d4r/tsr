//! How much memory there is for the server, and how much it takes.

#[cfg(target_os = "macos")]
use std::sync::{
    LazyLock,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

/// For all but the cache: a server that may take less than both together gets killed.
const REST: u64 = 64 << 20;

/// What macOS knows about itself by this name. Whoever asks waits for another program.
#[cfg(target_os = "macos")]
pub fn sysctl(name: &str) -> Option<String> {
    said("/usr/sbin/sysctl", &["-n", name])
}

#[cfg(target_os = "macos")]
fn said(program: &str, arguments: &[&str]) -> Option<String> {
    let run = std::process::Command::new(program).args(arguments).output();
    let run = run.ok().filter(|run| run.status.success())?;
    Some(String::from_utf8(run.stdout).ok()?.trim().to_string())
}

/// The most the cache may be made while the server runs, in bytes.
pub fn most_cache() -> u64 {
    total().map_or(u64::MAX, |total| total.saturating_sub(REST))
}

/// In bytes: all of the machine's, or what the server's cgroup may take if that is less.
#[cfg(target_os = "linux")]
pub fn total() -> Option<u64> {
    let machine = std::fs::read_to_string("/proc/meminfo").ok()?;
    let machine = machine
        .lines()
        .find_map(|line| line.strip_prefix("MemTotal:"))?;
    let machine = machine.trim().strip_suffix(" kB")?.parse::<u64>().ok()? << 10;
    let groups = std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    // Without a limit the file says "max", or in version 1 a number no machine comes near.
    let limits = limits(&groups).into_iter().filter_map(|path| {
        let limit = std::fs::read_to_string(path).ok()?;
        limit.trim().parse::<u64>().ok()
    });
    limits.chain([machine]).min()
}

/// The files that may limit a process of these cgroups: those of its own and of all above it.
#[cfg(target_os = "linux")]
fn limits(groups: &str) -> Vec<String> {
    let mut files = Vec::new();
    for line in groups.lines() {
        let mut fields = line.splitn(3, ':').skip(1);
        let (Some(controllers), Some(path)) = (fields.next(), fields.next()) else {
            continue;
        };
        let (root, file) = match controllers {
            "" => ("/sys/fs/cgroup", "memory.max"),
            _ if controllers.split(',').any(|name| name == "memory") => {
                ("/sys/fs/cgroup/memory", "memory.limit_in_bytes")
            }
            _ => continue,
        };
        // In a container the path may be that of the host, and only the root is there.
        let mut path = path.trim_end_matches('/');
        loop {
            files.push(format!("{root}{path}/{file}"));
            match path.rfind('/') {
                Some(end) => path = &path[..end],
                None => break,
            }
        }
    }
    files
}

#[cfg(windows)]
pub fn total() -> Option<u64> {
    let memory = winsafe::GlobalMemoryStatusEx().ok()?;
    Some(memory.ullTotalPhys)
}

#[cfg(target_os = "macos")]
pub fn total() -> Option<u64> {
    static TOTAL: LazyLock<Option<u64>> = LazyLock::new(|| sysctl("hw.memsize")?.parse().ok());
    *TOTAL
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub fn total() -> Option<u64> {
    None
}

/// What the server takes now, in bytes.
#[cfg(target_os = "linux")]
pub fn taken() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let taken = status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))?;
    Some(taken.trim().strip_suffix(" kB")?.parse::<u64>().ok()? << 10)
}

#[cfg(windows)]
pub fn taken() -> Option<u64> {
    let process = winsafe::HPROCESS::GetCurrentProcess();
    let memory = process.GetProcessMemoryInfo().ok()?;
    Some(memory.WorkingSetSize as u64)
}

/// Without unsafe code only another program can tell. No film would be sent while it runs, so but for
/// the first time a thread waits for it, and the answer is the one to the question before.
#[cfg(target_os = "macos")]
pub fn taken() -> Option<u64> {
    static TAKEN: LazyLock<AtomicU64> = LazyLock::new(|| AtomicU64::new(ask()));
    static IS_ASKED: AtomicBool = AtomicBool::new(false);
    fn ask() -> u64 {
        let pid = std::process::id().to_string();
        let taken = said("/bin/ps", &["-o", "rss=", "-p", &pid]);
        taken.and_then(|taken| taken.parse().ok()).unwrap_or(0) << 10
    }
    let taken = TAKEN.load(Ordering::Relaxed);
    if !IS_ASKED.swap(true, Ordering::Relaxed) {
        let thread = std::thread::Builder::new().spawn(|| {
            TAKEN.store(ask(), Ordering::Relaxed);
            IS_ASKED.store(false, Ordering::Relaxed);
        });
        if thread.is_err() {
            IS_ASKED.store(false, Ordering::Relaxed);
        }
    }
    (taken > 0).then_some(taken)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub fn taken() -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_memory_is_known() {
        let known = cfg!(any(target_os = "linux", target_os = "macos", windows));
        for bytes in [total(), taken()] {
            assert_eq!(bytes.is_some_and(|bytes| bytes > 0), known);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn more_taken_is_noticed() {
        taken();
        let more = vec![1u8; 256 << 20];
        let is_noticed = (0..1000).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(10));
            taken().unwrap() > more.len() as u64
        });
        assert!(is_noticed);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn limits_are_looked_for_up_to_the_root() {
        for (groups, expected) in [
            ("0::/\n", &["/sys/fs/cgroup/memory.max"][..]),
            (
                "0::/system.slice/tsr.service\n",
                &[
                    "/sys/fs/cgroup/system.slice/tsr.service/memory.max",
                    "/sys/fs/cgroup/system.slice/memory.max",
                    "/sys/fs/cgroup/memory.max",
                ],
            ),
            (
                "5:cpu,cpuacct:/docker/1\n4:hugetlb,memory:/docker/1\n",
                &[
                    "/sys/fs/cgroup/memory/docker/1/memory.limit_in_bytes",
                    "/sys/fs/cgroup/memory/docker/memory.limit_in_bytes",
                    "/sys/fs/cgroup/memory/memory.limit_in_bytes",
                ],
            ),
            ("", &[]),
        ] {
            assert_eq!(limits(groups), expected, "{groups}");
        }
    }
}
