# daemon/（Rust bgfreeze）

叶子约定；全局边界见根 `AGENTS.md`。

## Stack

- Rust edition 2021；CI：`aarch64-linux-android`（NDK）；本地可 musl（`CROSS_ROOT`）。
- 入口：`src/main.rs`；模块：`policy` / `config` / `freezer` / `binder` / `hail` / `ipc` / `lock` / `logutil` / `procscan`。
- `policy`：纯函数不变量（uid 门闩、mode 门闩、冻/解顺序、IPC trip）；主机 `cargo test` 可跑。
- `version` 与 `module/module.prop` 对齐（`ship.sh` / `bump-version.sh` 会改 `Cargo.toml`）。

## Commands

```bash
# 仓库根
bash scripts/build-daemon.sh          # → module/bin/bgfreeze
cd daemon && cargo test               # 不变量 / 回归（无需 /dev/binder）
"$MOD/bin/bgfreeze" version|daemon|selfcheck
```

## Local rules

- 热路径：每轮至多一次 `/proc` 快照；**空黑名单 idle**（勿 dumpsys / 勿冻包）。
- 前台未知 → 本轮不冻；IPC：`ipc::run_capped` + 配额；失败熔断 → `circuit.open` + 回 `stop`。
- `mode=disable` 仅当 `allow-disable` 存在；否则写回 `stop`。
- Binder 双冻仅当 `allow-binder-freeze` 存在：冻 binder→cgroup，解 cgroup→binder；失败则 `freeze-skip`。
- cgroup-uid freeze 优先于 SIGSTOP；信号/写 cgroup.procs 前 **uid 复核**（TOCTOU）。
- 改冻结/Binder 前读 `docs/SYSTEMS_PROGRAMMING_REVIEW.md` · `docs/FULL_TOMBSTONE_FEASIBILITY.md`。
