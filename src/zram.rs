// Read-only, optional telemetry for doctor. Compression is variable and its
// physical cost is already reflected in MemAvailable. Never add swap to RAM.
use serde::Serialize;
use std::{fs, path::Path};

#[derive(Default, Serialize)]
pub struct Zram {
    pub devices: u32,
    pub swap_used_bytes: u64,
    pub original_bytes: Option<u64>,
    pub memory_used_bytes: Option<u64>,
}

pub fn snapshot() -> Option<Zram> {
    read(
        &fs::read_to_string("/proc/swaps").ok()?,
        Path::new("/sys/block"),
    )
}

fn counters(base: &Path, name: &str) -> Option<(u64, u64)> {
    let raw = fs::read_to_string(base.join(name).join("mm_stat")).ok()?;
    let mut fields = raw.split_ascii_whitespace();
    Some((fields.next()?.parse().ok()?, fields.nth(1)?.parse().ok()?))
}

fn read(swaps: &str, base: &Path) -> Option<Zram> {
    let mut summary = Zram {
        original_bytes: Some(0),
        memory_used_bytes: Some(0),
        ..Zram::default()
    };
    let mut rows = swaps.lines();
    if !rows.next()?.starts_with("Filename") {
        return None;
    }
    for row in rows {
        let mut fields = row.split_ascii_whitespace();
        let Some(id) = fields.next()?.strip_prefix("/dev/zram") else {
            continue;
        };
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let used = fields.nth(2)?.parse::<u64>().ok()?.checked_mul(1024)?;
        summary.devices = summary.devices.checked_add(1)?;
        summary.swap_used_bytes = summary.swap_used_bytes.checked_add(used)?;
        let stats = counters(base, &format!("zram{id}"));
        summary.original_bytes = summary
            .original_bytes
            .and_then(|sum| sum.checked_add(stats?.0));
        summary.memory_used_bytes = summary
            .memory_used_bytes
            .and_then(|sum| sum.checked_add(stats?.1));
    }
    Some(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_active_devices_and_no_partial_totals() -> crate::Result<()> {
        let dir = tempfile::tempdir()?;
        let base = dir.path();
        let rows =
            "Filename Type Size Used Priority\n/swap file 100 30 1\n/dev/zramX partition 5 4 0\n";
        assert_eq!(read(rows, base).ok_or("header")?.devices, 0);
        fs::create_dir(base.join("zram1"))?;
        fs::write(base.join("zram1/mm_stat"), "10240 5000 8192 0 0")?;
        let one = format!("{rows}/dev/zram1 partition 50 10 100\n");
        let snapshot = read(&one, base).ok_or("one device")?;
        assert_eq!((snapshot.devices, snapshot.swap_used_bytes), (1, 10240));
        assert_eq!(snapshot.original_bytes, Some(10240));
        assert_eq!(snapshot.memory_used_bytes, Some(8192));
        let two = format!("{one}/dev/zram2 partition 60 20 100\n");
        let partial = read(&two, base).ok_or("two devices")?;
        assert_eq!((partial.devices, partial.swap_used_bytes), (2, 30720));
        assert_eq!(partial.memory_used_bytes, None);
        assert!(read("invalid", base).is_none());
        Ok(())
    }
}
