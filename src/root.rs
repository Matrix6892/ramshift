use crate::{
    Result,
    cgroup::mount_path,
    config::{Config, absolute_env},
};
use rustix::{
    fs::{Access, StatVfs, StatVfsMountFlags, access, statfs, statvfs},
    process::getuid,
};
use std::{
    fs,
    io::ErrorKind,
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
};

pub const INODES: u64 = 16;
// TMPFS_MAGIC in Linux's <linux/magic.h>.
const TMPFS_MAGIC: rustix::fs::FsWord = 0x0102_1994;

pub fn free(stat: &StatVfs) -> u64 {
    stat.f_bavail.saturating_mul(stat.f_frsize)
}

pub fn used_upper_bound(stat: &StatVfs) -> Option<u64> {
    if stat.f_blocks == 0 || stat.f_frsize == 0 {
        return None;
    }
    let free_blocks = stat.f_bfree.min(stat.f_bavail);
    let used_blocks = stat.f_blocks.checked_sub(free_blocks)?;
    used_blocks.checked_mul(stat.f_frsize)
}

fn safe_parents(path: &Path) -> Result<()> {
    for dir in path.ancestors() {
        let meta = fs::symlink_metadata(dir)?;
        let trusted = meta.uid() == 0 || meta.uid() == getuid().as_raw();
        if !trusted || !meta.is_dir() || (meta.mode() & 0o022 != 0 && meta.mode() & 0o1000 == 0) {
            return Err(format!("untrusted parent directory: {}", dir.display()).into());
        }
    }
    Ok(())
}

fn check(path: &Path, mounts: &str) -> Result<StatVfs> {
    if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return Err("root must be an absolute path without '..'".into());
    }
    let parent = path.parent().ok_or("root must have a parent")?;
    safe_parents(parent)?;
    let probe = match fs::symlink_metadata(path) {
        Ok(meta)
            if meta.is_dir()
                && meta.uid() == getuid().as_raw()
                && meta.mode() & 0o7777 == 0o700 =>
        {
            path
        }
        Ok(_) => return Err("root must be an owned 0700 directory without symlinks".into()),
        Err(error) if error.kind() == ErrorKind::NotFound => parent,
        Err(error) => return Err(error.into()),
    };
    if probe.canonicalize()? != probe {
        return Err("arena root traverses a symlink".into());
    }
    let stat = statvfs(probe)?;
    if statfs(probe)?.f_type != TMPFS_MAGIC
        || stat
            .f_flag
            .intersects(StatVfsMountFlags::RDONLY | StatVfsMountFlags::NOEXEC)
    {
        return Err("choose a writable executable tmpfs".into());
    }
    access(probe, Access::WRITE_OK | Access::EXEC_OK)?;
    for line in mounts.lines() {
        let mount = mount_path(line.split_whitespace().nth(4).ok_or("invalid mountinfo")?)?;
        if mount.as_ref() != path && mount.starts_with(path) {
            return Err("nested mount within arena root".into());
        }
    }
    Ok(stat)
}

pub fn choose(cfg: &Config, mounts: &str) -> Result<(PathBuf, StatVfs)> {
    if let Some(path) = &cfg.root {
        return check(path, mounts)
            .map(|stat| (path.clone(), stat))
            .map_err(|e| format!("configured root {}: {e}", path.display()).into());
    }
    let runtime = absolute_env("XDG_RUNTIME_DIR").map(|p| p.join("ramshift"));
    let shm = PathBuf::from(format!("/dev/shm/ramshift-{}", getuid().as_raw()));
    [runtime, Some(shm)].into_iter().flatten().filter_map(|p| check(&p, mounts).ok().map(|s| (p,s)))
        .max_by_key(|(_, s)| (s.f_files == 0 || s.f_favail >= INODES, free(s)))
        .ok_or_else(|| "no usable executable tmpfs. Set root in ramshift/config.toml to a private directory on writable executable tmpfs".into())
}
#[cfg(test)]
mod tests {
    use super::*;
    use rustix::fs::StatVfsMountFlags;

    fn sample_stat(blocks: u64, bfree: u64, bavail: u64, frsize: u64) -> StatVfs {
        StatVfs {
            f_bsize: frsize,
            f_frsize: frsize,
            f_blocks: blocks,
            f_bfree: bfree,
            f_bavail: bavail,
            f_files: 1024,
            f_ffree: 1000,
            f_favail: 1000,
            f_fsid: 0,
            f_flag: StatVfsMountFlags::empty(),
            f_namemax: 255,
        }
    }

    #[test]
    fn upper_bound_handles_conservative_and_invalid_statvfs() {
        assert_eq!(used_upper_bound(&sample_stat(0, 0, 0, 4096)), None);
        assert_eq!(used_upper_bound(&sample_stat(100, 50, 50, 0)), None);
        assert_eq!(used_upper_bound(&sample_stat(100, 101, 101, 4096)), None);
        assert_eq!(used_upper_bound(&sample_stat(u64::MAX, 0, 0, 4096)), None);
        assert_eq!(
            used_upper_bound(&sample_stat(100, 60, 50, 4096)),
            Some(50 * 4096)
        );
    }
}
