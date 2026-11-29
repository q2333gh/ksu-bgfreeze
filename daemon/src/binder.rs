//! BINDER_FREEZE / BINDER_GET_FROZEN_INFO via `/dev/binder` (AOSP UAPI).
//! Opt-in only — see `allow-binder-freeze`. Order: freeze binder→cgroup; thaw cgroup→binder.

use std::fs::OpenOptions;
use std::io::{self, ErrorKind};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::thread;
use std::time::Duration;

use crate::policy;
use crate::procscan::{pid_uid, pid_uid_matches};

/// Matches linux/android/binder.h `struct binder_freeze_info`.
#[repr(C)]
#[derive(Clone, Copy)]
struct BinderFreezeInfo {
    pid: u32,
    enable: u32,
    timeout_ms: u32,
}

/// Matches `struct binder_frozen_status_info`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct BinderFrozenStatusInfo {
    pid: u32,
    sync_recv: u32,
    async_recv: u32,
}

// _IOW('b', 14, binder_freeze_info) / _IOWR('b', 15, binder_frozen_status_info)
// Host glibc: Ioctl = c_ulong; Android musl: c_int — cast from u32 works on both.
const BINDER_FREEZE: libc::Ioctl = 0x400c_620e_u32 as libc::Ioctl;
const BINDER_GET_FROZEN_INFO: libc::Ioctl = 0xc00c_620f_u32 as libc::Ioctl;

const DEFAULT_TIMEOUT_MS: u32 = 500;
const EAGAIN_RETRIES: u32 = 6;
const EAGAIN_SLEEP: Duration = Duration::from_millis(25);

#[derive(Debug, Default, Clone)]
pub struct BinderStats {
    pub ok: usize,
    pub fail: usize,
}

/// Probe whether binder freeze ioctl works (self pid). Safe / no lasting freeze.
pub fn probe() -> &'static str {
    if !Path::new("/dev/binder").exists() {
        return "no_device";
    }
    let pid = std::process::id();
    match get_frozen_info(pid) {
        Ok(_) => match set_freeze(pid, false, 0) {
            Ok(()) => "ok",
            Err(_) => "get_ok_set_fail",
        },
        Err(_) => "fail",
    }
}

fn get_frozen_info(pid: u32) -> io::Result<BinderFrozenStatusInfo> {
    let f = open_binder()?;
    let mut info = BinderFrozenStatusInfo {
        pid,
        ..Default::default()
    };
    // SAFETY: ioctl with UAPI struct; kernel copies in/out.
    let rc = unsafe {
        libc::ioctl(
            f.as_raw_fd(),
            BINDER_GET_FROZEN_INFO,
            &mut info as *mut BinderFrozenStatusInfo,
        )
    };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info)
}

fn open_binder() -> io::Result<std::fs::File> {
    OpenOptions::new().read(true).write(true).open("/dev/binder")
}

fn set_freeze(pid: u32, enable: bool, timeout_ms: u32) -> io::Result<()> {
    let f = open_binder()?;
    let mut info = BinderFreezeInfo {
        pid,
        enable: u32::from(enable),
        timeout_ms,
    };
    let mut attempt = 0u32;
    loop {
        // SAFETY: BINDER_FREEZE UAPI.
        let rc = unsafe {
            libc::ioctl(
                f.as_raw_fd(),
                BINDER_FREEZE,
                &mut info as *mut BinderFreezeInfo,
            )
        };
        if rc == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EAGAIN) && attempt < EAGAIN_RETRIES && enable {
            attempt += 1;
            thread::sleep(EAGAIN_SLEEP);
            continue;
        }
        return Err(err);
    }
}

/// Freeze binder for all live pids of `uid` in `pids`. Returns counts.
/// Caller must only invoke when allow-binder-freeze is set.
pub fn freeze_uid_pids(uid: u32, pids: &[(i32, char)]) -> io::Result<BinderStats> {
    freeze_or_thaw(uid, pids, true)
}

pub fn thaw_uid_pids(uid: u32, pids: &[(i32, char)]) -> BinderStats {
    freeze_or_thaw(uid, pids, false).unwrap_or_default()
}

fn freeze_or_thaw(uid: u32, pids: &[(i32, char)], enable: bool) -> io::Result<BinderStats> {
    if !policy::uid_actionable(uid) {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            "refuse system uid binder-freeze",
        ));
    }
    let mut stats = BinderStats::default();
    let mut done: Vec<u32> = Vec::new();
    let timeout = if enable { DEFAULT_TIMEOUT_MS } else { 0 };
    for &(pid, _) in pids {
        if !pid_still_uid(pid, uid) {
            continue;
        }
        let p = pid as u32;
        match set_freeze(p, enable, timeout) {
            Ok(()) => {
                stats.ok += 1;
                if enable {
                    done.push(p);
                }
            }
            Err(_) => {
                stats.fail += 1;
                if enable && !done.is_empty() {
                    for d in &done {
                        let _ = set_freeze(*d, false, 0);
                    }
                    return Err(io::Error::new(
                        ErrorKind::Other,
                        format!("binder-freeze partial-fail uid={uid} pid={p}"),
                    ));
                }
            }
        }
    }
    if enable {
        let live: usize = pids
            .iter()
            .filter(|(p, _)| pid_still_uid(*p, uid))
            .count();
        if live > 0 && stats.ok == 0 {
            return Err(io::Error::new(
                ErrorKind::Other,
                format!(
                    "binder-freeze all-fail uid={uid} live={live} fail={}",
                    stats.fail
                ),
            ));
        }
    }
    Ok(stats)
}

fn pid_still_uid(pid: i32, want: u32) -> bool {
    // TOCTOU harden: re-read Uid before each BINDER_FREEZE ioctl.
    pid_uid_matches(pid_uid(pid), want)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuse_system_uid_binder_freeze() {
        let err = freeze_uid_pids(0, &[(1, 'S')]).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::PermissionDenied);
        let err = freeze_uid_pids(9999, &[]).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::PermissionDenied);
    }

    #[test]
    fn ioctl_request_constants_match_uapi_layout() {
        // _IOW('b', 14, 12-byte struct) / _IOWR('b', 15, 12-byte struct)
        assert_eq!(BINDER_FREEZE as u32, 0x400c_620e);
        assert_eq!(BINDER_GET_FROZEN_INFO as u32, 0xc00c_620f);
        assert_eq!(std::mem::size_of::<BinderFreezeInfo>(), 12);
        assert_eq!(std::mem::size_of::<BinderFrozenStatusInfo>(), 12);
    }
}
