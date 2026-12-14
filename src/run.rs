use crate::{Options, Result, pool, private, reaper, report::Report, tree::Temporary};
use rustix::{
    fs::{FlockOperation, flock},
    io::{FdFlags, fcntl_setfd},
};
use std::{
    env,
    fs::{self, File},
    io::IsTerminal,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

pub fn name(value: &str) -> std::result::Result<String, String> {
    let mut bytes = value.bytes();
    if value.len() <= 160
        && bytes.next().is_some_and(|b| b.is_ascii_alphanumeric())
        && bytes.all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
    {
        return Ok(value.into());
    }
    Err("name must start with an ASCII letter or digit and contain at most 160 letters, digits, dots, underscores or hyphens".into())
}

fn checkout() -> Result<PathBuf> {
    let cwd = env::current_dir()?.canonicalize()?;
    for ancestor in cwd.ancestors() {
        if ancestor.join(".git").try_exists()? {
            return Ok(ancestor.to_owned());
        }
    }
    Ok(cwd)
}

fn label(checkout: &Path, explicit: Option<String>) -> String {
    explicit
        .or_else(|| name(checkout.file_name()?.to_str()?).ok())
        .unwrap_or_else(|| "project".into())
}

pub fn prune(name: Option<String>, apply: bool) -> Result<u8> {
    let cfg = crate::config::load()?;
    let (root, _) = crate::root::choose(&cfg, &fs::read_to_string("/proc/self/mountinfo")?)?;
    if !root.try_exists()? {
        println!("No arena at {}.", root.display());
        return Ok(0);
    }
    // Pruning must still work when admission is blocked. Never create a missing lock.
    let _lock = crate::report::existing_lock(&root)?.ok_or("missing arena lock")?;
    let checkout = checkout()?;
    pool::prune(&root, &label(&checkout, name), &checkout, apply)?;
    Ok(0)
}

struct Slot {
    path: PathBuf,
    active: File,
    temporary: Option<Temporary>,
}

impl Slot {
    fn claim(root: &Path, opts: &Options) -> Result<Self> {
        let checkout = checkout()?;
        let label = label(&checkout, opts.name.clone());
        if let Some(count) = opts.pool {
            let (marker, active) = pool::claim(root, &label, count, &checkout)?;
            let path = marker.parent().ok_or("missing slot")?.to_owned();
            return Ok(Self {
                path,
                active,
                temporary: None,
            });
        }
        let dir = tempfile::Builder::new()
            .prefix(&format!("{label}-"))
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(root)?;
        let active = private::file(&dir.path().join(".active.lock"), true)?;
        flock(&active, FlockOperation::NonBlockingLockExclusive)?;
        let temporary = Temporary::new(root, dir.path())?;
        Ok(Self {
            path: dir.keep(),
            active,
            temporary: Some(temporary),
        })
    }

    fn cargo(&self, child: &mut Command, opts: &Options, jobs: Option<u8>) -> Result<()> {
        if let Some(jobs) = jobs
            && env::var_os("CARGO_BUILD_JOBS").is_none()
        {
            child.env("CARGO_BUILD_JOBS", jobs.to_string());
        }
        let (key, subdir) = match opts.cargo_mode {
            crate::CargoMode::Target => ("CARGO_TARGET_DIR", "cargo"),
            crate::CargoMode::Build => ("CARGO_BUILD_BUILD_DIR", "build"),
            crate::CargoMode::Scratch => return Ok(()),
        };
        let path = self.path.join(subdir);
        private::directory(&path)?;
        child.env(key, &path);
        // One Git checkout can contain unrelated Cargo workspaces with identical
        // package names. Cargo expands this placeholder for each manifest it uses.
        if opts.pool.is_some() {
            child.env("CARGO_BUILD_BUILD_DIR", path.join("{workspace-path-hash}"));
        }
        Ok(())
    }

    fn configure(&self, opts: &Options, jobs: Option<u8>) -> Result<Command> {
        let (program, args) = opts
            .argv
            .split_first()
            .ok_or("expected a command after --")?;
        let mut child = Command::new(program);
        child.args(args);
        self.cargo(&mut child, opts, jobs)?;
        // A separate process group cannot read from the controlling terminal (SIGTTIN).
        if std::io::stdin().is_terminal() {
            child.stdin(Stdio::null());
        }
        for (key, subdir) in [
            ("TMPDIR", "tmp"),
            ("ZIG_LOCAL_CACHE_DIR", "zig-local"),
            ("ZIG_GLOBAL_CACHE_DIR", "zig-global"),
        ] {
            if key.starts_with("ZIG_") && env::var_os(key).is_some() {
                continue;
            }
            let dir = self.path.join(subdir);
            private::directory(&dir)?;
            child.env(key, dir);
        }
        for (key, subdir) in [
            ("PYTEST_DEBUG_TEMPROOT", "tmp"),
            ("GOCACHE", "tmp/go-cache"),
            ("BUN_INSTALL_CACHE_DIR", "tmp/bun-cache"),
            ("CCACHE_DIR", "tmp/ccache"),
        ] {
            if env::var_os(key).is_none() {
                child.env(key, self.path.join(subdir));
            }
        }
        if !opts.full_debug {
            for key in [
                "CARGO_INCREMENTAL",
                "CARGO_PROFILE_DEV_DEBUG",
                "CARGO_PROFILE_TEST_DEBUG",
            ] {
                child.env(key, "0");
            }
        }
        if opts.offline {
            child.env("CARGO_NET_OFFLINE", "true");
        }
        // A surviving child keeps a pooled slot busy if its supervisor is killed.
        fcntl_setfd(&self.active, FdFlags::empty())?;
        Ok(child)
    }

    fn finish(self) {
        if let Some(temp) = self.temporary
            && let Err(error) = temp.remove(self.active)
        {
            eprintln!("slot retained ({}): {error}", self.path.display());
        }
    }
}

pub fn run(opts: Options) -> Result<u8> {
    let (root, lock, jobs) = Report::acquire(opts.reserve_bytes.get())?;
    let slot = Slot::claim(&root, &opts)?;
    let command = match slot.configure(&opts, jobs) {
        Ok(cmd) => cmd,
        Err(error) => {
            slot.finish();
            return Err(error);
        }
    };
    drop(lock);
    let limit = Duration::from_secs(u64::from(opts.max_seconds.get()));
    let status = reaper::run(command, limit).map_err(|error| {
        format!(
            "supervision failed; slot retained at {}: {error}",
            slot.path.display()
        )
    })?;
    slot.finish();
    Ok(status)
}
