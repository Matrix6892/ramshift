---
name: ramshift
description: Run a trusted Linux build or test in RAMshift when requested or when diagnosing temporary build I/O with the ramshift CLI. Check available memory, interpret JSON refusals and choose between disposable and reusable build directories.
---

# Run a task in RAMshift

Use the arena for regenerable files only. The command keeps its working directory, access to project files, network and user permissions. Prefer explicit `run` arguments in automation. Shell activation belongs in a user's trusted Bash session.

## Check capacity

1. From the target checkout, locate a trusted `ramshift` executable and check `ramshift --version`. A verified release binary can be called by absolute path. From a trusted source release, if installation is in scope, use `cargo install --locked --path .` and return to the target checkout. Never replace the user's Cargo executable or change mounts to make this work.
2. Select the expected **additional** bytes needed by the job using previous builds or the project's estimate. For example, to check 512 MiB, run `ramshift doctor --fast --json --reserve-bytes 536870912`. Capture stdout even if the command fails. Inspect the exit status, `schema_version`, `ready`, `admission` and `warnings`. Proceed only on exit 0 with schema 1 and `ready: true`. Treat missing or malformed output as a failed preflight. The fast check can report `capacity.arena_used_upper_bound_bytes`, which may include other users' data on the same filesystem. Use `doctor --json` without `--fast` to obtain `capacity.arena_used_bytes` when diagnosing usage.
3. On refusal, report the reason and the smallest useful next step. Wait for capacity or reduce the workload if memory is tight. If executable tmpfs is unavailable, report the requirement. Keep existing limits and mount options. Avoid retry loops and silent fallback to disk.

## Run and report

Read `capacity.growth_budget_bytes` for the current allowance for new arena files. It can be conservative in fast mode. RAMshift leaves part of the memory headroom for the compiler. On `memory_pressure`, wait or choose a smaller job. `capacity.cargo_jobs: 1` supplies a one-job default unless the environment or command specifies otherwise. Global zram readings are diagnostic only. Never count swap as additional capacity or change the machine's swap configuration.

Pass the same reserve to `run`. It checks again because available memory can change. The check does not allocate the reserve or cap future memory use. Keep the project's existing CPU, memory and time limits.

```sh
ramshift run --reserve-bytes 536870912 --max-seconds 600 -- cargo test --locked
```

- Substitute the authorized command after `--`. Pass arguments directly. Avoid constructing shell strings from project data.
- The default `--cargo-mode target` redirects the entire Cargo target. For final artifacts that must stay in the project's target directory, use `--cargo-mode build --full-debug` with Cargo 1.91 or newer. Check the resulting path. If RAM is scarce and ordinary project storage is permitted, `--cargo-mode scratch --full-debug` keeps both Cargo directories in their normal locations. Never use these two modes when writing build output to those locations is prohibited.
- Use non-interactive commands. Omit `--pool` for a one-off task or after restoring old timestamps in place. For repeated, trusted builds in the same checkout, add `--pool=1` before `--`. Files can remain in memory between runs. For two concurrent jobs on a stable checkout use `--pool=2` for each, allowing memory for both. Each active job has its own build directory. They still share sources, ports and machine resources. After a brief wait on a simultaneous allocation, `run` can refuse with `arena_lock`. If busy, wait for the owner or stop. Never remove locks or sweep shared directories.
- Use `--full-debug` if the project depends on its usual debugging or incremental compilation settings. The compact defaults change them.
- Require Cargo 1.91+ for a pool shared by multiple Cargo workspaces in one checkout. On older Cargo, omit the pool or isolate workspaces with distinct `--name` values. The default pooled target can overwrite same-named final binaries. For durable per-project results choose `--cargo-mode build` on supported Cargo.
- `ramshift prune` previews the current checkout's default pool. Match any explicit `--name`. Only use `--apply` for authorized deletion of verified disposable slots. This can remove both slots for the matching label. Do not remove an active or unrecognized cache.
- Preserve stdout, stderr and the exit code. Redact private paths, arguments and configuration before sharing logs. Report the command, any warning, whether the cache was retained, the result and any required output path. Check the actual artifact before promising delivery. A nonzero status may come from the child itself. Code 137 alone does not establish an out-of-memory kill.
