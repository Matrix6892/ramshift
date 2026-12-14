use crate::{
    Result,
    capacity::{self, Capacity, Usage},
    cgroup,
    config::{self, Config, optional_text},
    private, root, tree,
};
use rustix::fs::{FlockOperation, flock};
use serde::Serialize;
use std::{
    fs::{self, File},
    io::ErrorKind,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, PartialEq)]
enum Check {
    Exact,
    Fast,
    Run,
}

#[derive(Serialize)]
pub struct Report {
    schema_version: u32,
    pub ready: bool,
    pub admission: &'static str,
    pub reason: Option<String>,
    pub warnings: Vec<&'static str>,
    reserve_bytes: u64,
    pub root: Option<PathBuf>,
    capacity: Option<Capacity>,
    zram: Option<crate::zram::Zram>,
}

impl Report {
    fn empty(reserve_bytes: u64) -> Self {
        Self {
            schema_version: 1,
            ready: false,
            admission: "unavailable",
            reason: None,
            warnings: Vec::new(),
            reserve_bytes,
            root: None,
            capacity: None,
            zram: None,
        }
    }

    fn sample(&mut self, cfg: &Config, check: Check) -> Result<()> {
        self.admission = "telemetry";
        let mounts = fs::read_to_string("/proc/self/mountinfo")?;
        self.admission = "unusable_root";
        let (root, stat) = root::choose(cfg, &mounts)?;
        self.root = Some(root.clone());
        if check != Check::Run {
            self.admission = "arena_lock";
            drop(existing_lock(&root)?);
        }
        self.admission = "telemetry";
        let groups = optional_text(Path::new("/proc/self/cgroup"))?;
        let limits = cgroup::limits(groups.as_deref(), &mounts, &mut self.warnings)?;
        let memory = capacity::memory(&fs::read_to_string("/proc/meminfo")?)?;
        let mut capacity =
            Capacity::sample(memory, limits, cfg.budget_bytes, &stat, Usage::Exact(0));
        let usage = resolve_usage(&root, &stat, &capacity, self.reserve_bytes, check)?;
        capacity.set_usage(usage);
        let hold = capacity.hold(self.reserve_bytes);
        self.capacity = Some(capacity);
        if let Some((code, reason)) = hold {
            self.admission = code;
            return Err(format!(
                "{reason} Reduce the workload or retry when capacity is available."
            )
            .into());
        }
        self.ready = true;
        self.admission = "admit";
        Ok(())
    }

    pub fn inspect(reserve: u64, fast: bool) -> Self {
        let mut info = Self::empty(reserve);
        info.zram = crate::zram::snapshot();
        info.admission = "config";
        let result = config::load().and_then(|cfg| {
            info.root.clone_from(&cfg.root);
            info.sample(&cfg, if fast { Check::Fast } else { Check::Exact })
        });
        if let Err(error) = result {
            info.reason = Some(error.to_string());
        }
        info
    }

    pub fn require_ready(&self) -> Result<&Path> {
        if let Some(reason) = &self.reason {
            return Err(format!("{}: {reason}", self.admission).into());
        }
        self.root
            .as_deref()
            .ok_or_else(|| "missing selected root".into())
    }

    pub fn acquire(reserve: u64) -> Result<(PathBuf, File, Option<u8>)> {
        let mut cfg = config::load().map_err(|e| format!("config: {e}"))?;
        let mounts = fs::read_to_string("/proc/self/mountinfo")?;
        let (root, _) = root::choose(&cfg, &mounts).map_err(|e| format!("unusable_root: {e}"))?;
        let path = root.join(".arena.lock");
        let create = fs::symlink_metadata(&path).is_err_and(|e| e.kind() == ErrorKind::NotFound);
        if create {
            // Refuse before creating anything. Another first runner may create
            // the lock concurrently, so contend for it only after preflight.
            cfg.root = Some(root.clone());
            let mut first = Self::empty(reserve);
            first
                .sample(&cfg, Check::Run)
                .map_err(|e| format!("{}: {e}", first.admission))?;
            private::directory(&root)?;
        }
        let lock = private::allocation_lock(&path, create)
            .map_err(|e| format!("arena_lock: {e}. Retry after the current allocation."))?;
        let report = Self::under_lock(&root, reserve)?;
        report.show_warnings();
        let jobs = report.capacity.ok_or("missing capacity")?.cargo_jobs;
        Ok((root, lock, jobs))
    }

    fn under_lock(path: &Path, reserve: u64) -> Result<Self> {
        let mut cfg = config::load()?;
        if cfg.root.as_ref().is_some_and(|p| p != path) {
            return Err("configuration changed; retry".into());
        }
        cfg.root = Some(path.to_owned());
        let mut info = Self::empty(reserve);
        info.sample(&cfg, Check::Run)
            .map_err(|e| format!("{}: {e}", info.admission))?;
        Ok(info)
    }

    pub fn print(&self, json: bool) -> Result<()> {
        if json {
            serde_json::to_writer(std::io::stdout().lock(), self)?;
            println!();
        } else {
            self.print_summary()?;
            self.show_warnings();
        }
        Ok(())
    }

    fn print_summary(&self) -> Result<()> {
        if let Some(reason) = &self.reason {
            println!("Blocked ({}): {reason}", self.admission);
        } else {
            println!(
                "Ready at {} for {} bytes of additional work.",
                self.require_ready()?.display(),
                self.reserve_bytes
            );
        }
        if let Some(capacity) = &self.capacity {
            let label = match capacity.usage {
                Usage::Exact(_) => "Arena usage",
                Usage::UpperBound(_) => "Arena usage (upper bound)",
            };
            println!(
                "{label}: {} of {} MiB. Free on tmpfs: {} MiB.",
                capacity.usage.bytes().div_ceil(1 << 20),
                capacity.budget_bytes >> 20,
                capacity.tmpfs_avail_bytes >> 20,
            );
            println!(
                "Automatic growth budget: {} MiB. Memory headroom: {} MiB.",
                capacity.growth_budget_bytes >> 20,
                capacity.memory_headroom_bytes >> 20
            );
            if capacity.cargo_jobs.is_some() {
                println!("Low memory: defaulting to one Cargo job. Consider --cargo-mode scratch.");
            }
            println!("This check does not enforce a memory limit.");
        }
        if let Some(zram) = &self.zram
            && zram.devices > 0
        {
            println!(
                "zram: {} MiB swap in use (excluded from the budget).",
                zram.swap_used_bytes >> 20
            );
            if let (Some(original), Some(used)) = (zram.original_bytes, zram.memory_used_bytes) {
                println!(
                    "{} MiB original data occupies {} MiB of RAM.",
                    original >> 20,
                    used >> 20
                );
            }
        }
        Ok(())
    }

    pub fn show_warnings(&self) {
        for warning in &self.warnings {
            eprintln!("warning: {warning}");
        }
    }
}

fn resolve_usage(
    root: &Path,
    stat: &rustix::fs::StatVfs,
    capacity: &Capacity,
    reserve: u64,
    check: Check,
) -> Result<Usage> {
    let Some(bound) = root::used_upper_bound(stat).filter(|_| check != Check::Exact) else {
        return Ok(Usage::Exact(tree::usage(root)?));
    };
    // These refusals hold even for an empty arena. Keep their original priority.
    if matches!(
        capacity.hold(reserve),
        Some(("host_reserve" | "cgroup_headroom" | "arena_budget", _))
    ) {
        return Ok(Usage::UpperBound(bound));
    }
    let limit = capacity.budget_bytes.saturating_sub(reserve);
    if bound <= limit {
        return Ok(Usage::UpperBound(bound));
    }
    // Other users on this tmpfs cannot prove a refusal. Only stop once the
    // arena's own unique blocks exceed the limit, including in nested directories.
    let measured = tree::usage_within(root, limit)?;
    Ok(if measured > limit {
        Usage::UpperBound(bound.max(measured))
    } else {
        Usage::Exact(measured)
    })
}

pub fn existing_lock(root: &Path) -> Result<Option<File>> {
    let path = root.join(".arena.lock");
    match fs::symlink_metadata(&path) {
        Ok(_) => {
            let lock = private::file(&path, false)?;
            flock(&lock, FlockOperation::NonBlockingLockExclusive).map_err(|e| {
                format!("cannot acquire the arena lock: {e}. Retry after the current allocation.")
            })?;
            Ok(Some(lock))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}
