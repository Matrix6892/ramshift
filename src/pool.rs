use crate::{Result, private};
use rustix::fs::{
    CWD, FlockOperation, RenameFlags, XattrFlags, fgetxattr, flock, fsetxattr, renameat_with,
};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, Metadata},
    io::{ErrorKind, Read, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};
const LOCK_ID: &str = "user.ramshift.pool-lock";
const OWNER_MARKER: &str = "ramshift pool v1\n";

fn owned(metadata: &Metadata, mode: u32) -> bool {
    metadata.uid() == rustix::process::getuid().as_raw() && metadata.mode() & 0o7777 == mode
}

fn record(path: &Path, expected: &[u8]) -> Result<File> {
    let file = private::file(path, false)?;
    let opened = file.metadata()?;
    let named = fs::symlink_metadata(path)?;
    if !owned(&opened, 0o600)
        || named.nlink() != 1
        || (opened.dev(), opened.ino()) != (named.dev(), named.ino())
    {
        return Err(format!("invalid pool record identity: {}", path.display()).into());
    }
    let mut contents = Vec::new();
    (&file)
        .take(u64::try_from(expected.len())? + 1)
        .read_to_end(&mut contents)?;
    if contents != expected {
        return Err(format!("unexpected pool record contents: {}", path.display()).into());
    }
    Ok(file)
}

fn lock_id(file: &File) -> Result<String> {
    let metadata = file.metadata()?;
    Ok(format!("{}:{}", metadata.dev(), metadata.ino()))
}

fn validate(path: &Path, metadata: &Metadata, origin: &[u8]) -> Result<(PathBuf, File)> {
    if !metadata.is_dir() || !owned(metadata, 0o700) {
        return Err(format!(
            "pool slot is not an owned 0700 directory: {}",
            path.display()
        )
        .into());
    }
    let origin = record(&path.join(".pool-origin"), origin)?;
    let marker = path.join(".active.lock");
    let lock = record(&marker, OWNER_MARKER.as_bytes())?;
    // Detect replacement even if the new lock contains the correct ownership marker.
    let identity = lock_id(&lock)?;
    let mut stored = vec![0; identity.len() + 1];
    let count = fgetxattr(&origin, LOCK_ID, stored.as_mut_slice())?;
    if stored.get(..count) != Some(identity.as_bytes()) {
        return Err(format!("pool ownership lock inode changed: {}", marker.display()).into());
    }
    Ok((marker, lock))
}

fn create(root: &Path, path: &Path, origin: &[u8]) -> Result<(PathBuf, File)> {
    let stage = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(root)?;
    let mut binding = private::file(&stage.path().join(".pool-origin"), true)?;
    binding.write_all(origin)?;
    let mut lock = private::file(&stage.path().join(".active.lock"), true)?;
    lock.write_all(OWNER_MARKER.as_bytes())?;
    fsetxattr(
        &binding,
        LOCK_ID,
        lock_id(&lock)?.as_bytes(),
        XattrFlags::CREATE,
    )?;
    flock(&lock, FlockOperation::LockExclusive)?;
    renameat_with(CWD, stage.path(), CWD, path, RenameFlags::NOREPLACE)?;
    drop(stage.keep());
    Ok((path.join(".active.lock"), lock))
}

fn identity(origin: &Path) -> Result<(Vec<u8>, String)> {
    let mut bytes = origin.as_os_str().as_encoded_bytes().to_vec();
    // A replacement checkout can restore older mtimes. Cargo would then trust a stale target.
    let meta = fs::metadata(origin)?;
    let birth = meta.created().ok();
    writeln!(bytes, "\0{}:{}:{birth:?}", meta.dev(), meta.ino())?;
    let hash = format!("{:x}", Sha256::digest(&bytes));
    let tag = hash.get(..12).ok_or("short checkout digest")?;
    Ok((bytes, tag.to_owned()))
}

fn existing(path: &Path, origin: &[u8]) -> Result<Option<(PathBuf, File)>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(validate(path, &metadata, origin)?)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

// The caller holds the arena lock. Check both slots before removing either.
pub fn prune(root: &Path, key: &str, origin: &Path, apply: bool) -> Result<()> {
    let (bytes, tag) = identity(origin)?;
    let mut slots = Vec::new();
    for idx in 0..2 {
        let path = root.join(format!("{key}-{tag}-slot-{idx}"));
        let Some((_, lock)) = existing(&path, &bytes)? else {
            continue;
        };
        flock(&lock, FlockOperation::NonBlockingLockExclusive)
            .map_err(|e| format!("cannot prune busy slot {}: {e}", path.display()))?;
        if std::env::current_dir()?.starts_with(&path) {
            return Err("cannot prune the working directory".into());
        }
        let slot = crate::tree::Temporary::new(root, &path)?;
        slots.push((path, slot, lock));
    }
    if slots.is_empty() {
        println!("No matching slots under {}.", root.display());
    }
    for (path, slot, lock) in slots {
        if apply {
            slot.remove(lock)?;
            println!("Removed {}", path.display());
        } else {
            let size = crate::tree::usage(&path)?;
            println!(
                "Would remove {} ({size} allocated bytes). Use --apply to delete.",
                path.display()
            );
        }
    }
    Ok(())
}

// The caller serializes allocation with the arena lock. The slot stays exclusively locked.
pub fn claim(root: &Path, key: &str, count: u8, origin: &Path) -> Result<(PathBuf, File)> {
    let (bytes, tag) = identity(origin)?;
    let mut vacancy = None;
    let mut claimed = None;
    for idx in 0..count {
        let path = root.join(format!("{}-{tag}-slot-{idx}", key));
        let Some((marker, lock)) = existing(&path, &bytes)? else {
            vacancy.get_or_insert(path);
            continue;
        };
        if claimed.is_none() {
            match flock(&lock, FlockOperation::NonBlockingLockExclusive) {
                Ok(()) => claimed = Some((marker, lock)),
                Err(rustix::io::Errno::WOULDBLOCK) => (),
                Err(error) => return Err(error.into()),
            }
        }
    }
    let (marker, lock) = match (claimed, vacancy) {
        (Some(claimed), _) => claimed,
        (None, Some(path)) => create(root, &path, &bytes)?,
        (None, None) => {
            return Err(format!("all {count} arena pool slots are busy for {}", key).into());
        }
    };

    Ok((marker, lock))
}
