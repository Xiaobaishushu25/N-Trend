//! Linux memory sampling and off-session glibc maintenance. No account
//! locks or changes to allocator settings on the trading path.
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

// A successful trim can discard pages without reducing fordblks. Never
// repeat just because that metric remains high. Windows use Shanghai time,
// with a buffer on both sides of all supported day and night sessions.
#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
fn idle_window(utc_seconds: i64) -> Option<i64> {
    let local = utc_seconds + 8 * 3600;
    let day = local.div_euclid(86400);
    let minute = local.rem_euclid(86400) / 60;
    match minute {
        210..420 => Some(day * 2),      // 03:30 to 07:00
        930..1170 => Some(day * 2 + 1), // 15:30 to 19:30
        _ => None,
    }
}

#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
#[derive(Default)]
struct IdleTrim {
    last_attempt: Option<i64>,
    candidate: Option<i64>,
    consecutive: u8,
}

#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
impl IdleTrim {
    fn sample(&mut self, now: i64, heap: Option<[usize; 3]>) -> Option<i64> {
        let window = idle_window(now).filter(|&window| {
            self.last_attempt.is_none_or(|last| window > last)
                && heap.is_some_and(|[used, free, _]| {
                    free >= 128 * 1024 && free.saturating_mul(3) >= used
                })
        });
        if window != self.candidate {
            self.candidate = window;
            self.consecutive = 0;
        }
        let window = window?;
        self.consecutive += 1;
        if self.consecutive < 3 {
            return None;
        }
        self.last_attempt = Some(window);
        Some(window)
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn trim_off_session(window: i64) {
    // Recheck on the worker in case the blocking queue was slow.
    if idle_window(chrono::Utc::now().timestamp()) != Some(window) {
        return;
    }
    let status = || std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let before = status();
    let start = std::time::Instant::now();
    // SAFETY: glibc manages its own free lists. This call has no pointers
    // into Rust objects. The worker holds no application locks.
    let released = unsafe { libc::malloc_trim(0) } != 0;
    let elapsed_us = start.elapsed().as_micros() as u64;
    let after = status();
    tracing::info!(target:"memory",released,elapsed_us,
        rss_before_kib=?kib(&before,"VmRSS:"),rss_after_kib=?kib(&after,"VmRSS:"),
        swap_before_kib=?kib(&before,"VmSwap:"),swap_after_kib=?kib(&after,"VmSwap:"),
        "休市空闲堆页回收");
}

#[cfg(target_os = "linux")]
pub(super) fn spawn(ctx: &std::sync::Arc<crate::state::ServerContext>) {
    use std::sync::Arc;
    let weak = Arc::downgrade(ctx);
    let monitor = weak.clone();
    // Independent of both Tokio runtimes so a stalled scheduler cannot hide
    // the very second in which paging or CPU contention occurred.
    if let Err(error) = std::thread::Builder::new().name("ntrend-pressure".into()).spawn(move || {
        let mut previous = pressure_sample();
        let mut last = std::time::Instant::now();
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            if monitor.upgrade().is_none_or(|ctx| ctx.is_shutting_down.load(std::sync::atomic::Ordering::Relaxed)) {
                break;
            }
            let current = pressure_sample();
            let elapsed_ms = last.elapsed().as_millis();
            last = std::time::Instant::now();
            let delta: [Option<u64>; 6] = std::array::from_fn(|i| current[i]?.checked_sub(previous[i]?));
            previous = current;
            if delta[0].unwrap_or(0) >= 250_000 || delta[1].unwrap_or(0) >= 5_000
                || delta[2].unwrap_or(0) > 0 || elapsed_ms >= 1250 {
                tracing::info!(target:"memory", elapsed_ms, cpu_psi_us=?delta[0], memory_psi_us=?delta[1],
                    process_majflt=?delta[2], process_cpu_ticks=?delta[3], swap_in_pages=?delta[4],
                    swap_out_pages=?delta[5], "[EXEC_PRESSURE]");
            }
        }
    }) {
        tracing::warn!(%error, "无法启动执行资源采样");
    }
    tokio::spawn(async move {
        let mut warned = false;
        #[cfg(target_env = "gnu")]
        let mut idle_trim = (std::env::var_os("NTREND_IDLE_TRIM").as_deref()
            != Some(std::ffi::OsStr::new("0")))
        .then(IdleTrim::default);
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
            #[cfg(target_env = "gnu")]
            if let Some(window) = idle_trim
                .as_mut()
                .and_then(|policy| policy.sample(chrono::Utc::now().timestamp(), heap))
            {
                if let Err(error) =
                    tokio::task::spawn_blocking(move || trim_off_session(window)).await
                {
                    tracing::warn!(target:"memory", %error, "休市内存回收任务失败");
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn trim_only_after_three_idle_samples_once_per_window() {
        let mut policy = IdleTrim::default();
        let at = |hour: i64, min: i64| (hour - 8) * 3600 + min * 60;
        let big = Some([411 * 1024, 301 * 1024, 28 * 1024]);
        for (h, m) in [
            (0, 0),
            (2, 30),
            (3, 29),
            (7, 0),
            (9, 30),
            (11, 45),
            (14, 59),
            (15, 29),
            (19, 30),
            (21, 0),
            (23, 59),
        ] {
            assert!(idle_window(at(h, m)).is_none());
        }
        for t in [at(3, 30), at(3, 31)] {
            assert_eq!(policy.sample(t, big), None);
        }
        assert!(policy.sample(at(3, 32), None).is_none());
        assert!(policy.sample(at(3, 33), big).is_none());
        assert!(policy.sample(at(3, 34), Some([0, 127 * 1024, 0])).is_none());
        assert!(policy
            .sample(at(3, 35), Some([1000 * 1024, 150 * 1024, 0]))
            .is_none());
        for h in [4, 16] {
            assert!(policy.sample(at(h, 0), big).is_none());
            assert!(policy.sample(at(h, 1), big).is_none());
            assert!(policy.sample(at(h, 2), big).is_some());
            for m in 3..60 {
                assert!(policy.sample(at(h, m), big).is_none());
            }
        }
        for m in 0..5 {
            assert!(policy.sample(at(4, m), big).is_none());
        }
    }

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

#[cfg(target_os = "linux")]
fn pressure_sample() -> [Option<u64>; 6] {
    let psi = |path| {
        std::fs::read_to_string(path)
            .ok()?
            .lines()
            .find(|s| s.starts_with("some "))?
            .split_whitespace()
            .find_map(|s| s.strip_prefix("total="))?
            .parse::<u64>()
            .ok()
    };
    let process = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let (major, cpu) = process_counters(&process);
    let vm = std::fs::read_to_string("/proc/vmstat").unwrap_or_default();
    let pages = |key: &str| {
        vm.lines()
            .find_map(|l| l.strip_prefix(key))?
            .parse::<u64>()
            .ok()
    };
    [
        psi("/proc/pressure/cpu"),
        psi("/proc/pressure/memory"),
        major,
        cpu,
        pages("pswpin "),
        pages("pswpout "),
    ]
}

#[cfg(any(test, target_os = "linux"))]
fn process_counters(stat: &str) -> (Option<u64>, Option<u64>) {
    // comm can itself contain spaces or ')'. Fields 12, 14 and 15 are
    // process majflt, utime, stime. The first token after comm is field 3.
    let mut fields = stat
        .rsplit_once(')')
        .map(|(_, s)| s)
        .unwrap_or("")
        .split_whitespace();
    let major = fields.nth(9).and_then(|s| s.parse().ok());
    let user = fields.nth(1).and_then(|s| s.parse::<u64>().ok());
    let cpu = user.and_then(|u| u.checked_add(fields.next()?.parse().ok()?));
    (major, cpu)
}

#[test]
fn process_stat_handles_thread_names_and_unavailable_samples() {
    assert_eq!(
        process_counters("42 (a ) b) R 1 2 3 4 5 6 7 8 93 0 35 12"),
        (Some(93), Some(47))
    );
    assert_eq!(process_counters(""), (None, None));
}
