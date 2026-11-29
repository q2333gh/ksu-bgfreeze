//! Pure safety policy — no I/O, no Binder, no cgroup.
//!
//! Encodes invariants mined from CHANGELOG / INCIDENT / SYSTEMS_PROGRAMMING_REVIEW /
//! CORE_PRINCIPLES so unit/property tests can lock them without Android.

use crate::config::Mode;

/// App UIDs only. System / shared lower UIDs must never be frozen or binder-frozen.
pub const MIN_APP_UID: u32 = 10000;

/// Max am/pm/dumpsys-style calls per poll (fail-safe budget).
pub const IPC_PER_POLL: u32 = 3;

/// Trip circuit after this many binder fails in process lifetime.
pub const BINDER_FAIL_TRIP: u32 = 3;

#[inline]
pub fn uid_actionable(uid: u32) -> bool {
    uid >= MIN_APP_UID
}

/// Empty blacklist → daemon must idle (no dumpsys / no freeze work).
#[inline]
pub fn blacklist_is_idle(blacklist: &[impl AsRef<str>]) -> bool {
    blacklist.is_empty()
}

/// Effective runtime mode after gates (circuit + allow-disable).
pub fn effective_mode(requested: Mode, circuit_open: bool, allow_disable: bool) -> Mode {
    if circuit_open {
        return Mode::Stop;
    }
    if requested == Mode::Disable && !allow_disable {
        return Mode::Stop;
    }
    requested
}

/// Parse mode file contents with allow-disable hard gate (mirrors Settings::reload_mode).
pub fn parse_mode(raw: &str, circuit_open: bool, allow_disable: bool) -> Mode {
    if circuit_open {
        return Mode::Stop;
    }
    let requested = match raw.trim() {
        "disable" | "tombstone" | "hail" => Mode::Disable,
        _ => Mode::Stop,
    };
    effective_mode(requested, false, allow_disable)
}

/// Opt-in binder dual-freeze only when gate file present.
#[inline]
pub fn binder_freeze_enabled(allow_binder_freeze: bool) -> bool {
    allow_binder_freeze
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FreezeStep {
    Binder,
    Cpu,
}

/// Freeze order: binder → cgroup/CPU when dual-freeze enabled; else CPU only.
pub fn freeze_order(allow_binder: bool) -> &'static [FreezeStep] {
    if allow_binder {
        &[FreezeStep::Binder, FreezeStep::Cpu]
    } else {
        &[FreezeStep::Cpu]
    }
}

/// Thaw order: cgroup/CPU → binder (AOSP reverse of freeze).
pub fn thaw_order(allow_binder: bool) -> &'static [FreezeStep] {
    if allow_binder {
        &[FreezeStep::Cpu, FreezeStep::Binder]
    } else {
        &[FreezeStep::Cpu]
    }
}

/// Binder freeze failure must not proceed to cgroup/CPU.
#[inline]
pub fn should_cpu_freeze_after_binder(binder_ok: bool) -> bool {
    binder_ok
}

/// Lifetime binder-fail counter trips circuit at BINDER_FAIL_TRIP.
#[inline]
pub fn binder_fail_trips_circuit(fail_count: u32) -> bool {
    fail_count >= BINDER_FAIL_TRIP
}

/// Boot may keep disable only when both allow files exist.
#[inline]
#[allow(dead_code)] // used by Paths::boot_disable_allowed + tests
pub fn boot_disable_allowed(allow_disable: bool, allow_disable_on_boot: bool) -> bool {
    allow_disable && allow_disable_on_boot
}


/// Kill / swipe-away emptied the uid: sticky `frozen.*` must clear.
/// Otherwise relaunch splash is instantly WAKE-refrozen mid-init (OP12 YYB loading hang).
#[inline]
pub fn clear_frozen_when_no_pids(pid_count: usize) -> bool {
    pid_count == 0
}

/// WAKE re-freeze only after background delay, with live pids, and cgroup/CPU thawed.
/// Never re-freeze a cold start that just appeared after kill.
#[inline]
pub fn may_wake_refreeze(
    marker_frozen: bool,
    pid_count: usize,
    appears_thawed: bool,
    bg_secs: u64,
    delay_secs: u64,
) -> bool {
    marker_frozen && pid_count > 0 && appears_thawed && bg_secs >= delay_secs
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prop_uid_below_10000_never_actionable() {
        for uid in 0..MIN_APP_UID {
            assert!(
                !uid_actionable(uid),
                "system uid {uid} must never be actionable"
            );
        }
        assert!(uid_actionable(MIN_APP_UID));
        assert!(uid_actionable(MIN_APP_UID + 1));
        assert!(uid_actionable(u32::MAX));
    }

    #[test]
    fn empty_blacklist_is_idle() {
        let empty: [&str; 0] = [];
        assert!(blacklist_is_idle(&empty));
        assert!(blacklist_is_idle(&Vec::<String>::new()));
        assert!(!blacklist_is_idle(&["com.example.app"]));
    }

    #[test]
    fn circuit_open_forces_stop() {
        assert_eq!(
            effective_mode(Mode::Disable, true, true),
            Mode::Stop
        );
        assert_eq!(effective_mode(Mode::Stop, true, true), Mode::Stop);
        assert_eq!(
            parse_mode("disable", true, true),
            Mode::Stop
        );
    }

    #[test]
    fn allow_disable_gate_for_mode_disable() {
        assert_eq!(
            parse_mode("disable", false, false),
            Mode::Stop
        );
        assert_eq!(
            parse_mode("tombstone", false, false),
            Mode::Stop
        );
        assert_eq!(
            parse_mode("hail", false, false),
            Mode::Stop
        );
        assert_eq!(
            parse_mode("disable", false, true),
            Mode::Disable
        );
        assert_eq!(parse_mode("stop", false, true), Mode::Stop);
        assert_eq!(parse_mode("", false, true), Mode::Stop);
        assert_eq!(
            effective_mode(Mode::Disable, false, false),
            Mode::Stop
        );
        assert_eq!(
            effective_mode(Mode::Disable, false, true),
            Mode::Disable
        );
    }

    #[test]
    fn allow_binder_freeze_is_opt_in() {
        assert!(!binder_freeze_enabled(false));
        assert!(binder_freeze_enabled(true));
    }

    #[test]
    fn freeze_order_binder_then_cpu() {
        assert_eq!(
            freeze_order(true),
            &[FreezeStep::Binder, FreezeStep::Cpu]
        );
        assert_eq!(freeze_order(false), &[FreezeStep::Cpu]);
    }

    #[test]
    fn thaw_order_cpu_then_binder() {
        assert_eq!(
            thaw_order(true),
            &[FreezeStep::Cpu, FreezeStep::Binder]
        );
        assert_eq!(thaw_order(false), &[FreezeStep::Cpu]);
        // Dual-freeze: thaw is reverse of freeze
        let f = freeze_order(true);
        let t = thaw_order(true);
        assert_eq!(f.len(), 2);
        assert_eq!(t.len(), 2);
        assert_eq!(f[0], t[1]);
        assert_eq!(f[1], t[0]);
    }

    #[test]
    fn binder_fail_blocks_cpu_freeze() {
        assert!(!should_cpu_freeze_after_binder(false));
        assert!(should_cpu_freeze_after_binder(true));
    }

    #[test]
    fn binder_fail_trip_threshold() {
        assert!(!binder_fail_trips_circuit(0));
        assert!(!binder_fail_trips_circuit(BINDER_FAIL_TRIP - 1));
        assert!(binder_fail_trips_circuit(BINDER_FAIL_TRIP));
        assert!(binder_fail_trips_circuit(BINDER_FAIL_TRIP + 10));
    }

    #[test]
    fn boot_disable_needs_both_gates() {
        assert!(!boot_disable_allowed(false, false));
        assert!(!boot_disable_allowed(true, false));
        assert!(!boot_disable_allowed(false, true));
        assert!(boot_disable_allowed(true, true));
    }


    #[test]
    fn clear_frozen_when_no_pids_after_kill() {
        assert!(clear_frozen_when_no_pids(0));
        assert!(!clear_frozen_when_no_pids(1));
        assert!(!clear_frozen_when_no_pids(3));
    }

    #[test]
    fn wake_refreeze_requires_bg_delay_and_pids() {
        // Sticky marker + cold start (0 bg secs) must NOT refreeze splash
        assert!(!may_wake_refreeze(true, 3, true, 0, 3));
        assert!(!may_wake_refreeze(true, 3, true, 2, 3));
        assert!(!may_wake_refreeze(true, 0, true, 10, 3));
        assert!(!may_wake_refreeze(true, 3, false, 10, 3));
        assert!(!may_wake_refreeze(false, 3, true, 10, 3));
        assert!(may_wake_refreeze(true, 3, true, 3, 3));
        assert!(may_wake_refreeze(true, 1, true, 30, 3));
    }


    #[test]
    fn prop_ipc_budget_never_exceeds_limit() {
        use crate::ipc::IpcBudget;
        for limit in [0u32, 1, 3, 7] {
            let mut b = IpcBudget::new(limit);
            let mut got = 0u32;
            for _ in 0..limit.saturating_add(20) {
                if b.try_take() {
                    got += 1;
                }
            }
            assert_eq!(got, limit, "budget leaked past limit={limit}");
        }
    }
}
