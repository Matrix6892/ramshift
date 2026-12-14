// Directory-relative operations keep the walk on the selected mount and never follow symlinks.
use crate::Result;
use rustix::fs::{
    AtFlags, FileType, FlockOperation, Mode, OFlags, RawDir, Statx, StatxFlags, flock, open,
    openat, statx, unlinkat,
};
use std::{
    collections::HashSet,
    ffi::{CStr, CString},
    fs::File,
    mem::MaybeUninit,
    os::unix::ffi::OsStrExt,
    path::Path,
};

fn stat(dir: &File, name: &CStr) -> Result<Statx> {
    let mask = StatxFlags::BASIC_STATS | StatxFlags::MNT_ID;
    let info = statx(
        dir,
        name,
        AtFlags::EMPTY_PATH | AtFlags::SYMLINK_NOFOLLOW,
        mask,
    )?;
    if info.stx_mask & mask.bits() != mask.bits() {
        return Err("incomplete arena file identity".into());
    }
    Ok(info)
}

fn verify(dir: &File, name: &CStr, expected: &Statx) -> Result<()> {
    let actual = stat(dir, name)?;
    if actual.stx_mnt_id != expected.stx_mnt_id || actual.stx_ino != expected.stx_ino {
        return Err("arena entry replaced".into());
    }
    Ok(())
}

fn open_dir(dir: &File, name: &CStr, expected: &Statx) -> Result<File> {
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::DIRECTORY;
    let child = File::from(openat(dir, name, flags, Mode::empty())?);
    verify(&child, c"", expected)?;
    Ok(child)
}

enum Operation {
    Measure(HashSet<u64>),
    Remove(u32),
}

fn walk(dir: &File, mount: u64, depth: u8, operation: &mut Operation, limit: u64) -> Result<u64> {
    if depth > 128 {
        return Err("arena directory depth exceeds 128".into());
    }
    let mut bytes: u64 = 0;
    // Borrow names directly from the buffer instead of allocating a CString per entry.
    let mut buf = vec![MaybeUninit::uninit(); 16 * 1024];
    let mut entries = RawDir::new(dir, &mut buf);
    while let Some(entry) = entries.next() {
        let entry = entry?;
        let name = entry.file_name();
        if name == c"." || name == c".." {
            continue;
        }
        let info = stat(dir, name)?;
        if info.stx_ino != entry.ino() {
            return Err("arena entry replaced during enumeration".into());
        }
        if info.stx_mnt_id != mount {
            return Err("mount boundary in arena tree".into());
        }
        let mut flags = AtFlags::empty();
        if let Operation::Remove(uid) = operation
            && info.stx_uid != *uid
        {
            return Err("entry belongs to another user".into());
        }
        if FileType::from_raw_mode(u32::from(info.stx_mode)) == FileType::Directory {
            let child = open_dir(dir, name, &info)?;
            bytes = bytes.saturating_add(walk(
                &child,
                mount,
                depth + 1,
                operation,
                limit.saturating_sub(bytes),
            )?);
            flags = AtFlags::REMOVEDIR;
        }
        // Cargo often hard-links an output into a second directory. Count its blocks once
        // across the whole mount, but unlink every directory entry during cleanup.
        if let Operation::Measure(seen) = operation {
            if info.stx_blocks > 0 && (info.stx_nlink <= 1 || seen.insert(info.stx_ino)) {
                bytes = bytes.saturating_add(info.stx_blocks.saturating_mul(512));
            }
            if bytes > limit {
                break;
            }
        } else {
            verify(dir, name, &info)?;
            unlinkat(dir, name, flags)?;
        }
    }
    Ok(bytes)
}

pub fn usage(path: &Path) -> Result<u64> {
    usage_within(path, u64::MAX)
}

// A result above the limit proves refusal but must never be reported as an exact size.
pub fn usage_within(path: &Path, limit: u64) -> Result<u64> {
    let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::RDONLY | OFlags::CLOEXEC;
    match open(path, flags, Mode::empty()) {
        Ok(fd) => {
            let dir = File::from(fd);
            let root = stat(&dir, c"")?;
            let bytes = root.stx_blocks.saturating_mul(512);
            Ok(bytes.saturating_add(walk(
                &dir,
                root.stx_mnt_id,
                0,
                &mut Operation::Measure(HashSet::new()),
                limit.saturating_sub(bytes),
            )?))
        }
        Err(rustix::io::Errno::NOENT) => Ok(0),
        Err(e) => Err(e.into()),
    }
}

pub struct Temporary {
    parent: File,
    slot: File,
    name: CString,
}

impl Temporary {
    pub fn new(parent: &Path, slot: &Path) -> Result<Self> {
        let name = slot.file_name().ok_or("slot has no name")?;
        Ok(Self {
            parent: File::open(parent)?,
            slot: File::open(slot)?,
            name: CString::new(name.as_bytes())?,
        })
    }

    pub fn remove(self, active: File) -> Result<()> {
        let expected = stat(&self.slot, c"")?;
        verify(&self.parent, &self.name, &expected)?;
        let lock = stat(&active, c"")?;
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let marker = File::from(openat(&self.slot, c".active.lock", flags, Mode::empty())?);
        verify(&marker, c"", &lock)?;
        drop(active);
        flock(&marker, FlockOperation::NonBlockingLockExclusive)?;
        walk(
            &self.slot,
            expected.stx_mnt_id,
            0,
            &mut Operation::Remove(rustix::process::getuid().as_raw()),
            u64::MAX,
        )?;
        verify(&self.parent, &self.name, &expected)?;
        Ok(unlinkat(&self.parent, &self.name, AtFlags::REMOVEDIR)?)
    }
}
