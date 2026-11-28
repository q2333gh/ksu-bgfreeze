//! Freeze backends for mode=stop.
//! Prefer cgroup uid freeze (O(1)); then v1 /dev/freezer; then SIGSTOP with uid re-check.
//!
//! Layouts (research 2024–2025 / AOSP CachedAppOptimizer / OP12 ColorOS):
//! - ColorOS/OP12: `/sys/fs/cgroup/apps/uid_<uid>/cgroup.freeze`
//! - AOSP-style:   `/sys/fs/cgroup/uid_<uid>/cgroup.freeze`
//!
//! Opt-in Binder freeze (`allow-binder-freeze`): BINDER_FREEZE before cgroup;
//! thaw reverses (cgroup then binder). See docs/FULL_TOMBSTONE_FEASIBILITY.md.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::binder::{self, BinderStats};
use crate::procscan::{pid_uid, UidSnap};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    /// uid cgroup.freeze under apps/ or root cgroup (see `uid_freeze_path`)
    CgroupUid,
    /// `/dev/freezer/frozen|thaw/cgroup.procs`
    FreezerV1,
    SigStop,
}

impl Backend {
    pub fn as_str(self) -> &'static str {
        match self {
            Backend::CgroupUid => "cgroup-uid",
            Backend::FreezerV1 => "freezer-v1",
            Backend::SigStop => "sigstop",
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct FreezeResult {
    /// cgroup write (1) or pid count for v1/sigstop
    pub units: usize,
    pub binder: Option<BinderStats>,
}

pub fn detect() -> Backend {
    // O(1) probes only — never walk /sys/fs/cgroup.
    if Path::new("/sys/fs/cgroup/apps").is_dir() {
        return Backend::CgroupUid;
    }
    // AOSP CachedAppOptimizer layout sample.
    if Path::new("/sys/fs/cgroup/uid_0/cgroup.freeze").is_file() {
        return Backend::CgroupUid;
    }
    if Path::new("/dev/freezer/frozen/cgroup.procs").is_file()
        && Path::new("/dev/freezer/thaw/cgroup.procs").is_file()
    {
        return Backend::FreezerV1;
    }
    Backend::SigStop
}

/// Resolve freeze node for uid: apps/ first, then AOSP root uid_.
pub fn uid_freeze_path(uid: u32) -> Option<PathBuf> {
    let apps = PathBuf::from(format!("/sys/fs/cgroup/apps/uid_{uid}/cgroup.freeze"));
    if apps.is_file() {
        return Some(apps);
    }
    let root = PathBuf::from(format!("/sys/fs/cgroup/uid_{uid}/cgroup.freeze"));
    if root.is_file() {
        return Some(root);
    }
    None
}

fn write_one(path: &Path, data: &str) -> io::Result<()> {
    let mut f = OpenOptions::new().write(true).open(path)?;
    f.write_all(data.as_bytes())?;
    Ok(())
}

fn read_trim(path: &Path) -> io::Result<String> {
    Ok(fs::read_to_string(path)?.trim().to_string())
}

/// Freeze app uid. When `binder` is true: BINDER_FREEZE first, then CPU freeze.
pub fn freeze_uid(
    backend: Backend,
    uid: u32,
    snap: &UidSnap,
    binder: bool,
) -> io::Result<FreezeResult> {
    if uid < 10000 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "refuse system uid",
        ));
    }

    let mut out = FreezeResult::default();

    if binder {
        let st = binder::freeze_uid_pids(uid, &snap.pids)?;
        out.binder = Some(st);
    }

    let cpu: usize = match backend {
        Backend::CgroupUid => {
            let Some(p) = uid_freeze_path(uid) else {
                // App cgroup not created yet (no process) — nothing to freeze.
                return Ok(out);
            };
            write_one(&p, "1")?;
            if read_trim(&p)? != "1" {
                // Roll back binder if we set it.
                if binder {
                    let _ = binder::thaw_uid_pids(uid, &snap.pids);
                }
                return Err(io::Error::new(
                    io::ErrorKind::Other,
                    "cgroup.freeze verify-fail",
                ));
            }
            1
        }
        Backend::FreezerV1 => {
            let mut n = 0;
            for &(pid, _) in &snap.pids {
                if !pid_still_uid(pid, uid) {
                    continue;
                }
                write_one(
                    Path::new("/dev/freezer/frozen/cgroup.procs"),
                    &format!("{pid}\n"),
                )?;
                n += 1;
            }
            n
        }
        Backend::SigStop => snap.stop_running_checked(uid),
    };

    out.units = cpu;
    Ok(out)
}

/// Thaw: CPU first, then binder unfreeze (AOSP reverse order).
pub fn thaw_uid(
    backend: Backend,
    uid: u32,
    snap: &UidSnap,
    binder: bool,
) -> io::Result<FreezeResult> {
    if uid < 10000 {
        return Ok(FreezeResult::default());
    }

    let mut out = FreezeResult::default();

    let cpu = match backend {
        Backend::CgroupUid => {
            if let Some(p) = uid_freeze_path(uid) {
                write_one(&p, "0")?;
                if read_trim(&p).unwrap_or_default() == "1" {
                    return Err(io::Error::new(
                        io::ErrorKind::Other,
                        "cgroup.thaw verify-fail",
                    ));
                }
                1
            } else {
                0
            }
        }
        Backend::FreezerV1 => {
            let mut n = 0;
            for &(pid, _) in &snap.pids {
                if !pid_still_uid(pid, uid) {
                    continue;
                }
                write_one(
                    Path::new("/dev/freezer/thaw/cgroup.procs"),
                    &format!("{pid}\n"),
                )?;
                n += 1;
            }
            n
        }
        Backend::SigStop => snap.cont_all_checked(uid),
    };

    out.units = cpu;

    if binder {
        out.binder = Some(binder::thaw_uid_pids(uid, &snap.pids));
    }

    Ok(out)
}

/// true if cgroup reports frozen (cgroup-uid only); others use process state.
pub fn is_cgroup_frozen(uid: u32) -> bool {
    uid_freeze_path(uid)
        .and_then(|p| read_trim(&p).ok())
        .map(|s| s == "1")
        .unwrap_or(false)
}

fn pid_still_uid(pid: i32, want: u32) -> bool {
    pid_uid(pid).map(|u| u == want).unwrap_or(false)
}

/// Human/agent diagnostics for freeze capability on this device.
pub fn diagnose(allow_binder: bool) -> String {
    let backend = detect();
    let mut lines = vec![format!("backend={}", backend.as_str())];
    lines.push(format!(
        "apps_hierarchy={}",
        Path::new("/sys/fs/cgroup/apps").is_dir()
    ));
    lines.push(format!(
        "aosp_uid0_freeze={}",
        Path::new("/sys/fs/cgroup/uid_0/cgroup.freeze").is_file()
    ));
    lines.push(format!(
        "freezer_v1={}",
        Path::new("/dev/freezer/frozen/cgroup.procs").is_file()
    ));
    lines.push(format!("binder_freeze={}", binder::probe()));
    lines.push(format!("allow_binder_freeze={allow_binder}"));
    lines.join("\n")
}
