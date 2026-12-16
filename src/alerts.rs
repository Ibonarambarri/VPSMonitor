//! Alerts with hysteresis: load must stay high for a few minutes before it counts,
//! and clears only once it falls clearly below the limit.

use crate::config::Preferences;
use crate::coolify::Project;
use crate::metrics::Metrics;
use std::collections::HashMap;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Health {
    Unknown,
    Healthy,
    Warning,
    Critical,
}

pub const FAILURES_BEFORE_DOWN: u32 = 2;
const HYSTERESIS: f64 = 5.0;
const SUSTAINED_LOAD: Duration = Duration::from_secs(3 * 60);
const SUSTAINED_STEAL: Duration = Duration::from_secs(5 * 60);
/// Boot-time units that commonly fail on VPS images without affecting the server.
const BENIGN_UNITS: [&str; 6] = [
    "systemd-networkd-wait-online.service",
    "NetworkManager-wait-online.service",
    "cloud-init.service",
    "cloud-init-local.service",
    "cloud-config.service",
    "cloud-final.service",
];

/// Who raises an alert. Each check replaces only its own alerts, so a failed check
/// leaves the others as they were.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    Ssh,
    Metrics,
    Coolify,
    Resources,
}

#[derive(Clone, Debug)]
pub struct Alert {
    pub source: Source,
    key: String,
    pub health: Health,
    pub title: String,
    pub detail: String,
    sustain: Duration,
}

impl Alert {
    pub fn new(source: Source, key: impl Into<String>, health: Health, title: impl Into<String>, detail: impl Into<String>) -> Self {
        Alert { source, key: key.into(), health, title: title.into(), detail: detail.into(), sustain: Duration::ZERO }
    }

    fn lasting(mut self, sustain: Duration) -> Self {
        self.sustain = sustain;
        self
    }
}

#[derive(Debug, PartialEq)]
pub struct Notification {
    pub title: String,
    pub body: String,
}

#[derive(Default)]
pub struct Alerts {
    pub active: Vec<Alert>,
    pending: HashMap<String, Instant>,
}

impl Alerts {
    /// Time asleep or disconnected does not count as sustained load.
    pub fn forget_pending(&mut self) {
        self.pending.clear();
    }

    fn is_active(&self, key: &str) -> bool {
        self.active.iter().any(|a| a.key == key)
    }

    /// Returns the notifications for alerts that started or ended.
    pub fn update(&mut self, source: Source, candidates: Vec<Alert>, now: Instant) -> Vec<Notification> {
        let mut notifications = Vec::new();
        if source == Source::Metrics {
            self.pending.retain(|key, _| candidates.iter().any(|c| c.key == *key));
        }
        let (previous, mut next): (Vec<_>, Vec<_>) = self.active.drain(..).partition(|a| a.source == source);
        for old in &previous {
            if !candidates.iter().any(|c| c.key == old.key) {
                notifications.push(Notification { title: format!("Resuelto: {}", old.title), body: "Vuelve a la normalidad.".into() });
            }
        }
        for alert in candidates {
            if !previous.iter().any(|old| old.key == alert.key) {
                if !alert.sustain.is_zero() {
                    let since = *self.pending.entry(alert.key.clone()).or_insert(now);
                    if now.duration_since(since) < alert.sustain {
                        continue;
                    }
                    self.pending.remove(&alert.key);
                }
                notifications.push(Notification { title: alert.title.clone(), body: alert.detail.clone() });
            }
            next.push(alert);
        }
        next.sort_by_key(|a| std::cmp::Reverse(a.health));
        self.active = next;
        notifications
    }

    pub fn for_metrics(&self, metrics: &Metrics, limits: &Preferences) -> Vec<Alert> {
        let exceeds = |key: &str, value: f64, limit: f64| value >= if self.is_active(key) { limit - HYSTERESIS } else { limit };
        let warning = |key: &str, title: String, detail: String| Alert::new(Source::Metrics, key, Health::Warning, title, detail);
        let mut alerts = Vec::new();
        let cpu = metrics.cpu.unwrap_or(0.0);
        if exceeds("cpu", cpu, limits.cpu_limit) {
            alerts.push(warning("cpu", "CPU alta".into(), format!("{cpu:.0} % de uso sostenido.")).lasting(SUSTAINED_LOAD));
        }
        let memory = metrics.memory();
        if exceeds("memory", memory, limits.memory_limit) {
            alerts.push(warning("memory", "Memoria alta".into(), format!("{memory:.0} % de RAM en uso.")).lasting(SUSTAINED_LOAD));
        }
        if exceeds("steal", metrics.steal, 20.0) {
            let detail = format!("Steal del {:.0} %: el host del VPS está saturado.", metrics.steal);
            alerts.push(warning("steal", "CPU robada por el proveedor".into(), detail).lasting(SUSTAINED_STEAL));
        }
        for disk in &metrics.disks {
            let (key, used) = (format!("disk.{}", disk.mount), disk.percent());
            if exceeds(&key, used, limits.disk_limit) {
                let health = if used >= 95.0 { Health::Critical } else { Health::Warning };
                let title = format!("Disco {} casi lleno", disk.mount);
                alerts.push(Alert::new(Source::Metrics, key, health, title, format!("{used:.0} % ocupado.")));
            }
        }
        let units: Vec<&str> = metrics.failed_units.iter().map(String::as_str).filter(|u| !BENIGN_UNITS.contains(u)).collect();
        if !units.is_empty() {
            alerts.push(warning("units", "Servicios systemd fallidos".into(), units.join(", ")));
        }
        for container in metrics.containers.iter().filter(|c| c.health() == Health::Critical) {
            let (key, title) = (format!("container.{}", container.name), format!("Contenedor {}", container.name));
            alerts.push(Alert::new(Source::Metrics, key, Health::Critical, title, container.status.clone()));
        }
        alerts
    }
}

pub fn for_projects(projects: &[Project]) -> Vec<Alert> {
    let resources = projects.iter().flat_map(|p| p.resources.iter().map(move |r| (p, r)));
    resources
        .filter(|(_, r)| r.health() == Health::Critical)
        .map(|(p, r)| {
            let (title, detail) = (format!("{} con problemas", r.name), format!("{} · {}", p.name, r.status_text()));
            Alert::new(Source::Resources, format!("resource.{}", r.id), Health::Critical, title, detail)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::Disk;

    fn at_cpu(cpu: f64) -> Metrics {
        Metrics { cpu: Some(cpu), ..Metrics::default() }
    }

    fn check(alerts: &mut Alerts, metrics: &Metrics, now: Instant) -> Vec<String> {
        let candidates = alerts.for_metrics(metrics, &Preferences::default());
        alerts.update(Source::Metrics, candidates, now).into_iter().map(|n| n.title).collect()
    }

    #[test]
    fn load_must_last_and_clears_with_margin() {
        let (mut alerts, start) = (Alerts::default(), Instant::now());
        let at = |seconds| start + Duration::from_secs(seconds);
        assert!(check(&mut alerts, &at_cpu(95.0), at(0)).is_empty());
        assert!(check(&mut alerts, &at_cpu(50.0), at(60)).is_empty());
        assert!(check(&mut alerts, &at_cpu(95.0), at(120)).is_empty());
        assert!(check(&mut alerts, &at_cpu(95.0), at(200)).is_empty());
        assert_eq!(check(&mut alerts, &at_cpu(95.0), at(300)), ["CPU alta"]);
        assert!(check(&mut alerts, &at_cpu(87.0), at(310)).is_empty());
        assert_eq!(check(&mut alerts, &at_cpu(80.0), at(320)), ["Resuelto: CPU alta"]);
        assert!(alerts.active.is_empty());
    }

    #[test]
    fn sources_are_independent() {
        let (mut alerts, now) = (Alerts::default(), Instant::now());
        let full = Disk { device: "a".into(), mount: "/".into(), used: 96.0, available: 4.0 };
        let metrics = Metrics { disks: vec![full], failed_units: vec!["cloud-init.service".into()], ..Metrics::default() };
        assert_eq!(check(&mut alerts, &metrics, now), ["Disco / casi lleno"]);
        let down = Alert::new(Source::Ssh, "ssh", Health::Critical, "Servidor sin respuesta", "");
        assert_eq!(alerts.update(Source::Ssh, vec![down], now).len(), 1);
        assert_eq!(alerts.active.len(), 2);
        assert_eq!(alerts.update(Source::Ssh, vec![], now)[0].title, "Resuelto: Servidor sin respuesta");
        assert_eq!(alerts.active.len(), 1);
    }
}
