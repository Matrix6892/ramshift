# CLI reference

Use a recent Linux system with `/proc`, executable tmpfs, process file descriptors (`pidfd`) and `statx` mount IDs. A pool also needs user extended attributes on tmpfs. A container can hide ancestor memory limits or restrict these interfaces. Legacy cgroup v1 memory limits are unsupported. The command runs as your current user.

## Check a job before launch

```sh
ramshift doctor --fast --json --reserve-bytes 536870912
```

`run` and `doctor --fast` use a fresh filesystem total when even the entire tmpfs usage fits within the arena budget after allowing for the requested headroom. They also skip the cache walk when an empty arena would already fail the host, cgroup or budget check. Otherwise they count allocated blocks in the arena, counting hard-linked files once, and stop when the arena's own blocks prove a refusal. The fast report can show the filesystem upper bound on refusal. Files outside the arena cannot by themselves cause a budget refusal. They can still consume actual free space. For a full inventory total, use `doctor` without `--fast`.

The default reserve is **64 MiB** (67,108,864 bytes). It is the additional headroom to check right now. A large build may need several GiB. The check considers available host memory, visible cgroup v2 limits (memory limits applied to this group of processes), free tmpfs space, file entries and the arena's budget. It does not allocate memory, combine the estimates of concurrent jobs or prevent future exhaustion.

`doctor` does not create the arena. Exit 0 means ready at inspection time. A refusal returns 1. Invalid CLI syntax returns 2 and can print usage on stderr. For valid `doctor --json` calls, parse the one JSON document even when the result is a refusal.

| Field in schema 1 | Meaning |
| --- | --- |
| `schema_version`, `ready` | Expect the integer `1` and boolean `true` to proceed |
| `admission`, `reason` | Machine-readable decision and a human-readable explanation on refusal |
| `warnings` | Partial coverage, such as hidden cgroup ancestors |
| `root`, `reserve_bytes` | Selected path when known and the requested number of bytes |
| `capacity` | Snapshot when available, including `budget_bytes`, `tmpfs_avail_bytes` and either `arena_used_bytes` (exact) or `arena_used_upper_bound_bytes` (conservative estimate in fast mode) |

If two agents call `run` together, they briefly share one allocation lock while choosing their separate directories. Since RC5, `run` retries only that lock for about 100 ms on contention, then reports `arena_lock` if it is still busy. This happens before a child starts. The command itself is never retried. Busy build slots still cause an immediate refusal. `doctor` and `prune` do not wait for the allocation lock.

A ready report does not guarantee that a particular pool slot is free. `run` checks capacity again at allocation. Do not parse the wording of human-readable diagnostics as a machine interface.

### Automatic memory budget

The launch check is recalculated under the allocation lock. You can omit the configuration file. All quantities in JSON are bytes unless named otherwise.

| Reading | How it affects the next launch |
| --- | --- |
| `capacity.budget_bytes` | Total cache ceiling. The smaller of 8 GiB or a quarter of effective RAM. A configured `budget_bytes` replaces 8 GiB and still respects the quarter limit |
| `capacity.memory_headroom_bytes` | The smaller of available host RAM after the host reserve and the smallest visible cgroup v2 `memory.max` minus `memory.current`. The host reserve is a quarter of the larger of effective RAM and host availability |
| `capacity.growth_budget_bytes` | Additional space allowed now. The minimum of unused cache budget, free tmpfs bytes and half the memory headroom rounded up. Existing files already affect available memory. A fast upper bound on usage gives a conservative growth figure |
| `capacity.cargo_jobs` | Below 2 GiB of memory headroom, set `CARGO_BUILD_JOBS=1` unless already set. Otherwise `null` leaves the usual parallelism alone. An explicit Cargo `-j` takes precedence. The environment setting can override jobs in Cargo configuration |
| `zram` | Optional machine-wide snapshot. `devices` counts active `/dev/zramN` swap devices and `swap_used_bytes` comes from `/proc/swaps`. `original_bytes` and `memory_used_bytes` are the original size and actual RAM cost from kernel counters. Missing counters give `null` |

For example, with 512 MiB of headroom and sufficient free space, the growth allowance is 256 MiB. A 300 MiB request is blocked with `memory_pressure`. The remaining space is intended for the compiler and other processes. This is an estimate and a single compiler process can still exceed it.

[Linux zram](https://docs.kernel.org/admin-guide/blockdev/zram.html) stores compressed pages in RAM. Compression varies with the data and costs CPU time. The CLI reads statistics when available and leaves the system configuration alone. Swap capacity never increases the launch budget.

## Run a command

```sh
ramshift run --max-seconds 600 -- cargo check --locked
ramshift run --pool=1 --name backend --offline -- cargo test --locked
```

Put RAMshift options before `--`. The command and its arguments follow it. Use non-interactive commands. The child inherits your working directory, stdout and stderr. Pass input through a pipe or file. Terminal input is disconnected so background reads cannot stop the job. No shell is added.

| Switch | Behavior |
| --- | --- |
| `--reserve-bytes N` | Use the same positive byte count as in `doctor` |
| `--max-seconds N` | Deadline in seconds, default 3600. Use a positive integer |
| `--pool=1` or `--pool=2` | Retain and reuse up to one or two slots per working copy and label. All busy means refusal |
| `--name LABEL` | Separate workloads. Start with an ASCII letter or digit, then use letters, digits, dots, dashes or underscores. Up to 160 characters |
| `--offline` | Set `CARGO_NET_OFFLINE=true`. Other programs can still use the network |
| `--full-debug` | Leave Cargo debug and incremental settings unchanged |
| `--cargo-mode target` | Default. Put `CARGO_TARGET_DIR` in a private slot, including final output |
| `--cargo-mode build` | Set `CARGO_BUILD_BUILD_DIR` for intermediate files. Keep final artifacts in the project's normal location. Requires [Cargo 1.91+](https://doc.rust-lang.org/cargo/reference/build-cache.html) |
| `--cargo-mode scratch` | Leave Cargo target and build paths unchanged. Use a temporary directory for scratch files. Combine with `--full-debug` to preserve existing profiles |

The child gets a private `TMPDIR` and the Cargo paths selected above. For Zig caches, `PYTEST_DEBUG_TEMPROOT`, `GOCACHE`, `BUN_INSTALL_CACHE_DIR` and `CCACHE_DIR`, explicit environment settings take precedence. Tool-specific command-line options and programs ignoring these variables may still write elsewhere.

For pooled Cargo builds in `target` and `build` modes use Cargo 1.91+. These modes set `CARGO_BUILD_BUILD_DIR` with Cargo's [workspace path hash](https://doc.rust-lang.org/cargo/reference/config.html#buildbuild-dir). This separates intermediate outputs of independent packages with identical names in one Git checkout. The literal placeholder is resolved by Cargo. With older Cargo, avoid pooling or choose distinct `--name` values for each workspace. Final outputs in `target` mode share the slot's target directory and can overwrite each other. Use `build` for normal project-specific final paths.

**Exit codes** follow the child on normal completion. Launch failures include 126 (permission denied) and 127 (executable missing). A timeout normally yields 124, or 137 after forced termination. The child can also return these numbers itself. Check stderr before diagnosing a cause. Interrupts sent to the supervisor are forwarded to the child process group. SIGINT (Ctrl+C) normally returns 130 and SIGTERM returns 143. Forced termination can return 137. Run finite commands only. Background descendants may be terminated when the main command exits.

## Bash activation

Inspect `ramshift init` from a trusted install. In Bash 4.2+, `ramshift_hook=$(ramshift init) && eval "$ramshift_hook"` adds a temporary function for this shell only. Undo with `ramshift_off` before switching modes. No profile or binary changes are made.

- `cargo build`, `check`, `test` and `clippy` with an optional leading `+toolchain` use `run --pool=1 --cargo-mode build --full-debug`. Cargo 1.91 or newer is needed for the [separate build directory](https://doc.rust-lang.org/cargo/reference/build-cache.html). Older versions may ignore this setting. Cargo settings in project files can be overridden by the build directory environment variable. Use direct Cargo for projects that require a particular build directory.
- `ramshift_hook=$(ramshift init --lite) && eval "$ramshift_hook"` uses `run --cargo-mode scratch --full-debug` without a pool. Ordinary project storage must be allowed in both modes. The child receives the same launch check, non-interactive input rules and timeout as `run`.
- Explicit `CARGO_TARGET_DIR`, `CARGO_BUILD_TARGET_DIR` or `CARGO_BUILD_BUILD_DIR` bypass the hook. So do `--target-dir`, `--manifest-path`, `--config`, `--profile`, `--release`, `-r` before the argument separator, commands with leading global flags, aliases and other subcommands. Use `command cargo` to bypass once. A refusal or failed child is never retried.
- `cargo clean` runs directly and can leave the separate build cache in RAM. To force a rebuild after restoring older file timestamps, clear the matching pool as well. Explicit `run` is preferable in automation.

## Configuration and cleanup

Preview retained data for the **current checkout and label** with `ramshift prune`. For a named pool use `ramshift prune --name backend`. Inspect the paths before repeating with `--apply`. This permanently removes both matching slots if present, including scratch files and cached Cargo outputs. It needs the arena lock and verifies both ownership records and exclusive slot locks before deletion. It works while the budget is exhausted. It skips unrelated names and old checkout identities. Allocated bytes may differ from space freed when files have other hard links. A filesystem error during deletion can leave partial data.

Configuration is optional. Use a dedicated directory if you also run another tool that manages build caches. Use `$XDG_CONFIG_HOME/ramshift/config.toml` or `~/.config/ramshift/config.toml`. Both settings below are optional. Replace the example path with your own dedicated directory. The parent must already exist on a suitable filesystem.

```toml
# root = "/dev/shm/my-private-arena"
budget_bytes = 2147483648
```

Without `root`, the CLI checks `$XDG_RUNTIME_DIR/ramshift` and `/dev/shm/ramshift-<uid>`. An explicit root must be an absolute path without symlinks. When it already exists it must belong to you with mode 0700. Invalid configuration stops the launch. The default arena budget is the smaller of 8 GiB and a quarter of the effective memory ceiling. A configured budget is also capped at that quarter.

One-off slots are removed on normal completion. A small root directory and lock file can remain. A pool deliberately retains temporary files as well as compiled output. Its key includes the path and filesystem identity of the working copy. When extracting an archive over an existing directory with preserved timestamps, skip the pool or use a fresh `--name` to prevent stale build results. Keep unrelated files out of this tree. A forced stop of the supervisor (SIGKILL) can leave a slot behind. Inspect the path in the report and stop all users of the relevant slot before removing any retained cache. If ownership is uncertain, leave it in place. Uninstalling the CLI does not clear retained data. Use `cargo uninstall ramshift` for a normal Cargo installation, or remove only the extracted release directory for a standalone download.

| Problem | Next step |
| --- | --- |
| `config`, `unusable_root` | Check the config, ownership, executable mount options and permissions. Pick an existing suitable tmpfs or ask the operator |
| `host_reserve`, `cgroup_headroom`, `memory_pressure`, `arena_budget`, `tmpfs_bytes`, `tmpfs_inodes` | Wait for capacity, free verified disposable data or reduce the workload. Lower the estimate only if the job actually needs less |
| `arena_lock` or busy pool | Let the other allocation or job finish. Do not delete locks |
| `telemetry` | Check whether the container exposes readable process and memory information |
