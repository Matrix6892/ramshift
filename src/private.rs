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
pub fn try_exclusive(path: &Path) -> Result<File> {
    let lock = file(path, true)?;
    flock(&lock, FlockOperation::NonBlockingLockExclusive)?;
    Ok(lock)
}
