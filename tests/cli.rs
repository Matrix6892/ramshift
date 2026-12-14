use serde_json::Value;
use std::{
    env, fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Output},
    time::{Duration, Instant},
};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;
struct Fixture(tempfile::TempDir);

impl Fixture {
    fn new() -> Result<Self> {
        let base = env::var_os("RAMSHIFT_TEST_TMPDIR").unwrap_or_else(|| "/dev/shm".into());
        let fixture = Self(
            tempfile::Builder::new()
                .permissions(fs::Permissions::from_mode(0o700))
                .tempdir_in(base)?,
        );
        fs::create_dir(fixture.path().join("ramshift"))?;
        fixture.config(&format!("root = {:?}", fixture.root()))?;
        Ok(fixture)
    }
    fn path(&self) -> &Path {
        self.0.path()
    }
    fn root(&self) -> PathBuf {
        self.path().join("slots")
    }
    fn config(&self, text: &str) -> Result {
        Ok(fs::write(self.path().join("ramshift/config.toml"), text)?)
    }
    fn cli(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ramshift"));
        cmd.current_dir(self.path())
            .env("XDG_CONFIG_HOME", self.path())
            .env("XDG_RUNTIME_DIR", self.path())
            .env("FIXTURE", self.path());
        cmd
    }
    fn output(&self, args: &[&str], code: i32) -> Result<Output> {
        let output = self.cli().args(args).output()?;
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        Ok(output)
    }
    fn doctor(&self, extra: &[&str], code: i32) -> Result<Value> {
        let mut args = vec!["doctor", "--json"];
        args.extend(extra);
        Ok(serde_json::from_slice(&self.output(&args, code)?.stdout)?)
    }
}

#[test]
fn default_reserve_and_failure_agree_without_starting_or_creating_root() -> Result {
    let f = Fixture::new()?;
    let info = f.doctor(&[], 0)?;
    assert_eq!(info["schema_version"], 1);
    assert_eq!(info["reserve_bytes"], 64 * 1024 * 1024);
    assert_eq!(info["ready"], true);
    assert!(info["warnings"].is_array());
    f.config(&format!("root = {:?}\nbudget_bytes = 1024", f.root()))?;
    assert_eq!(f.doctor(&[], 1)?["admission"], "arena_budget");
    f.output(&["run", "--", "/usr/bin/touch", "started"], 1)?;
    assert_eq!(f.doctor(&["--reserve-bytes", "1024"], 0)?["ready"], true);
    assert!(!f.root().exists() && !f.path().join("started").exists());
    Ok(())
}

#[test]
fn bad_configuration_and_unusable_root_report_json() -> Result {
    let f = Fixture::new()?;
    for text in [
        "root = [",
        "root = 'relative'",
        "budget_bytes = 0",
        "typo = 2",
        "root = '/proc'",
    ] {
        f.config(text)?;
        let report = f.doctor(&[], 1)?;
        assert_eq!(report["ready"], false);
        assert!(report["reason"].as_str().is_some_and(|m| !m.is_empty()));
        assert!(report["warnings"].is_array());
        f.output(&["run", "--", "/usr/bin/touch", "started"], 1)?;
    }
    assert!(!f.path().join("started").exists());
    Ok(())
}

#[test]
fn transient_slot_env_argv_exit_and_cleanup() -> Result {
    let f = Fixture::new()?;
    let body = r#"set -eu
        test -d "$CARGO_TARGET_DIR" && test -d "$TMPDIR"
        test "$CARGO_INCREMENTAL:$CARGO_PROFILE_DEV_DEBUG:$CARGO_PROFILE_TEST_DEBUG:$CARGO_NET_OFFLINE" = 0:0:0:true
        test "$1" = 'a; touch unexpected'
        ln -s "$FIXTURE" "$TMPDIR/link"
        exit 53"#;
    f.output(
        &[
            "run",
            "--name",
            "one",
            "--offline",
            "--",
            "/bin/sh",
            "-c",
            body,
            "sh",
            "a; touch unexpected",
        ],
        53,
    )?;
    assert!(!f.path().join("unexpected").exists());
    assert_eq!(fs::read_dir(f.root())?.count(), 1);
    f.output(&["run", "--", "/no/such/program"], 127)?;
    f.output(&["run", "--", "/bin/sh", "-c", "kill -TERM $$"], 143)?;
    Ok(())
}

#[test]
fn pool_identity_reuse_and_exclusion() -> Result {
    let f = Fixture::new()?;
    let first = f.output(
        &[
            "run",
            "--pool=1",
            "--",
            "/bin/sh",
            "-ec",
            r#"echo saved > "$CARGO_TARGET_DIR/cache"; printf %s "$CARGO_TARGET_DIR""#,
        ],
        0,
    )?;
    let target = PathBuf::from(String::from_utf8(first.stdout)?);
    let next = f.output(
        &[
            "run",
            "--pool=1",
            "--",
            "/bin/sh",
            "-ec",
            r#"cat "$CARGO_TARGET_DIR/cache""#,
        ],
        0,
    )?;
    assert_eq!(next.stdout, b"saved\n");
    let lock = fs::File::open(target.parent().ok_or("slot")?.join(".active.lock"))?;
    lock.try_lock()?;
    f.output(&["run", "--pool=1", "--", "/usr/bin/touch", "started"], 1)?;
    let second = f.output(
        &[
            "run",
            "--pool=2",
            "--",
            "/usr/bin/printenv",
            "CARGO_TARGET_DIR",
        ],
        0,
    )?;
    assert_ne!(
        String::from_utf8(second.stdout)?.trim(),
        target.to_str().ok_or("utf8")?
    );
    drop(lock);
    assert!(!f.path().join("started").exists());
    let root_lock = fs::File::open(f.root().join(".arena.lock"))?;
    root_lock.try_lock()?;
    assert_eq!(f.doctor(&[], 1)?["admission"], "arena_lock");
    f.output(&["run", "--", "/usr/bin/touch", "started"], 1)?;
    assert!(!f.path().join("started").exists());
    Ok(())
}

#[test]
fn timeout_reaps_descendants_before_removing_slot() -> Result {
    let f = Fixture::new()?;
    let start = Instant::now();
    f.output(
        &[
            "run",
            "--max-seconds",
            "1",
            "--",
            "/bin/sh",
            "-c",
            "setsid /bin/sleep 30 & echo $! > pid; wait",
        ],
        124,
    )?;
    assert!(start.elapsed() < Duration::from_secs(10));
    let pid = fs::read_to_string(f.path().join("pid"))?;
    assert!(!Path::new("/proc").join(pid.trim()).exists());
    assert_eq!(fs::read_dir(f.root())?.count(), 1);
    Ok(())
}

#[test]
fn reject_symlinks_and_preserve_replaced_slot() -> Result {
    let f = Fixture::new()?;
    symlink(f.path(), f.root())?;
    f.doctor(&[], 1)?;
    fs::remove_file(f.root())?;
    let body = r#"slot=${TMPDIR%/*}; mv "$slot" "$FIXTURE/moved"; mkdir -m 700 "$slot"; touch "$slot/foreign""#;
    let output = f.output(&["run", "--", "/bin/sh", "-ec", body], 0)?;
    assert!(String::from_utf8_lossy(&output.stderr).contains("retained"));
    assert!(
        fs::read_dir(f.root())?
            .filter_map(|entry| entry.ok())
            .any(|e| e.path().join("foreign").exists())
    );
    Ok(())
}

#[test]
fn version_help_flags_and_full_debug() -> Result {
    let f = Fixture::new()?;
    assert_eq!(
        f.output(&["--version"], 0)?.stdout,
        concat!("ramshift ", env!("CARGO_PKG_VERSION"), "\n").as_bytes()
    );
    assert!(String::from_utf8(f.output(&["--help"], 0)?.stdout)?.contains("doctor"));
    for args in [
        vec!["run", "--name", "../escape", "--", "/bin/true"],
        vec!["run", "--pool=3", "--", "/bin/true"],
        vec!["run", "--reserve-bytes", "0", "--", "/bin/true"],
        vec!["run", "--max-seconds", "0", "--", "/bin/true"],
        vec!["run", "/bin/true"],
    ] {
        f.output(&args, 2)?;
    }
    assert!(!f.root().exists());
    let output = f
        .cli()
        .env("CARGO_PROFILE_DEV_DEBUG", "2")
        .args([
            "run",
            "--full-debug",
            "--",
            "/usr/bin/printenv",
            "CARGO_PROFILE_DEV_DEBUG",
        ])
        .output()?;
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"2\n");
    Ok(())
}

#[test]
fn unavailable_tmpfs_reports_a_stable_schema_and_hint() -> Result {
    let f = Fixture::new()?;
    let healthy = f.doctor(&[], 0)?;
    f.config("root = '/proc/ramshift-missing-root'")?;
    let held = f.doctor(&[], 1)?;
    assert_eq!(
        healthy
            .as_object()
            .ok_or("object")?
            .keys()
            .collect::<Vec<_>>(),
        held.as_object().ok_or("object")?.keys().collect::<Vec<_>>()
    );
    assert_eq!(held["admission"], "unusable_root");
    assert_eq!(held["ready"], false);
    assert!(
        held["reason"]
            .as_str()
            .ok_or("reason")?
            .contains("writable executable tmpfs")
    );
    assert!(held["capacity"].is_null());
    Ok(())
}

#[test]
fn checkout_subdirectories_share_a_pool_and_other_checkouts_do_not() -> Result {
    let f = Fixture::new()?;
    let checkout = f.path().join("checkout");
    let nested = checkout.join("src");
    let other = f.path().join("other");
    fs::create_dir_all(&nested)?;
    fs::create_dir(&other)?;
    // Model the checkout marker of a linked worktree, without invoking git.
    fs::write(checkout.join(".git"), "gitdir: ../metadata\n")?;
    let target = |dir: &Path| -> Result<Vec<u8>> {
        let output = f
            .cli()
            .current_dir(dir)
            .args([
                "run",
                "--name",
                "shared",
                "--pool=1",
                "--",
                "/usr/bin/printenv",
                "CARGO_TARGET_DIR",
            ])
            .output()?;
        assert!(output.status.success(), "{output:?}");
        Ok(output.stdout)
    };
    assert_eq!(target(&checkout)?, target(&nested)?);
    assert_ne!(target(&checkout)?, target(&other)?);
    Ok(())
}

#[test]
fn pool_rejects_replaced_lock_and_preserves_cache() -> Result {
    let f = Fixture::new()?;
    let out = f.output(
        &[
            "run",
            "--pool=1",
            "--",
            "/usr/bin/printenv",
            "CARGO_TARGET_DIR",
        ],
        0,
    )?;
    let target = PathBuf::from(String::from_utf8(out.stdout)?.trim());
    let lock = target.parent().ok_or("slot")?.join(".active.lock");
    fs::write(target.join("keep"), "data")?;
    fs::rename(&lock, lock.with_file_name("original.lock"))?;
    fs::copy(lock.with_file_name("original.lock"), &lock)?;
    let held = f.output(&["run", "--pool=1", "--", "/usr/bin/touch", "started"], 1)?;
    assert!(String::from_utf8_lossy(&held.stderr).contains("lock inode changed"));
    assert!(!f.path().join("started").exists());
    assert_eq!(fs::read_to_string(target.join("keep"))?, "data");
    Ok(())
}

#[test]
fn forced_timeout_and_wrapper_interrupt_release_the_slot() -> Result {
    let f = Fixture::new()?;
    f.output(
        &[
            "run",
            "--max-seconds",
            "1",
            "--",
            "/bin/sh",
            "-c",
            "trap '' TERM; exec sleep 20",
        ],
        137,
    )?;
    f.output(
        &[
            "run",
            "--",
            "/bin/sh",
            "-c",
            "kill -INT \"$PPID\"; exec sleep 20",
        ],
        130,
    )?;
    assert_eq!(fs::read_dir(f.root())?.count(), 1);
    Ok(())
}

#[test]
fn invalid_config_does_not_echo_its_content() -> Result {
    let f = Fixture::new()?;
    f.config("typo = 'sensitive-value'")?;
    let report = f.doctor(&[], 1)?;
    assert_eq!(report["admission"], "config");
    let reason = report["reason"].as_str().ok_or("missing error")?;
    assert!(reason.contains("config.toml"));
    assert!(!reason.contains("sensitive-value"));
    Ok(())
}

#[test]
fn stopping_the_supervisor_reaps_the_group_and_removes_scratch() -> Result {
    let f = Fixture::new()?;
    f.output(
        &[
            "run",
            "--max-seconds",
            "5",
            "--",
            "/bin/sh",
            "-c",
            r#"sleep 8 & echo $! > pid; kill -TERM "$PPID"; wait"#,
        ],
        143,
    )?;
    let pid = fs::read_to_string(f.path().join("pid"))?;
    assert!(!Path::new("/proc").join(pid.trim()).exists());
    assert_eq!(fs::read_dir(f.root())?.count(), 1);
    Ok(())
}

#[test]
fn same_path_replacement_gets_a_fresh_target() -> Result {
    let f = Fixture::new()?;
    let work = f.path().join("work");
    let target = || -> Result<Vec<u8>> {
        let output = f
            .cli()
            .current_dir(&work)
            .args([
                "run",
                "--pool=1",
                "--",
                "/usr/bin/printenv",
                "CARGO_TARGET_DIR",
            ])
            .output()?;
        assert!(output.status.success(), "{output:?}");
        Ok(output.stdout)
    };
    fs::create_dir(&work)?;
    let first = target()?;
    fs::write(work.join("new-file"), "edited")?;
    assert_eq!(target()?, first);
    fs::rename(&work, f.path().join("previous"))?;
    fs::create_dir(&work)?;
    assert_ne!(target()?, first);
    Ok(())
}

#[test]
fn multiple_names_for_the_same_file_consume_one_allocation() -> Result {
    let f = Fixture::new()?;
    f.output(&["run", "--", "/bin/true"], 0)?;
    let path = f.root().join("artifact");
    fs::write(&path, [7u8; 8192])?;
    let before = f.doctor(&[], 0)?["capacity"]["arena_used_bytes"]
        .as_u64()
        .ok_or("usage")?;
    assert!(before >= 8192);
    fs::create_dir(f.root().join("nested"))?;
    fs::hard_link(&path, f.root().join("nested/copy"))?;
    f.config(&format!(
        "root = {:?}\nbudget_bytes = {}",
        f.root(),
        before + 1
    ))?;
    let info = f.doctor(&["--reserve-bytes", "1"], 0)?;
    assert_eq!(info["capacity"]["arena_used_bytes"], before);
    f.output(&["run", "--reserve-bytes", "1", "--", "/bin/true"], 0)?;
    Ok(())
}

#[test]
fn piped_input_reaches_the_child_unchanged() -> Result {
    use std::{io::Write, process::Stdio};
    let f = Fixture::new()?;
    let mut child = f
        .cli()
        .args(["run", "--max-seconds", "5", "--", "/bin/cat"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let payload = b"first\nsecond\x00last";
    child
        .stdin
        .take()
        .ok_or("child stdin missing")?
        .write_all(payload)?;
    let output = child.wait_with_output()?;
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, payload);
    Ok(())
}

#[test]
fn changes_outside_the_pool_are_visible_at_the_next_launch() -> Result {
    let f = Fixture::new()?;
    f.config(&format!("root = {:?}\nbudget_bytes = 1048576", f.root()))?;
    f.output(&["run", "--reserve-bytes", "1048576", "--", "/bin/true"], 0)?;
    let allocation = f.root().join("external");
    fs::write(&allocation, "occupied")?;
    let failure = f.output(
        &[
            "run",
            "--reserve-bytes",
            "1048576",
            "--",
            "/usr/bin/touch",
            "started",
        ],
        1,
    )?;
    assert!(String::from_utf8_lossy(&failure.stderr).contains("arena_budget"));
    assert!(!f.path().join("started").exists());
    fs::remove_file(&allocation)?;
    fs::write(f.path().join("unrelated"), "on the same filesystem")?;
    f.output(&["run", "--reserve-bytes", "1048576", "--", "/bin/true"], 0)?;
    Ok(())
}

#[test]
fn fast_checks_are_fresh_and_fall_back_to_exact_accounting() -> Result {
    let f = Fixture::new()?;
    f.output(&["run", "--", "/bin/true"], 0)?;
    let exact = f.doctor(&[], 0)?;
    let fast = f.doctor(&["--fast"], 0)?;
    assert_eq!(fast["ready"], exact["ready"]);
    let count = &fast["capacity"];
    assert_ne!(
        count["arena_used_bytes"].is_number(),
        count["arena_used_upper_bound_bytes"].is_number()
    );
    fs::write(f.path().join("outside"), "neighbour")?;
    f.config(&format!("root = {:?}\nbudget_bytes = 65536", f.root()))?;
    let args = ["--fast", "--reserve-bytes", "65536"];
    let report = f.doctor(&args, 0)?;
    assert_eq!(report["capacity"]["arena_used_bytes"], 0);
    let extra = f.root().join("new-file");
    fs::write(&extra, "allocated")?;
    assert_eq!(f.doctor(&args, 1)?["admission"], "arena_budget");
    fs::remove_file(extra)?;
    assert_eq!(f.doctor(&args, 0)?["ready"], true);
    Ok(())
}

#[test]
fn pruning_is_scoped_explicit_and_works_while_over_budget() -> Result {
    let f = Fixture::new()?;
    f.output(&["prune", "--apply"], 0)?;
    assert!(!f.root().exists());
    let target = |name| -> Result<PathBuf> {
        let out = f.output(
            &[
                "run",
                "--pool=1",
                "--name",
                name,
                "--",
                "/usr/bin/printenv",
                "CARGO_TARGET_DIR",
            ],
            0,
        )?;
        Ok(PathBuf::from(String::from_utf8(out.stdout)?.trim()))
    };
    let keep = target("other")?;
    let remove = target("this")?;
    let slot = remove.parent().ok_or("slot")?;
    let external = f.path().join("sentinel");
    fs::write(&external, "keep")?;
    symlink(&external, remove.join("symlink"))?;
    fs::write(remove.join("cache"), "rebuild")?;
    f.config(&format!("root = {:?}\nbudget_bytes = 1", f.root()))?;
    assert_eq!(f.doctor(&[], 1)?["admission"], "arena_budget");
    let report = f.output(&["prune", "--name", "this"], 0)?;
    assert!(String::from_utf8(report.stdout)?.contains("Would remove"));
    assert!(remove.join("cache").is_file());
    f.output(&["prune", "--apply", "--name", "this"], 0)?;
    assert_eq!(fs::read_to_string(external)?, "keep");
    assert!(!slot.exists());
    assert!(keep.exists());
    Ok(())
}

#[test]
fn pruning_stops_before_deleting_if_any_slot_is_busy_or_invalid() -> Result {
    let f = Fixture::new()?;
    let allocate = || -> Result<PathBuf> {
        let out = f.output(
            &[
                "run",
                "--pool=2",
                "--",
                "/usr/bin/printenv",
                "CARGO_TARGET_DIR",
            ],
            0,
        )?;
        Ok(PathBuf::from(String::from_utf8(out.stdout)?.trim())
            .parent()
            .ok_or("slot")?
            .to_owned())
    };
    let one = allocate()?;
    let first = fs::File::open(one.join(".active.lock"))?;
    first.try_lock()?;
    let two = allocate()?;
    drop(first);
    let second = fs::File::open(two.join(".active.lock"))?;
    second.try_lock()?;
    f.output(&["prune", "--apply"], 1)?;
    drop(second);
    assert!(one.exists() && two.exists());
    fs::write(two.join(".pool-origin"), "other")?;
    f.output(&["prune", "--apply"], 1)?;
    assert!(one.exists() && two.exists());
    Ok(())
}

#[test]
fn build_and_scratch_preserve_final_output_and_respect_explicit_jobs() -> Result {
    let f = Fixture::new()?;
    for mode in ["build", "scratch"] {
        let output = f
            .cli()
            .env("CARGO_TARGET_DIR", "original output")
            .env("CARGO_BUILD_JOBS", "3")
            .env_remove("CARGO_BUILD_BUILD_DIR")
            .args([
                "run",
                "--cargo-mode",
                mode,
                "--",
                "/bin/sh",
                "-ec",
                r#"
                test "$CARGO_TARGET_DIR" = "original output"
                test "$CARGO_BUILD_JOBS" = "3"
                test -d "$TMPDIR"
                if test "$1" = build; then
                    test -d "$CARGO_BUILD_BUILD_DIR"
                    test "$CARGO_BUILD_BUILD_DIR" = "${TMPDIR%/*}/build"
                else
                    test -z "${CARGO_BUILD_BUILD_DIR+x}"
                fi
            "#,
                "child",
                mode,
            ])
            .output()?;
        assert!(output.status.success(), "{output:?}");
    }
    let info = f.doctor(&[], 0)?;
    let cap = &info["capacity"];
    assert!(
        cap["growth_budget_bytes"].as_u64().ok_or("growth")?
            <= cap["budget_bytes"].as_u64().ok_or("budget")?
    );
    assert!(info["zram"].is_null() || info["zram"]["devices"].is_number());
    Ok(())
}

#[test]
fn shared_tmpfs_noise_and_deep_writes_keep_admission_consistent() -> Result {
    let f = Fixture::new()?;
    f.output(&["run", "--", "true"], 0)?;
    let deep = f.root().join("crate/debug/objects");
    fs::create_dir_all(&deep)?;
    let object = deep.join("incremental.o");
    let block = usize::try_from(rustix::fs::statvfs(&deep)?.f_frsize)?;
    fs::write(&object, vec![1; block])?;
    fs::hard_link(&object, f.root().join("linked"))?;
    fs::write(f.path().join("neighbour"), [2; 32768])?;
    let usage = f.doctor(&[], 0)?["capacity"]["arena_used_bytes"]
        .as_u64()
        .ok_or("missing exact size")?;
    f.config(&format!(
        "root = {:?}\nbudget_bytes = {}",
        f.root(),
        usage + 4096
    ))?;
    for (bytes, code) in [(block, 0), (block + 1, 1), (block, 0)] {
        fs::write(&object, vec![1; bytes])?;
        let exact = f.doctor(&["--reserve-bytes", "4096"], code)?;
        let fast = f.doctor(&["--fast", "--reserve-bytes", "4096"], code)?;
        assert_eq!(fast["admission"], exact["admission"]);
        f.output(
            &["run", "--reserve-bytes", "4096", "--", "touch", "started"],
            code,
        )?;
        assert_eq!(f.path().join("started").exists(), code == 0);
        if code == 0 {
            fs::remove_file(f.path().join("started"))?;
        }
    }
    Ok(())
}

#[test]
fn fast_and_run_respect_exact_boundary_with_foreign_files_and_hardlinks() -> Result {
    let f = Fixture::new()?;
    f.output(&["run", "--pool=1", "--", "/bin/true"], 0)?;
    let a = f.root().join("a");
    let b = f.root().join("b");
    fs::create_dir(&a)?;
    fs::create_dir(&b)?;
    let first = a.join("blob");
    fs::write(&first, [9u8; 16_384])?;
    for i in 0..8 {
        fs::hard_link(&first, b.join(format!("link-{i}")))?;
    }
    fs::write(f.path().join("foreign"), [3u8; 65_536])?;
    let exact = f.doctor(&[], 0)?["capacity"]["arena_used_bytes"]
        .as_u64()
        .ok_or("usage")?;
    assert!(exact >= 16_384);
    let reserve = 4096u64;
    let reserve_arg = reserve.to_string();

    f.config(&format!(
        "root = {:?}\nbudget_bytes = {}",
        f.root(),
        exact + reserve
    ))?;
    let admit = f.doctor(&["--fast", "--reserve-bytes", &reserve_arg], 0)?;
    assert_eq!(admit["capacity"]["arena_used_bytes"], exact);
    f.output(
        &[
            "run",
            "--pool=1",
            "--reserve-bytes",
            &reserve_arg,
            "--",
            "/bin/true",
        ],
        0,
    )?;

    f.config(&format!(
        "root = {:?}\nbudget_bytes = {}",
        f.root(),
        exact + reserve - 1
    ))?;
    let exact_refusal = f.doctor(&["--reserve-bytes", &reserve_arg], 1)?;
    assert_eq!(exact_refusal["admission"], "arena_budget");
    assert_eq!(exact_refusal["capacity"]["arena_used_bytes"], exact);
    let fast_refusal = f.doctor(&["--fast", "--reserve-bytes", &reserve_arg], 1)?;
    assert_eq!(fast_refusal["admission"], "arena_budget");
    assert!(
        fast_refusal["capacity"]["arena_used_upper_bound_bytes"]
            .as_u64()
            .is_some_and(|bound| bound >= exact)
    );
    f.output(
        &[
            "run",
            "--pool=1",
            "--reserve-bytes",
            &reserve_arg,
            "--",
            "/usr/bin/touch",
            "started",
        ],
        1,
    )?;
    assert!(!f.path().join("started").exists());

    fs::remove_file(&first)?;
    for i in 0..8 {
        fs::remove_file(b.join(format!("link-{i}")))?;
    }
    assert_eq!(
        f.doctor(&["--fast", "--reserve-bytes", &reserve_arg], 0)?["ready"],
        true
    );
    f.output(
        &[
            "run",
            "--pool=1",
            "--reserve-bytes",
            &reserve_arg,
            "--",
            "/bin/true",
        ],
        0,
    )?;
    Ok(())
}

#[test]
fn budget_below_reserve_refuses_consistently_with_populated_arena() -> Result {
    let f = Fixture::new()?;
    f.output(&["run", "--pool=1", "--", "/bin/true"], 0)?;
    fs::write(f.root().join("payload"), [5u8; 8192])?;
    let exact = f.doctor(&[], 0)?["capacity"]["arena_used_bytes"]
        .as_u64()
        .ok_or("usage")?;
    f.config(&format!("root = {:?}\nbudget_bytes = 4096", f.root()))?;
    let fast = f.doctor(&["--fast", "--reserve-bytes", "8192"], 1)?;
    assert_eq!(fast["admission"], "arena_budget");
    let full = f.doctor(&["--reserve-bytes", "8192"], 1)?;
    assert_eq!(full["admission"], "arena_budget");
    assert_eq!(full["capacity"]["arena_used_bytes"], exact);
    f.output(
        &[
            "run",
            "--pool=1",
            "--reserve-bytes",
            "8192",
            "--",
            "/usr/bin/touch",
            "started",
        ],
        1,
    )?;
    assert!(!f.path().join("started").exists());
    Ok(())
}

#[test]
fn overlapping_allocations_wait_without_rerunning_a_child() -> Result {
    let f = Fixture::new()?;
    f.output(&["run", "--", "true"], 0)?;
    let lock = fs::File::open(f.root().join(".arena.lock"))?;
    lock.try_lock()?;
    let args = [
        "run",
        "--pool=2",
        "--",
        "sh",
        "-c",
        "echo started >> starts; exit 37",
    ];
    let child = f.cli().args(args).spawn()?;
    std::thread::sleep(Duration::from_millis(25));
    drop(lock);
    let result = child.wait_with_output()?;
    assert_eq!(result.status.code(), Some(37), "{result:?}");
    assert_eq!(fs::read_to_string(f.path().join("starts"))?, "started\n");

    let held = fs::File::open(f.root().join(".arena.lock"))?;
    held.try_lock()?;
    let refused = f.output(&args, 1)?;
    assert!(String::from_utf8_lossy(&refused.stderr).contains("arena_lock"));
    assert_eq!(fs::read_to_string(f.path().join("starts"))?, "started\n");
    Ok(())
}
