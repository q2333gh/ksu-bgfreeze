# Invariants (proven by tests)

Each row is a safety invariant mined from CHANGELOG, OP12 incident notes, and systems review.  
**Prove** here means: encoded as a Rust unit/property test that fails if the invariant is broken.  
Host: `cd daemon && cargo test`.

| ID | Invariant | Source bug / fix | Guard test |
|----|-----------|------------------|------------|
| I1 | `uid < 10000` never frozen / binder-freeze refused | CORE_PRINCIPLES §7; SYSTEMS C4 | `policy::prop_uid_below_10000_never_actionable`; `freezer::refuse_system_uid_never_calls_phases`; `binder::refuse_system_uid_binder_freeze`; `procscan::prop_scan_never_indexes_system_uids` |
| I2 | Empty blacklist → idle (no freeze / dumpsys work) | v0.6.0 safe-enable | `policy::empty_blacklist_is_idle`; `main::missing_blacklist_is_empty_idle` |
| I3 | `mode=disable` only when `allow-disable` exists; else forced `stop` | v0.6.0; incident Hail path | `policy::allow_disable_gate_for_mode_disable`; `config::reload_disable_without_allow_rewrites_stop` |
| I4 | `circuit.open` forces stop mode | v0.4.1 fail-fast / circuit | `policy::circuit_open_forces_stop`; `config::circuit_forces_stop_even_with_allow` |
| I5 | `allow-binder-freeze` is opt-in (default CPU-only) | v0.6.9 | `policy::allow_binder_freeze_is_opt_in`; `freezer::no_binder_gate_skips_binder_phase` |
| I6 | Freeze order binder→cgroup; thaw cgroup→binder | v0.6.9 / AOSP CachedAppOptimizer | `policy::freeze_order_binder_then_cpu`; `policy::thaw_order_cpu_then_binder`; `freezer::binder_ok_then_cpu_runs` |
| I7 | Binder freeze failure must not proceed to cgroup | v0.6.9 freeze-skip path | `policy::binder_fail_blocks_cpu_freeze`; `freezer::binder_fail_does_not_proceed_to_cpu` |
| I8 | Binder applied but no CPU target → roll binder back (no half-tombstone) | Counterexample found 2026-11-29 in `freeze_uid` missing-cgroup path | `freezer::missing_cpu_target_rolls_back_binder`; `freezer::cpu_verify_fail_rolls_back_binder` |
| I9 | PID TOCTOU: re-check uid before signal / cgroup.procs / binder ioctl | v0.5.1; SYSTEMS C1 | `procscan::toctou_recheck_rejects_uid_mismatch`; `procscan::parse_status_extracts_uid_and_state` |
| I10 | IPC budget ≤ 3 takes per poll | v0.6.0 | `policy::prop_ipc_budget_never_exceeds_limit`; `ipc::ipc_budget_caps_at_per_poll_limit` |
| I11 | Binder-fail count ≥ 3 trips circuit | v0.6.0 / v0.4.1 | `policy::binder_fail_trip_threshold`; `ipc::binder_fail_counter_trips_at_threshold` |
| I12 | Critical / OEM packages refused for Hail disable | Incident 2026-11-28 | `hail::critical_pkgs_refused`; `hail::apply_disable_refuses_critical_without_ipc` |
| I13 | Binder-fail message patterns open circuit path | v0.4.1 `Failed transaction` storm | `hail::binder_fail_patterns_from_incident`; `ipc::looks_binder_fail_matches_storm_signatures` |
| I14 | Boot disable needs both `allow-disable` and `allow-disable-on-boot` | Incident boot constraints | `policy::boot_disable_needs_both_gates`; `config::binder_gate_and_boot_disable_files` |
| I15 | No live pids → clear sticky `frozen.*` (no WAKE on cold start splash) | OP12 YYB: blacklist → kill → relaunch stuck on loading | `policy::clear_frozen_when_no_pids_after_kill` |
| I16 | WAKE re-freeze needs bg delay + pids + thawed | Same hang; WAKE bypassed DELAY | `policy::wake_refreeze_requires_bg_delay_and_pids` |
| I17 | ColorOS `ResumedActivity:` parses as FG | OP12 `fg-unknown` storm blocked thaw | `main::extract_pkg_coloros_resumed_activity` |

## Counterexamples found

| Finding | Status |
|---------|--------|
| `freeze_uid` with `allow_binder`: binder succeeded, `uid_freeze_path` missing → returned `Ok` **leaving binder frozen** (half-tombstone) | **Fixed** via `freeze_pipeline` rollback on `Ok(None)` / CPU `Err` |
| Sticky `frozen.*` + WAKE after swipe-kill relaunch freezes splash mid-init; ColorOS `ResumedActivity:` unread → `fg-unknown` blocks thaw | **Fixed** v0.6.11: clear-frozen on no-pids; WAKE gated by DELAY; parse `ResumedActivity:` |
| `docs/INDUSTRY_COMPARE.md` still said module has no Binder freeze (pre-v0.6.9) | **Docs updated** |
| `docs/FEASIBILITY.md` claimed POC is SIGSTOP-only | **Deleted** (superseded by `FULL_TOMBSTONE_FEASIBILITY.md`) |

## Out of scope for host `cargo test`

- Real `/dev/binder` ioctl success on non-Android hosts (probe returns `no_device` / `fail`)
- Live cgroup.freeze write-back on host
- WebUI `/proc` walk ban (shell; covered by module AGENTS + incident, not Rust)
