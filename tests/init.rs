use std::{
    env, fs,
    io::Write,
    os::unix::ffi::OsStrExt,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::PathBuf,
    process::Command,
};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;
const USE_HOOK: &str = r#"eval "$(ramshift init)"
set +e
cargo "$@"
"#;

// Run the real supervisor. A disposable Cargo probe reports each invocation,
// argument boundary, slot and debug override without starting a nested build.
struct Shell(tempfile::TempDir);

impl Shell {
    fn new() -> Result<Self> {
        let base = env::var_os("RAMSHIFT_TEST_TMPDIR").unwrap_or_else(|| "/dev/shm".into());
        let shell = Self(
            tempfile::Builder::new()
                .permissions(fs::Permissions::from_mode(0o700))
                .tempdir_in(base)?,
        );
        fs::create_dir(shell.bin())?;
        fs::copy(env!("CARGO_BIN_EXE_ramshift"), shell.bin().join("ramshift"))?;
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .open(shell.bin().join("cargo"))?
            .write_all(
                br#"#!/bin/sh
case ${CARGO_BUILD_BUILD_DIR-}:${TMPDIR-} in
    "$HOME"/slots/*-slot-0/build/'{workspace-path-hash}':*) printf 'pool\0' ;;
    :"$HOME"/slots/*/tmp) printf 'lite\0' ;;
    *) printf 'direct\0' ;;
esac
printf '%s\0' "${CARGO_INCREMENTAL-unset}"
for arg do printf '%s\0' "$arg"; done
exit "${PROBE_STATUS:-37}"
"#,
            )?;
        fs::create_dir(shell.0.path().join("ramshift"))?;
        shell.budget(128 * 1024 * 1024)?;
        Ok(shell)
    }

    fn bin(&self) -> PathBuf {
        self.0.path().join(std::ffi::OsStr::from_bytes(
            b"bin ' $HOME $(touch injected)\xff\n\\end",
        ))
    }

    fn budget(&self, bytes: u64) -> Result {
        let home = self.0.path();
        fs::write(
            home.join("ramshift/config.toml"),
            format!("root = {:?}\nbudget_bytes = {bytes}\n", home.join("slots")),
        )?;
        Ok(())
    }

    fn bash(&self, script: &str) -> Command {
        let home = self.0.path();
        let mut path = self.bin().into_os_string();
        path.push(":/usr/bin:/bin");
        let mut bash = Command::new("/bin/bash");
        bash.env_clear()
            .env("HOME", home)
            .env("XDG_CONFIG_HOME", home)
            .env("TMPDIR", home)
            .env("PATH", path)
            .current_dir(home)
            .args(["--noprofile", "--norc", "-euc", script, "bash"]);
        bash
    }
}

fn check(mut cmd: Command, route: &str, args: &[&str]) -> Result {
    let out = cmd.args(args).output()?;
    assert_eq!(out.status.code(), Some(37), "{args:?} {out:?}");
    let expected = [route, "unset"]
        .into_iter()
        .chain(args.iter().copied())
        .map(|s| format!("{s}\0"))
        .collect::<String>();
    assert_eq!(out.stdout, expected.as_bytes(), "{args:?} {out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
    Ok(())
}

#[test]
fn routes_once_with_literal_arguments_and_child_status() -> Result {
    let sh = Shell::new()?;
    for command in ["build", "check", "test", "clippy"] {
        check(sh.bash(USE_HOOK), "pool", &[command])?;
        check(
            sh.bash(USE_HOOK),
            "pool",
            &[
                "+stable",
                command,
                "--",
                "a b",
                "it's $HOME",
                "",
                "$(touch injected)",
                "*",
                "--release",
            ],
        )?;
    }
    let ok = sh
        .bash(USE_HOOK)
        .env("PROBE_STATUS", "0")
        .arg("check")
        .output()?;
    assert!(ok.status.success(), "{ok:?}");
    assert_eq!(ok.stdout, b"pool\0unset\0check\0");
    assert!(!sh.0.path().join("injected").exists());
    Ok(())
}

#[test]
fn other_commands_and_explicit_settings_bypass_the_arena() -> Result {
    let sh = Shell::new()?;
    sh.budget(1)?;
    for args in [
        &[][..],
        &["build", "--profile=release"],
        &["+nightly", "build", "-qr"],
        &["build", "--profile", "custom"],
        &["clean"],
        &["test", "--manifest-path", "../other/Cargo.toml"],
        &["build", "--manifest-path=../other/Cargo.toml"],
        &["run"],
        &["fmt"],
        &["--version"],
        &["check", "--target-dir", "local path"],
        &["+stable", "test", "--target-dir=custom"],
        &["clippy", "--config", "build.jobs=1"],
        &["check", "--config=build.jobs=1"],
        &["test", "--release"],
        &["check", "-r"],
    ] {
        check(sh.bash(USE_HOOK), "direct", args)?;
    }
    check(
        sh.bash(&format!("shopt -s nocasematch\n{USE_HOOK}")),
        "direct",
        &["CHECK"],
    )?;
    for key in [
        "CARGO_TARGET_DIR",
        "CARGO_BUILD_TARGET_DIR",
        "CARGO_BUILD_BUILD_DIR",
    ] {
        for value in ["", "local path"] {
            let mut cmd = sh.bash(USE_HOOK);
            cmd.env(key, value);
            check(cmd, "direct", &["+stable", "check"])?;
        }
    }
    Ok(())
}

#[test]
fn lite_uses_transient_scratch_and_keeps_normal_build_paths() -> Result {
    let sh = Shell::new()?;
    let script = USE_HOOK.replace("ramshift init", "ramshift init --lite");
    check(sh.bash(&script), "lite", &["build"])?;
    assert_eq!(fs::read_dir(sh.0.path().join("slots"))?.count(), 1);
    Ok(())
}

#[test]
fn refusal_never_starts_cargo() -> Result {
    let sh = Shell::new()?;
    sh.budget(1)?;
    let out = sh.bash(USE_HOOK).arg("check").output()?;
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    assert!(String::from_utf8(out.stderr)?.contains("arena_budget"));
    Ok(())
}

#[test]
fn init_refuses_collisions_without_partial_installation() -> Result {
    let sh = Shell::new()?;
    for name in ["cargo", "ramshift_off"] {
        for setup in [
            format!("alias {name}='echo original'"),
            format!("{name}() {{ echo original; }}"),
        ] {
            let script = format!(
                r#"shopt -s expand_aliases
{setup}
before=$(type -t {name})
if eval "$(ramshift init)"; then exit 10; fi
[[ $(type -t {name}) == "$before" && $({name}) == original ]]
if [[ {name} == cargo ]]; then other=ramshift_off; else other=cargo; fi
! declare -F "$other" >/dev/null || exit 12
! declare -p _ramshift_cargo &>/dev/null || exit 11
"#
            );
            let out = sh.bash(&script).output()?;
            assert!(out.status.success(), "{setup}: {out:?}");
            assert!(String::from_utf8(out.stderr)?.contains("already defined"));
        }
    }
    Ok(())
}

#[test]
fn off_restores_normal_lookup_and_spares_a_later_replacement() -> Result {
    let sh = Shell::new()?;
    let script = r#"before=$PATH
set -a
eval "$(ramshift init)"
[[ $(type -t cargo) == function && $PATH == "$before" ]]
/bin/bash --noprofile --norc -euc '[[ $(type -t cargo) == file && ! -v _ramshift_cargo ]]'
set +a
if eval "$(ramshift init)" 2>/dev/null; then exit 10; fi
ramshift_off
[[ $(type -t cargo) == file && $PATH == "$before" ]]
eval "$(ramshift init)"
cargo() { echo mine; }
ramshift_off
[[ $(cargo) == mine ]]
! declare -F ramshift_off >/dev/null || exit 11
command cargo "$@"
"#;
    check(sh.bash(script), "direct", &["test"])
}
