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
use crate::policy::{self, FreezeStep};
use crate::procscan::{pid_uid, pid_uid_matches, UidSnap};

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

/// Testable freeze pipeline: binder failure never invokes CPU; CPU failure rolls binder back.
///
/// `cpu_freeze` returning `Ok(None)` means "no cgroup node" — binder is rolled back so we
/// never leave a binder-only freeze (counterexample found 2026-11-29).
pub fn freeze_pipeline<BF, CF, RB>(
    uid: u32,
    allow_binder: bool,
    mut binder_freeze: BF,
    mut cpu_freeze: CF,
    mut binder_rollback: RB,
) -> io::Result<(usize, Option<BinderStats>)>
where
    BF: FnMut() -> io::Result<BinderStats>,
    CF: FnMut() -> io::Result<Option<usize>>,
    RB: FnMut(),
{
    if !policy::uid_actionable(uid) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "refuse system uid",
        ));
    }

    // Documented order must match policy::freeze_order.
    debug_assert_eq!(
        policy::freeze_order(allow_binder).first().copied(),
        Some(if allow_binder {
            FreezeStep::Binder
        } else {
            FreezeStep::Cpu
        })
    );

    let mut binder_stats = None;
    if allow_binder {
        match binder_freeze() {
            Ok(st) => binder_stats = Some(st),
            Err(e) => {
                // Invariant: binder fail → do not proceed to cgroup/CPU.
                debug_assert!(!policy::should_cpu_freeze_after_binder(false));
                return Err(e);
            }
        }
    }

    match cpu_freeze() {
        Ok(Some(n)) => Ok((n, binder_stats)),
        Ok(None) => {
            // No CPU target — undo binder so we don't leave a half-tombstone.
            if allow_binder {
                binder_rollback();
            }
            Ok((0, None))
        }
        Err(e) => {
            if allow_binder {
                binder_rollback();
            }
            Err(e)
        }
    }
}

/// Freeze app uid. When `binder` is true: BINDER_FREEZE first, then CPU freeze.
pub fn freeze_uid(
    backend: Backend,
    uid: u32,
    snap: &UidSnap,
    binder: bool,
) -> io::Result<FreezeResult> {
    let (units, binder_st) = freeze_pipeline(
        uid,
        binder,
        || binder::freeze_uid_pids(uid, &snap.pids),
        || cpu_freeze(backend, uid, snap),
        || {
            let _ = binder::thaw_uid_pids(uid, &snap.pids);
        },
    )?;
    Ok(FreezeResult {
        units,
        binder: binder_st,
    })
}

fn cpu_freeze(backend: Backend, uid: u32, snap: &UidSnap) -> io::Result<Option<usize>> {
    match backend {
        Backend::CgroupUid => {
            let Some(p) = uid_freeze_path(uid) else {
                // App cgroup not created yet — signal pipeline to roll binder back.
                return Ok(None);
            };
            write_one(&p, "1")?;
            if read_trim(&p)? != "1" {
                return Err(io::Error::new(
                    io::ErrorKind::Other,
                    "cgroup.freeze verify-fail",
                ));
            }
            Ok(Some(1))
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
            Ok(Some(n))
        }
        Backend::SigStop => Ok(Some(snap.stop_running_checked(uid))),
    }
}

/// Thaw: CPU first, then binder unfreeze (AOSP reverse order).
pub fn thaw_uid(
    backend: Backend,
    uid: u32,
    snap: &UidSnap,
    binder: bool,
) -> io::Result<FreezeResult> {
    if !policy::uid_actionable(uid) {
        return Ok(FreezeResult::default());
    }

    debug_assert_eq!(
        policy::thaw_order(binder),
        if binder {
            &[FreezeStep::Cpu, FreezeStep::Binder][..]
        } else {
            &[FreezeStep::Cpu][..]
        }
    );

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
    // TOCTOU: re-check /proc/pid/status Uid immediately before cgroup.procs write / signal.
    pid_uid_matches(pid_uid(pid), want)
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::io::ErrorKind;

    #[test]
    fn refuse_system_uid_never_calls_phases() {
        let binder_called = Cell::new(false);
        let cpu_called = Cell::new(false);
        let err = freeze_pipeline(
            1000,
            true,
            || {
                binder_called.set(true);
                Ok(BinderStats::default())
            },
            || {
                cpu_called.set(true);
                Ok(Some(1))
            },
            || {},
        )
        .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::PermissionDenied);
        assert!(!binder_called.get());
        assert!(!cpu_called.get());
    }

    #[test]
    fn binder_fail_does_not_proceed_to_cpu() {
        let cpu_called = Cell::new(false);
        let err = freeze_pipeline(
            10123,
            true,
            || {
                Err(io::Error::new(
                    ErrorKind::Other,
                    "binder-freeze all-fail",
                ))
            },
            || {
                cpu_called.set(true);
                Ok(Some(1))
            },
            || {},
        )
        .unwrap_err();
        assert!(err.to_string().contains("binder-freeze"));
        assert!(
            !cpu_called.get(),
            "cgroup/CPU must not run after binder failure"
        );
    }

    #[test]
    fn binder_ok_then_cpu_runs() {
        let order = Cell::new(Vec::new());
        let (n, st) = freeze_pipeline(
            10123,
            true,
            || {
                order.set({
                    let mut v = order.take();
                    v.push("binder");
                    v
                });
                Ok(BinderStats { ok: 1, fail: 0 })
            },
            || {
                order.set({
                    let mut v = order.take();
                    v.push("cpu");
                    v
                });
                Ok(Some(1))
            },
            || {},
        )
        .unwrap();
        assert_eq!(n, 1);
        assert_eq!(st.unwrap().ok, 1);
        assert_eq!(order.into_inner(), vec!["binder", "cpu"]);
    }

    #[test]
    fn missing_cpu_target_rolls_back_binder() {
        let rolled = Cell::new(false);
        let (n, st) = freeze_pipeline(
            10123,
            true,
            || Ok(BinderStats { ok: 2, fail: 0 }),
            || Ok(None),
            || rolled.set(true),
        )
        .unwrap();
        assert_eq!(n, 0);
        assert!(st.is_none());
        assert!(rolled.get(), "binder must thaw when cgroup path absent");
    }

    #[test]
    fn cpu_verify_fail_rolls_back_binder() {
        let rolled = Cell::new(false);
        let err = freeze_pipeline(
            10123,
            true,
            || Ok(BinderStats { ok: 1, fail: 0 }),
            || Err(io::Error::new(ErrorKind::Other, "cgroup.freeze verify-fail")),
            || rolled.set(true),
        )
        .unwrap_err();
        assert!(err.to_string().contains("verify-fail"));
        assert!(rolled.get());
    }

    #[test]
    fn no_binder_gate_skips_binder_phase() {
        let binder_called = Cell::new(false);
        let (n, st) = freeze_pipeline(
            10123,
            false,
            || {
                binder_called.set(true);
                Ok(BinderStats::default())
            },
            || Ok(Some(3)),
            || {},
        )
        .unwrap();
        assert_eq!(n, 3);
        assert!(st.is_none());
        assert!(!binder_called.get());
    }

    #[test]
    fn thaw_order_cpu_before_binder_policy() {
        assert_eq!(
            policy::thaw_order(true),
            &[FreezeStep::Cpu, FreezeStep::Binder]
        );
    }
}
