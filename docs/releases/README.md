# RAMshift

[Website](https://matrix6892.github.io/ramshift/) · [По-русски](https://github.com/Matrix6892/ramshift/blob/main/README.ru.md) · [Agent guide](https://matrix6892.github.io/ramshift/releases/SKILL.md) · [Download for Linux x86-64](https://matrix6892.github.io/ramshift/releases/ramshift-0.1.0-rc.5-linux-x86_64.tar.gz) · [SHA-256](https://matrix6892.github.io/ramshift/releases/SHA256SUMS)

**Keep coding while your agents build.** RAMshift gives Rust builds and tests their own directories on `tmpfs`, a Linux filesystem backed by memory. Move temporary writes off a busy disk, reuse compiled dependencies between edits or give two agents separate build directories in the same working copy.

On RAMshift RC4, the median test run after an edit took **3.42 s with a reused slot and 21.36 s with a fresh directory**. Ordinary Cargo with a warm target took 3.61 s. All three used tmpfs. The gain comes from reusing prior work. Try RAMshift when agents usually start clean or the disk slows down during builds. [Commands and five rounds of timings](https://matrix6892.github.io/ramshift/releases/edits.json)

Ask your coding agent [which project would benefit](https://matrix6892.github.io/ramshift/llms.txt) before installing. The prompt requests a read-only assessment.

## First run

With the Linux x86-64 archive, verify its SHA-256 against a trusted copy of the release checksums, extract it, then run these commands in the extracted directory. The first command reports capacity. The second prints the temporary directory and its filesystem type, normally `tmpfs`.

```sh
./ramshift doctor && ./ramshift run -- sh -c 'echo "$TMPDIR" && stat -f -c %T "$TMPDIR"'
```

You can call the binary by absolute path from any checkout. No background service, root access or shell changes are needed.

From **source**, use a current stable Rust toolchain with Cargo and a Linux linker. Run this in the source directory, then switch to your project. Cargo normally installs into `~/.cargo/bin`. Add this directory to your `PATH` if needed.

```sh
cargo install --locked --path .
```

For a Rust project with a lockfile and enough headroom for another 512 MiB, try these commands. Replace the estimate with the actual needs of your job.

```sh
ramshift doctor --fast --reserve-bytes 536870912 &&
ramshift run --reserve-bytes 536870912 --pool=1 -- cargo test --locked
```

`run` and `doctor --fast` can skip walking a large cache when the entire filesystem's current usage fits within budget. Otherwise they measure the arena itself. Use `ramshift doctor --json` for exact usage.

Run the last command again after an edit. Reusing a target can avoid rebuilding unchanged dependencies. A regular disk-backed Cargo cache can do this too. To measure the effect of RAM, compare equally warm builds with the same compiler settings.

## Two coding agents, one working copy

With Cargo 1.91+, give one of these commands to each agent. Both use the same pool. Each active command gets a different directory for its build and temporary files.

```sh
ramshift run --pool=2 -- cargo check
ramshift run --pool=2 -- cargo test
```

RC5 briefly waits for a simultaneous allocation before starting a command. If you see `arena_lock`, wait until the other allocation finishes. Both agents share source files, CPU and memory. Allow for two builds. Avoid concurrent edits to the same files.

## Keep using normal Cargo commands

In Bash 4.2+ with Cargo 1.91+, use a trusted executable. Run `ramshift init` first to inspect the shell code.

```bash
ramshift_hook=$(ramshift init) &&
eval "$ramshift_hook" &&
cargo build && cargo test
```

Use `ramshift_off` when finished and before switching modes. This session reuses intermediate files for `build`, `check`, `test` and `clippy`. Final artifacts stay in the normal target directory. The function preserves Cargo profiles, leaves PATH and startup files alone and refuses to overwrite existing aliases or functions. Use `command cargo` for a one-off bypass. See [routing rules](https://github.com/Matrix6892/ramshift/blob/main/USAGE.md#bash-activation).

**Small machine?** Run `ramshift doctor` for the current growth allowance. With less than 2 GiB of memory headroom the default is one Cargo job. When ordinary project storage is allowed, use `ramshift_hook=$(ramshift init --lite) && eval "$ramshift_hook"` in a fresh session to place only scratch files in RAM. For a single command try `ramshift run --cargo-mode scratch --full-debug -- cargo test`. Active zram swap is visible in the report and excluded from the budget.

`cargo clean` handles the normal project directories. Preview the separate RAM cache with `ramshift prune`. After checking the paths, use `ramshift prune --apply` to remove the matching idle slots. Supply the original `--name` for a named pool.

**Migrating from RAM Arena.** The executable is `ramshift`. Review any existing limits and set them in `~/.config/ramshift/config.toml` or `$XDG_CONFIG_HOME/ramshift/config.toml`. Old caches and configuration are separate. Choose a fresh root and end an old session with `ram_arena_off`.

## Where it helps

| Situation | What RAMshift can change | What it cannot fix |
| --- | --- | --- |
| Many small writes to a slow disk | Moves Cargo build output and temporary files to memory | Source writes, dependency downloads and disk I/O from unrelated processes |
| Repeated tests in one checkout | `--pool=1` keeps a reusable target | A cold first build or changed dependencies |
| Two agents running builds | `--pool=2` separates two active targets | Shared source edits, ports or competing CPU use. Two targets can take more memory |
| Tests using temporary files | Tools honoring `TMPDIR` use the slot | Hard-coded output paths, persistent databases and logs |
| A small CI runner or container | Refuses a job if the requested headroom is unavailable | Hidden parent limits or an out-of-memory kill after startup |
| Fast SSD, CPU-bound compilation, network delays | May reduce disposable disk writes | More cores, faster downloads or a guaranteed speedup |

## Before relying on it

- Use non-interactive commands. Pipe input or redirect a file when necessary. After restoring source files in place with old timestamps, skip `--pool` or choose a new `--name` to avoid stale output.
- Use Cargo 1.91+ for pooled builds. Cargo separates intermediate files by workspace within one checkout. With older Cargo, use a fresh slot or give each workspace a distinct `--name`.
- Run **trusted commands**. The child has your normal permissions and can write to the checkout. Temporary files can be swapped to disk. This is not a sandbox.
- `--reserve-bytes` is a launch check. Memory is shared and concurrent jobs can grow after admission. Enforce hard limits separately if you need them.
- Keep final artifacts, backups and databases outside the arena. For a one-off run, copy any needed output out **before the command exits**. A pool is volatile and continues using memory until removed or the filesystem is cleared.
- The compact Cargo defaults turn off debug information in dev/test profiles and incremental compilation. Pass `--full-debug` to keep your settings.
- Use a Linux host with readable `/proc` and writable, executable `tmpfs`. Restricted containers may block supervision of child processes. A missing capability should be investigated before retrying. Native macOS and Windows are outside this release.

[CLI details and troubleshooting](https://github.com/Matrix6892/ramshift/blob/main/USAGE.md) · [Instructions for contributors and agents](https://github.com/Matrix6892/ramshift/blob/main/AGENTS.md)
