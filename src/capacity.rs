use crate::{Result, cgroup::Limit, root};
use rustix::fs::StatVfs;
use serde::Serialize;

#[derive(Serialize)]
pub enum Usage {
    #[serde(rename = "arena_used_bytes")]
    Exact(u64),
    #[serde(rename = "arena_used_upper_bound_bytes")]
    UpperBound(u64),
}

impl Usage {
    pub fn bytes(&self) -> u64 {
        match self {
            Self::Exact(bytes) | Self::UpperBound(bytes) => *bytes,
        }
    }
}

#[derive(Serialize)]
pub struct Capacity {
    pub mem_available_bytes: u64,
    pub ceiling_bytes: u64,
    pub host_reserve_bytes: u64,
    #[serde(flatten)]
    pub usage: Usage,
    pub budget_bytes: u64,
    pub memory_headroom_bytes: u64,
    pub growth_budget_bytes: u64,
    pub cargo_jobs: Option<u8>,
    pub tmpfs_avail_bytes: u64,
    pub tmpfs_free_inodes: Option<u64>,
    pub ancestor_limits: Vec<Limit>,
}

pub fn memory(text: &str) -> Result<(u64, u64)> {
    let bytes = |key| -> Result<u64> {
        let row = text
            .lines()
            .find_map(|s| s.strip_prefix(key))
            .ok_or("missing memory counter")?;
        let kb = row
            .trim()
            .strip_suffix(" kB")
            .ok_or("invalid memory counter unit")?
            .trim();
        kb.parse::<u64>()?
            .checked_mul(1024)
            .ok_or_else(|| "invalid memory counter".into())
    };
    let total = bytes("MemTotal:")?;
    let available = bytes("MemAvailable:")?;
    if total == 0 || available > total {
        return Err("invalid /proc/meminfo".into());
    }
    Ok((total, available))
}

impl Capacity {
    pub fn sample(
        memory: (u64, u64),
        limits: Vec<Limit>,
        budget: Option<u64>,
        st: &StatVfs,
        usage: Usage,
    ) -> Self {
        let (total, available) = memory;
        let ceiling = limits.iter().fold(total, |n, l| n.min(l.max_bytes));
        let host_reserve_bytes = ceiling.max(available).div_ceil(4);
        let host = available.saturating_sub(host_reserve_bytes);
        let headroom = limits.iter().fold(host, |bytes, limit| {
            bytes.min(limit.max_bytes.saturating_sub(limit.current_bytes))
        });
        let mut capacity = Self {
            mem_available_bytes: available,
            ceiling_bytes: ceiling,
            host_reserve_bytes,
            usage: Usage::Exact(0),
            memory_headroom_bytes: headroom,
            growth_budget_bytes: 0,
            cargo_jobs: (headroom < 2 << 30).then_some(1),
            budget_bytes: budget.unwrap_or(8 << 30).min(ceiling / 4),
            tmpfs_avail_bytes: root::free(st),
            tmpfs_free_inodes: (st.f_files > 0).then_some(st.f_favail),
            ancestor_limits: limits,
        };
        capacity.set_usage(usage);
        capacity
    }

    // Existing cache pages already affect available memory. Only charge *new*
    // allocations here and leave half the headroom for the compiler and linker.
    pub fn set_usage(&mut self, usage: Usage) {
        self.growth_budget_bytes = self
            .budget_bytes
            .saturating_sub(usage.bytes())
            .min(self.tmpfs_avail_bytes)
            .min(self.memory_headroom_bytes.div_ceil(2));
        self.usage = usage;
    }
    pub fn hold(&self, needed: u64) -> Option<(&'static str, &'static str)> {
        [
            (
                self.mem_available_bytes
                    .saturating_sub(self.host_reserve_bytes)
                    < needed,
                "host_reserve",
                "Insufficient available host memory after retaining host headroom.",
            ),
            (
                self.ancestor_limits
                    .iter()
                    .any(|l| l.max_bytes.saturating_sub(l.current_bytes) < needed),
                "cgroup_headroom",
                "The command's cgroup has insufficient memory headroom.",
            ),
            (
                self.budget_bytes.saturating_sub(self.usage.bytes()) < needed,
                "arena_budget",
                "The arena budget has insufficient space for this reserve.",
            ),
            (
                self.tmpfs_avail_bytes < needed,
                "tmpfs_bytes",
                "Insufficient free bytes on the selected tmpfs.",
            ),
            (
                self.tmpfs_free_inodes.is_some_and(|n| n < root::INODES),
                "tmpfs_inodes",
                "Too few free inodes on the selected tmpfs.",
            ),
            (
                self.growth_budget_bytes < needed,
                "memory_pressure",
                "The automatic growth budget leaves room for the process itself.",
            ),
        ]
        .into_iter()
        .find(|(held, _, _)| *held)
        .map(|(_, code, detail)| (code, detail))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const MIB: u64 = 1 << 20;
    const GIB: u64 = 1 << 30;

    fn volume() -> Result<StatVfs> {
        let mut st = rustix::fs::statvfs(".")?;
        st.f_frsize = 4096;
        st.f_bavail = 32 * GIB / st.f_frsize;
        st.f_favail = 1024;
        Ok(st)
    }

    #[test]
    fn pressure_shrinks_growth_and_parallelism_without_charging_existing_pages_twice() -> Result<()>
    {
        let st = volume()?;
        let mut cap = Capacity::sample(
            (4 * GIB, GIB + 512 * MIB),
            vec![],
            None,
            &st,
            Usage::Exact(640 * MIB),
        );
        assert_eq!(cap.memory_headroom_bytes, 512 * MIB);
        assert_eq!(cap.growth_budget_bytes, 256 * MIB);
        assert_eq!(cap.cargo_jobs, Some(1));
        assert!(cap.hold(256 * MIB).is_none());
        assert_eq!(
            cap.hold(256 * MIB + 1).map(|h| h.0),
            Some("memory_pressure")
        );
        cap.set_usage(Usage::Exact(GIB - 1));
        assert_eq!(cap.growth_budget_bytes, 1);
        assert_eq!(cap.hold(2).map(|h| h.0), Some("arena_budget"));
        Ok(())
    }

    #[test]
    fn tightest_ancestor_and_tmpfs_can_independently_constrain_a_big_host() -> Result<()> {
        let mut st = volume()?;
        let limits = vec![
            Limit {
                path: "/child".into(),
                max_bytes: 2 * GIB,
                current_bytes: 0,
            },
            Limit {
                path: "/parent".into(),
                max_bytes: 8 * GIB,
                current_bytes: 8 * GIB - 100 * MIB,
            },
        ];
        let sample = |st: &StatVfs, limits| {
            Capacity::sample((64 * GIB, 60 * GIB), limits, None, st, Usage::Exact(0))
        };
        let roomy = sample(&st, vec![]);
        assert_eq!(roomy.growth_budget_bytes, 8 * GIB);
        assert_eq!(roomy.cargo_jobs, None);
        let constrained = sample(&st, limits);
        assert_eq!(constrained.budget_bytes, 512 * MIB);
        assert_eq!(constrained.growth_budget_bytes, 50 * MIB);
        assert_eq!(constrained.cargo_jobs, Some(1));
        assert_eq!(
            constrained.hold(64 * MIB).map(|h| h.0),
            Some("memory_pressure")
        );
        st.f_bavail = 1;
        let tiny = sample(&st, vec![]);
        assert_eq!(tiny.growth_budget_bytes, 4096);
        assert_eq!(tiny.hold(4097).map(|h| h.0), Some("tmpfs_bytes"));
        Ok(())
    }
}
