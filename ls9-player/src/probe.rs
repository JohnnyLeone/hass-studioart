//! Runtime facts for the "starts and exits from /tmp" check on build 3957.
//!
//! Standard library only: everything comes from `/proc` and file metadata.
//! On a system without `/proc` the fields read `unknown`.

use std::fs;

/// Key–value lines describing the running binary and the system.
pub fn report() -> Vec<(&'static str, String)> {
    let status = fs::read_to_string("/proc/self/status").unwrap_or_default();
    let field = |name: &str| {
        status
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .map(|rest| rest.trim().to_string())
            .unwrap_or_else(|| "unknown".into())
    };
    let exe = std::env::current_exe().ok();
    let size = exe
        .as_ref()
        .and_then(|path| fs::metadata(path).ok())
        .map(|meta| meta.len().to_string())
        .unwrap_or_else(|| "unknown".into());
    let meminfo = fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let mem_free = meminfo
        .lines()
        .find_map(|line| line.strip_prefix("MemFree:"))
        .map(|rest| rest.trim().to_string())
        .unwrap_or_else(|| "unknown".into());
    vec![
        ("version", env!("CARGO_PKG_VERSION").to_string()),
        ("arch", std::env::consts::ARCH.to_string()),
        ("os", std::env::consts::OS.to_string()),
        ("kernel", read_trimmed("/proc/sys/kernel/osrelease")),
        ("binary_bytes", size),
        ("vm_rss", field("VmRSS:")),
        ("vm_hwm", field("VmHWM:")),
        ("mem_free", mem_free),
        ("binder_device", exists("/dev/binder")),
        ("pcm_device", exists(crate::alsa::PLAYBACK_DEVICE)),
        // CPU used while waiting 300 ms on an empty channel: the standard
        // library's timed wait, then the sleep-based one the player uses.
        (
            "timed_wait_cpu_ms",
            wait_cpu_ms(|rx| {
                let _ = rx.recv_timeout(WAIT);
            }),
        ),
        (
            "poll_wait_cpu_ms",
            wait_cpu_ms(|rx| {
                let _ = crate::time::recv_timeout(rx, WAIT);
            }),
        ),
    ]
}

const WAIT: std::time::Duration = std::time::Duration::from_millis(300);

/// Process CPU time (user + system) in ms used by `wait`, from /proc.
fn wait_cpu_ms(wait: impl FnOnce(&std::sync::mpsc::Receiver<()>)) -> String {
    let ticks = || -> Option<u64> {
        let stat = fs::read_to_string("/proc/self/stat").ok()?;
        let fields: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
        Some(fields.get(11)?.parse::<u64>().ok()? + fields.get(12)?.parse::<u64>().ok()?)
    };
    let (_tx, rx) = std::sync::mpsc::channel();
    let before = ticks();
    wait(&rx);
    match (before, ticks()) {
        // Clock ticks are 10 ms on the LS9 and common Linux builds.
        (Some(a), Some(b)) => ((b - a) * 10).to_string(),
        _ => "unknown".into(),
    }
}

fn exists(path: &str) -> String {
    if std::path::Path::new(path).exists() {
        "yes".into()
    } else {
        "no".into()
    }
}

fn read_trimmed(path: &str) -> String {
    fs::read_to_string(path)
        .map(|text| text.trim().to_string())
        .unwrap_or_else(|_| "unknown".into())
}

#[cfg(test)]
mod tests {
    #[test]
    fn report_has_every_field() {
        let keys: Vec<_> = super::report().into_iter().map(|(k, _)| k).collect();
        assert_eq!(
            keys,
            [
                "version",
                "arch",
                "os",
                "kernel",
                "binary_bytes",
                "vm_rss",
                "vm_hwm",
                "mem_free",
                "binder_device",
                "pcm_device",
                "timed_wait_cpu_ms",
                "poll_wait_cpu_ms"
            ]
        );
    }
}
