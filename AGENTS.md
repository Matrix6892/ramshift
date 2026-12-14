# RAMshift for agents

To **use the CLI in another project**, read [the run guide](skills/ramshift/SKILL.md). It is self-contained. Follow the target project's rules for commands, resources and persistent outputs.

To **work on RAMshift**, start from this directory. It is an independent Rust workspace. Linux tests exercise real processes and need a writable, executable tmpfs, a temporary filesystem backed by memory. If `/dev/shm` is unsuitable, set `RAMSHIFT_TEST_TMPDIR` to a private directory on an executable tmpfs. Keep fixtures private, disposable and outside any live arena. Use the locked dependencies.

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build --locked
bash tests/workspaces.sh "${CARGO_TARGET_DIR:-target}/debug/ramshift"
```

Preserve these behaviors when editing the CLI.

- `doctor --json` emits one versioned JSON document. Check both the exit code and the document. Compare `--fast` and exact admission near the budget boundary. Exercise at least one refusal where the command must never start.
- `run --` passes an argument vector directly, preserves the child’s output streams and returns its status. Test paths with spaces, a failed command and a timeout.
- Reuse a pool only for its own working copy. A busy slot cannot be borrowed or cleared by a second worker. Handle abandoned data conservatively.
- Keep the executable independent of service managers, administrator access and machine-specific configuration. Keep launch checks distinct from enforced resource limits in code and documentation.
- Test the growth allowance with synthetic host and cgroup readings. Never add swap to memory headroom or create real memory pressure as a test.
- Exercise `init` only in an isolated Bash process. Verify a real Cargo build, a deliberately failing test and a usable final binary after pruning. Work inside disposable storage, even when testing output in the usual target directory.
- Pruning must be a preview by default. Reject a busy or mismatched slot before removing any part of a pool.
