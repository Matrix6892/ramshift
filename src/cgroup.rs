use crate::{Result, config::optional_text};
use serde::Serialize;
use std::{
    borrow::Cow,
    fs,
    path::{Component, Path, PathBuf},
};

#[derive(Debug, Serialize)]
pub struct Limit {
    pub path: PathBuf,
    pub max_bytes: u64,
    pub current_bytes: u64,
}

pub fn mount_path(raw: &str) -> Result<Cow<'_, Path>> {
    let path = if raw.contains('\\') {
        Cow::Owned(PathBuf::from(
            raw.replace("\\040", " ")
                .replace("\\011", "\t")
                .replace("\\012", "\n")
                .replace("\\134", "\\"),
        ))
    } else {
        Cow::Borrowed(Path::new(raw))
    };
    if !path.is_absolute() {
        return Err("invalid cgroup mount path".into());
    }
    Ok(path)
}

fn cgroup_mount(group: &Path, mounts: &str) -> Result<(PathBuf, PathBuf, bool)> {
    let mut found = None;
    let fallback = group.strip_prefix("/")?;
    for row in mounts.lines() {
        let (fields, filesystem) = row.split_once(" - ").ok_or("invalid mountinfo")?;
        if !filesystem.starts_with("cgroup2 ") {
            continue;
        }
        let mut fields = fields.split_whitespace().skip(3);
        let root = mount_path(fields.next().ok_or("missing cgroup mount root")?)?;
        let mount = mount_path(fields.next().ok_or("missing cgroup mountpoint")?)?;
        let direct = group.strip_prefix(&*root).ok();
        let candidates = direct
            .into_iter()
            .chain((direct != Some(fallback)).then_some(fallback));
        for relative in candidates {
            let leaf = mount.join(relative);
            let Some(members) = optional_text(&leaf.join("cgroup.threads"))? else {
                continue;
            };
            if !members
                .lines()
                .any(|id| id.parse::<u32>() == Ok(std::process::id()))
            {
                continue;
            }
            let mapping = (
                leaf,
                mount.to_path_buf(),
                &*root != Path::new("/") || mount.join("memory.max").try_exists()?,
            );
            if found.as_ref().is_some_and(|previous| previous != &mapping) {
                return Err("ambiguous cgroup2 mount mapping".into());
            }
            found = Some(mapping);
        }
    }
    found.ok_or_else(|| "cannot map active cgroup2 to a visible mount".into())
}

pub fn limits(
    groups: Option<&str>,
    mounts: &str,
    warnings: &mut Vec<&'static str>,
) -> Result<Vec<Limit>> {
    if groups.into_iter().flat_map(str::lines).any(|line| {
        line.split(':')
            .nth(1)
            .is_some_and(|list| list.split(',').any(|c| c == "memory"))
    }) {
        return Err(
            "cannot verify legacy cgroup v1 memory limits; use a cgroup v2 environment".into(),
        );
    }
    let mut groups = groups
        .into_iter()
        .flat_map(str::lines)
        .filter_map(|line| line.strip_prefix("0::"));
    let Some(group) = groups.next() else {
        warnings.push("memory_controller_unavailable");
        return Ok(Vec::new());
    };
    let group = Path::new(group);
    if groups.next().is_some()
        || !group.is_absolute()
        || group.components().any(|c| c == Component::ParentDir)
    {
        return Err("invalid unified cgroup path".into());
    }
    let (leaf, mount, hidden) = cgroup_mount(group, mounts)?;
    if hidden {
        warnings.push("cgroup_ancestors_hidden");
    }
    ancestor_limits(&leaf, &mount, warnings)
}

fn ancestor_limits(
    leaf: &Path,
    mount: &Path,
    warnings: &mut Vec<&'static str>,
) -> Result<Vec<Limit>> {
    let mut seen = false;
    let mut limits = Vec::new();
    for dir in leaf.ancestors().take_while(|dir| dir.starts_with(mount)) {
        match optional_text(&dir.join("memory.max"))?
            .as_deref()
            .map(str::trim)
        {
            Some("max") => seen = true,
            Some(max) => {
                seen = true;
                let current = fs::read_to_string(dir.join("memory.current"))?;
                limits.push(Limit {
                    path: dir.to_owned(),
                    max_bytes: max.parse()?,
                    current_bytes: current.trim().parse()?,
                });
            }
            None if !dir.join("cgroup.procs").try_exists()?
                || dir.join("memory.current").try_exists()? =>
            {
                return Err(format!("unreadable memory limit at {}", dir.display()).into());
            }
            None => (),
        }
    }
    if !seen {
        warnings.push("memory_controller_unavailable");
    }
    Ok(limits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mapped_subtree_accounts_for_finite_ancestors() -> Result<()> {
        let base = tempfile::tempdir()?;
        let mount = base.path();
        let leaf = mount.join("nested");
        fs::create_dir(&leaf)?;
        fs::write(
            leaf.join("cgroup.threads"),
            format!("{}\n", std::process::id()),
        )?;
        for (dir, max, current) in [(leaf.as_path(), "9000", "1"), (mount, "8000", "7999")] {
            fs::write(dir.join("memory.max"), max)?;
            fs::write(dir.join("memory.current"), current)?;
        }
        let rows = format!(
            "1 0 0:1 /subtree {} rw - cgroup2 cgroup rw\n",
            mount.display()
        );
        let mut warnings = Vec::new();
        let limits = limits(Some("0::/nested\n"), &rows, &mut warnings)?;
        assert!(warnings.contains(&"cgroup_ancestors_hidden"));
        let stat = rustix::fs::statvfs(mount)?;
        let cap = crate::capacity::Capacity::sample(
            (99999, 88888),
            limits,
            None,
            &stat,
            crate::capacity::Usage::Exact(0),
        );
        assert_eq!(cap.ceiling_bytes, 8000);
        assert_eq!(cap.hold(2).map(|(code, _)| code), Some("cgroup_headroom"));
        assert_eq!(cap.hold(1), None);
        Ok(())
    }

    #[test]
    fn unverifiable_cgroup_is_blocked() {
        assert!(limits(Some("5:memory:/job"), "", &mut Vec::new()).is_err());
        assert!(limits(Some("0::/job"), "", &mut Vec::new()).is_err());
    }
}
