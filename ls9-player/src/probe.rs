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
    ]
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
                "pcm_device"
            ]
        );
    }
}
