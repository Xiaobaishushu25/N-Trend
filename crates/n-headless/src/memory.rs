//! Passive Linux memory sampling. No account locks, forced reclamation or
//! allocator configuration changes on the trading path.
fn kib(text: &str, key: &str) -> Option<usize> {
    let value = text.lines().find_map(|line| line.strip_prefix(key))?;
    let mut parts = value.split_whitespace();
    let n = parts.next()?.parse().ok()?;
    (parts.next() == Some("kB")).then_some(n)
}

fn pressure(available: Option<usize>) -> bool {
    available.is_some_and(|kib| kib < 256 * 1024)
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn allocator_kib() -> Option<[usize; 3]> {
    // Resolve at runtime so older glibc installations can still start.
    // SAFETY: RTLD_DEFAULT is a valid lookup handle. The non-null symbol
    // has the libc mallinfo2 ABI and is used only for a read-only sample.
    unsafe {
        let symbol = libc::dlsym(libc::RTLD_DEFAULT, c"mallinfo2".as_ptr());
        if symbol.is_null() {
            return None;
        }
        let info = std::mem::transmute::<
            *mut libc::c_void,
            unsafe extern "C" fn() -> libc::mallinfo2,
        >(symbol)();
        Some([
            info.uordblks / 1024,
            info.fordblks / 1024,
            info.hblkhd / 1024,
        ])
    }
}

#[cfg(all(target_os = "linux", not(target_env = "gnu")))]
fn allocator_kib() -> Option<[usize; 3]> {
    None
}

#[cfg(target_os = "linux")]
pub(super) fn spawn(ctx: &std::sync::Arc<crate::state::ServerContext>) {
    use std::sync::Arc;
    let weak = Arc::downgrade(ctx);
    tokio::spawn(async move {
        let mut warned = false;
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            let Some(ctx) = weak.upgrade() else { break };
            if ctx
                .is_shutting_down
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                break;
            }
            let buffers = ctx
                .services
                .history_buffer_bytes()
                .map(|v| v.map(|b| b / 1024));
            drop(ctx);
            let Ok((status, mem, heap)) = tokio::task::spawn_blocking(|| {
                (
                    std::fs::read_to_string("/proc/self/status").unwrap_or_default(),
                    std::fs::read_to_string("/proc/meminfo").unwrap_or_default(),
                    allocator_kib(),
                )
            })
            .await
            else {
                continue;
            };
            let available = kib(&mem, "MemAvailable:");
            if pressure(available) && !warned {
                tracing::warn!(target:"memory",available_kib=?available,swap_free_kib=?kib(&mem,"SwapFree:"),"系统可用内存低于 256 MiB");
            }
            warned = pressure(available);
            tracing::info!(target:"memory",
                available_kib=?available,swap_free_kib=?kib(&mem,"SwapFree:"),
                rss_kib=?kib(&status,"VmRSS:"),anonymous_kib=?kib(&status,"RssAnon:"),
                peak_rss_kib=?kib(&status,"VmHWM:"),swap_kib=?kib(&status,"VmSwap:"),
                arena_used_kib=?heap.map(|a|a[0]),arena_free_kib=?heap.map(|a|a[1]),
                allocator_mmap_kib=?heap.map(|a|a[2]),
                raw_kib=?buffers[0],analysis_kib=?buffers[1],chart_kib=?buffers[2],
                "后端内存采样");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_fields_are_not_zero_or_false_alarms() {
        let data = "MemFree: 89 kB\nMemAvailable:  262143 kB\nVmSwap: 3 MB\n";
        assert_eq!(kib(data, "MemAvailable:"), Some(262143));
        assert!(pressure(kib(data, "MemAvailable:")));
        assert!(!pressure(Some(262144)));
        assert_eq!(kib(data, "VmSwap:"), None);
        assert!(!pressure(kib(data, "SwapFree:")));
    }
}
