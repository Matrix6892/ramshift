use crate::Result;
use rustix::{
    fs::{FlockOperation, OFlags, flock},
    process::getuid,
};
use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::Path,
    time::{Duration, Instant},
};
pub fn directory(path: &Path) -> Result<()> {
    match DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e.into()),
    }
    let st = fs::symlink_metadata(path)?;
    if !st.is_dir() || st.uid() != getuid().as_raw() || st.mode() & 0o7777 != 0o700 {
        return Err(format!("expected owned 0700 directory: {}", path.display()).into());
    }
    Ok(())
}
pub fn file(path: &Path, create: bool) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(create)
        .mode(0o600)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits().try_into()?)
        .open(path)?;
    let st = file.metadata()?;
    if st.mode() & 0o7777 != 0o600
        || !st.is_file()
        || st.nlink() != 1
        || st.uid() != getuid().as_raw()
    {
        return Err("invalid lock file".into());
    }
    Ok(file)
}

// Two agents may arrive together. Wait only for the short allocation
// critical section. Slot locks, doctor and prune still fail immediately.
pub fn allocation_lock(path: &Path, create: bool) -> Result<File> {
    let lock = file(path, create)?;
    let start = Instant::now();
    let budget = Duration::from_millis(100);
    loop {
        match flock(&lock, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => break,
            Err(rustix::io::Errno::AGAIN) if start.elapsed() < budget => {
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(error) => return Err(error.into()),
        }
    }
    // Never allocate using an unlinked or replaced lock after waiting.
    let opened = lock.metadata()?;
    let named = fs::symlink_metadata(path)?;
    if named.nlink() != 1 || (opened.dev(), opened.ino()) != (named.dev(), named.ino()) {
        return Err("arena lock changed during allocation".into());
    }
    Ok(lock)
}
