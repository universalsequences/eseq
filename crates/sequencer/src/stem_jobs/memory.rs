//! Memory budget for a running stem tool.
//!
//! Separation and structure analysis hold a whole song in memory, and some
//! stages grow with its length: on 2026-12-18 structure analysis of a
//! 31-minute track grew to 34 GiB on a 32 GiB Mac, and macOS froze and
//! panicked (watchdog timeout) three times before anyone saw why. The job
//! watch samples the tool's process group and the system's memory pressure
//! and kills the tool per [`verdict`], so a job that would take the machine
//! down fails instead; songs over [`DEFAULT_MAX_SONG_MINUTES`] are refused
//! before the tool starts.

/// `ESEQ_STEM_MEMORY_LIMIT_GB` overrides the hard ceiling.
pub const LIMIT_ENV: &str = "ESEQ_STEM_MEMORY_LIMIT_GB";

/// Share of physical memory the tool may hold whatever the pressure.
const HARD_SHARE: f64 = 0.9;
/// Under warning pressure, the share the tool may hold.
const WARN_SHARE: f64 = 0.5;
/// Under critical pressure, the tool is killed once it holds this much:
/// it is the expendable background job, so it goes before the machine does.
const CRITICAL_FLOOR: u64 = 2 << 30;

/// The hard ceiling in bytes: [`LIMIT_ENV`] if set to a positive number of
/// GiB, otherwise [`HARD_SHARE`] of physical memory. `None` when neither is
/// known.
pub fn limit_bytes() -> Option<u64> {
    if let Some(gib) = std::env::var(LIMIT_ENV).ok().and_then(|value| value.trim().parse::<f64>().ok()) {
        if gib > 0.0 {
            return Some((gib * GIB) as u64);
        }
    }
    physical_bytes().map(|bytes| (bytes as f64 * HARD_SHARE) as u64)
}

/// The kernel's memory pressure, as `kern.memorystatus_vm_pressure_level`
/// reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pressure {
    Normal,
    Warn,
    Critical,
}

/// The system's memory pressure now; `None` where it cannot be read.
pub fn pressure() -> Option<Pressure> {
    #[cfg(target_os = "macos")]
    {
        let mut level: libc::c_int = 0;
        let mut size = std::mem::size_of::<libc::c_int>();
        let ok = unsafe {
            libc::sysctlbyname(
                c"kern.memorystatus_vm_pressure_level".as_ptr(),
                (&mut level as *mut libc::c_int).cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if ok != 0 {
            return None;
        }
        // 1 normal, 2 warn, 4 critical (sys/kern_memorystatus.h).
        Some(match level {
            ..=1 => Pressure::Normal,
            2 | 3 => Pressure::Warn,
            _ => Pressure::Critical,
        })
    }
    #[cfg(not(target_os = "macos"))]
    None
}

/// Why a tool holding `used` bytes must be killed, if it must: past the
/// hard ceiling `limit`; or, with `physical` bytes of RAM, holding half of
/// it under warning pressure or [`CRITICAL_FLOOR`] under critical pressure.
/// The tool's own size alone is a poor guide (a 15-minute song peaked near
/// 34 GiB on an idle 32 GiB Mac and finished), so the system's pressure
/// decides; the ceiling catches what the pressure reading cannot.
pub fn verdict(used: u64, limit: Option<u64>, physical: Option<u64>, pressure: Option<Pressure>) -> Option<String> {
    let gib = |bytes: u64| bytes as f64 / GIB;
    if let Some(limit) = limit.filter(|limit| used > *limit) {
        return Some(format!(
            "the stem tool used {:.1} GiB, over its {:.1} GiB ceiling (set {LIMIT_ENV} to change it)",
            gib(used),
            gib(limit)
        ));
    }
    match pressure {
        Some(Pressure::Critical) if used >= CRITICAL_FLOOR => Some(format!(
            "the machine ran critically low on memory while the stem tool held {:.1} GiB",
            gib(used)
        )),
        Some(Pressure::Warn) if physical.is_some_and(|physical| used as f64 > physical as f64 * WARN_SHARE) => Some(format!(
            "the machine ran low on memory while the stem tool held {:.1} GiB, over half of it",
            gib(used)
        )),
        _ => None,
    }
}

pub fn physical_bytes() -> Option<u64> {
    #[cfg(unix)]
    unsafe {
        let pages = libc::sysconf(libc::_SC_PHYS_PAGES);
        let page = libc::sysconf(libc::_SC_PAGESIZE);
        if pages > 0 && page > 0 {
            return Some(pages as u64 * page as u64);
        }
    }
    None
}

pub const GIB: f64 = (1u64 << 30) as f64;

/// `ESEQ_STEM_MAX_MINUTES` overrides [`DEFAULT_MAX_SONG_MINUTES`].
pub const MAX_SONG_MINUTES_ENV: &str = "ESEQ_STEM_MAX_MINUTES";

/// Longest song a job splits by default. Structure analysis holds the
/// whole song: measured 2026-12-18 on a 32 GiB M1 Max, a 14.6-minute song
/// peaked near 34 GiB in it and a 31.6-minute one exhausted the machine
/// (eseq-aij4z would analyse long songs in windows).
pub const DEFAULT_MAX_SONG_MINUTES: f64 = 15.0;

/// The longest song a job may split, in seconds.
pub fn max_song_seconds() -> f64 {
    let minutes = std::env::var(MAX_SONG_MINUTES_ENV)
        .ok()
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|minutes| *minutes > 0.0)
        .unwrap_or(DEFAULT_MAX_SONG_MINUTES);
    minutes * 60.0
}

/// Memory held by every process in the group `pgid`, in bytes: the
/// physical footprint on macOS (resident plus compressed, the figure
/// Activity Monitor shows, which RSS undercounts under memory pressure),
/// resident size on Linux. `None` when it cannot be read.
#[cfg(target_os = "macos")]
pub fn group_bytes(pgid: u32) -> Option<u64> {
    use std::mem::size_of;
    let mut pids = vec![0 as libc::pid_t; 1024];
    let count = unsafe {
        libc::proc_listpgrppids(
            pgid as libc::pid_t,
            pids.as_mut_ptr().cast(),
            (pids.len() * size_of::<libc::pid_t>()) as libc::c_int,
        )
    };
    if count <= 0 {
        return None;
    }
    let mut total = 0u64;
    for &pid in &pids[..(count as usize).min(pids.len())] {
        if pid <= 0 {
            continue;
        }
        let mut info: libc::rusage_info_v2 = unsafe { std::mem::zeroed() };
        let ok = unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V2, (&mut info as *mut libc::rusage_info_v2).cast()) };
        if ok == 0 {
            total += info.ri_phys_footprint;
        }
    }
    Some(total)
}

#[cfg(target_os = "linux")]
pub fn group_bytes(pgid: u32) -> Option<u64> {
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64;
    let mut total = 0u64;
    for entry in std::fs::read_dir("/proc").ok()?.flatten() {
        let path = entry.path();
        let Ok(stat) = std::fs::read_to_string(path.join("stat")) else { continue };
        // Fields after the parenthesised command: state ppid pgrp ...
        let Some(rest) = stat.rfind(')').map(|at| &stat[at + 1..]) else { continue };
        if rest.split_whitespace().nth(2).and_then(|field| field.parse::<u32>().ok()) != Some(pgid) {
            continue;
        }
        let resident = std::fs::read_to_string(path.join("statm"))
            .ok()
            .and_then(|statm| statm.split_whitespace().nth(1).and_then(|field| field.parse::<u64>().ok()));
        total += resident.unwrap_or(0) * page;
    }
    Some(total)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn group_bytes(_pgid: u32) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const G: u64 = 1 << 30;

    #[test]
    fn the_verdict_follows_the_ceiling_and_the_systems_pressure() {
        let ram = Some(32 * G);
        assert!(verdict(30 * G, Some(29 * G), ram, Some(Pressure::Normal)).unwrap().contains("ceiling"));
        assert_eq!(verdict(25 * G, Some(29 * G), ram, Some(Pressure::Normal)), None, "big but the machine copes");
        assert_eq!(verdict(10 * G, Some(29 * G), ram, Some(Pressure::Warn)), None, "warn: not the tool's doing");
        assert!(verdict(17 * G, Some(29 * G), ram, Some(Pressure::Warn)).unwrap().contains("low on memory"));
        assert!(verdict(3 * G, Some(29 * G), ram, Some(Pressure::Critical)).unwrap().contains("critically"));
        assert_eq!(verdict(G, Some(29 * G), ram, Some(Pressure::Critical)), None, "too small to be the cause");
        assert_eq!(verdict(40 * G, None, None, None), None, "nothing known, nothing killed");
    }

    #[test]
    fn this_machines_readings_are_available() {
        #[cfg(target_os = "macos")]
        {
            assert!(pressure().is_some());
            assert!(physical_bytes().is_some());
            assert!(group_bytes(std::process::id()).is_some());
        }
    }
}
