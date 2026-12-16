//! Turns the samples printed by `sample.sh` into metrics.

use crate::alerts::Health;

#[derive(Clone, Debug, Default)]
pub struct Metrics {
    /// `None` until there are two samples to compare.
    pub cpu: Option<f64>,
    pub steal: f64,
    pub cores: u32,
    pub memory_used: f64,
    pub memory_total: f64,
    pub uptime: f64,
    pub disks: Vec<Disk>,
    pub failed_units: Vec<String>,
    pub containers: Vec<Container>,
    pub(crate) ticks: Option<[f64; 8]>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Disk {
    pub device: String,
    pub mount: String,
    pub used: f64,
    pub available: f64,
}

#[derive(Clone, Debug)]
pub struct Container {
    pub name: String,
    pub state: String,
    pub status: String,
}

impl Disk {
    /// Same as `df`: reserved blocks are not counted as available.
    pub fn percent(&self) -> f64 {
        percent(self.used, self.used + self.available)
    }
}

impl Container {
    pub fn health(&self) -> Health {
        if ["restarting", "dead"].contains(&self.state.as_str()) || self.status.contains("(unhealthy)") {
            Health::Critical
        } else {
            Health::Healthy
        }
    }
}

fn percent(part: f64, total: f64) -> f64 {
    if total > 0.0 { (part / total * 100.0).clamp(0.0, 100.0) } else { 0.0 }
}

impl Metrics {
    pub fn memory(&self) -> f64 {
        percent(self.memory_used, self.memory_total)
    }

    pub fn root_disk(&self) -> Option<&Disk> {
        self.disks.iter().find(|d| d.mount == "/").or(self.disks.first())
    }

    /// Forget the CPU counters, e.g. after a reconnection, so the next value does not average over the gap.
    pub fn restart_cpu(&mut self) {
        self.ticks = None;
    }

    /// Applies a sample. CPU is the average since the previous one.
    pub fn update(&mut self, sample: &str) -> Result<(), String> {
        let mut ticks = None;
        let mut memory = None;
        for (key, value) in sample.lines().filter_map(|l| l.split_once('=')) {
            let numbers = || value.split_whitespace().filter_map(|n| n.parse::<f64>().ok());
            match key {
                // user nice system idle iowait irq softirq steal; guest time is already part of user.
                "STAT" => {
                    let mut fields = [0.0; 8];
                    fields.iter_mut().zip(numbers()).for_each(|(field, n)| *field = n);
                    ticks = Some(fields);
                }
                "CORES" => self.cores = value.parse().unwrap_or(0),
                "MEM" => memory = numbers().next().zip(numbers().nth(1)),
                "UPTIME" => self.uptime = value.parse().unwrap_or(0.0),
                "FULL" => {
                    self.disks.clear();
                    self.failed_units.clear();
                    self.containers.clear();
                }
                "DISK" => self.add_disk(value),
                "FAILED" => self.failed_units.push(value.into()),
                "CTR" => {
                    if let [name, state, status] = value.splitn(3, '|').collect::<Vec<_>>()[..] {
                        self.containers.push(Container { name: name.into(), state: state.into(), status: status.into() });
                    }
                }
                _ => {}
            }
        }
        let (Some(ticks), Some((total, free))) = (ticks, memory.filter(|(total, _)| *total > 0.0)) else {
            return Err("El VPS devolvió métricas con un formato inesperado.".into());
        };
        self.memory_total = total * 1024.0;
        self.memory_used = (total - free).max(0.0) * 1024.0;
        if let Some(previous) = self.ticks {
            let delta: Vec<f64> = ticks.iter().zip(previous).map(|(now, before)| now - before).collect();
            let elapsed: f64 = delta.iter().sum();
            if elapsed > 0.0 {
                self.cpu = Some(percent(elapsed - delta[3] - delta[4], elapsed));
                self.steal = percent(delta[7], elapsed);
            }
        }
        self.ticks = Some(ticks);
        Ok(())
    }

    fn add_disk(&mut self, value: &str) {
        let fields: Vec<&str> = value.splitn(4, '|').collect();
        let [device, used, available, mount] = fields[..] else { return };
        let (Ok(used), Ok(available)) = (used.parse(), available.parse()) else { return };
        let disk = Disk { device: device.into(), mount: mount.into(), used, available };
        // Bind mounts repeat the device; keep its shortest mount point.
        match self.disks.iter_mut().find(|d| d.device == disk.device) {
            Some(known) if disk.mount.len() < known.mount.len() => *known = disk,
            Some(_) => {}
            None => self.disks.push(disk),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIRST: &str = "STAT= 313 0 221 16179 53 0 83 7 0 0\nCORES=10\nMEM=8388608 4194304\nUPTIME=93784.50\nFULL=1\n\
        DISK=/dev/vda1|75161927680|96636764160|/etc/hosts\nDISK=/dev/vda1|75161927680|96636764160|/\n\
        DISK=/dev/vdb|900|100|/mnt/data volume\nFAILED=backup.service\nCTR=api|running|Up 2 hours (unhealthy)\nCTR=db|running|Up 3 days\n";

    #[test]
    fn parses_samples() {
        let mut metrics = Metrics::default();
        metrics.update(FIRST).unwrap();
        assert_eq!(metrics.cpu, None);
        assert_eq!(metrics.memory(), 50.0);
        assert_eq!(metrics.root_disk().unwrap().percent(), 43.75);
        assert_eq!(metrics.disks.iter().map(|d| d.mount.as_str()).collect::<Vec<_>>(), ["/", "/mnt/data volume"]);
        assert_eq!(metrics.containers.iter().map(Container::health).collect::<Vec<_>>(), [Health::Critical, Health::Healthy]);

        metrics.update("STAT= 414 0 222 16983 153 0 84 107 0 0\nCORES=10\nMEM=8388608 4194304\n").unwrap();
        // 1107 ticks elapsed, 904 idle or iowait. Steal counts as busy time, as in top.
        assert!((metrics.cpu.unwrap() - 203.0 / 1107.0 * 100.0).abs() < 0.01);
        assert!((metrics.steal - 100.0 / 1107.0 * 100.0).abs() < 0.01);
        // A fast sample keeps the last known disks.
        assert_eq!(metrics.disks.len(), 2);
        metrics.update(FIRST).unwrap();
        assert_eq!((metrics.disks.len(), metrics.failed_units.len()), (2, 1));
    }

    #[test]
    fn rejects_incomplete_samples() {
        assert!(Metrics::default().update("MEM=1024 512\n").is_err());
        assert!(Metrics::default().update("STAT= 1 2 3 4\n").is_err());
    }
}
