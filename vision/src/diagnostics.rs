//! Bounded worker events and process resource measurements.
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    #[default]
    Info,
    Warn,
    Error,
}

#[derive(Clone, Debug, Serialize)]
pub struct Event {
    pub unix_ms: u64,
    pub level: Level,
    pub category: &'static str,
    pub status: String,
    pub repeats: u64,
    #[serde(skip)]
    last: Instant,
}

#[derive(Clone)]
pub struct Log {
    minimum: Level,
    events: Arc<Mutex<VecDeque<Event>>>,
}

impl Log {
    pub fn new(minimum: Level) -> Self {
        Self {
            minimum,
            events: Arc::new(Mutex::new(VecDeque::with_capacity(128))),
        }
    }

    pub fn record(&self, level: Level, category: &'static str, status: impl Into<String>) {
        self.record_at(Instant::now(), level, category, status.into());
    }

    fn record_at(&self, now: Instant, level: Level, category: &'static str, status: String) {
        if level < self.minimum {
            return;
        }
        let mut events = self.events.lock().unwrap();
        if let Some(existing) = events.iter_mut().rev().find(|event| {
            event.category == category
                && event.status == status
                && now.saturating_duration_since(event.last) < Duration::from_secs(10)
        }) {
            existing.last = now;
            existing.repeats += 1;
            return;
        }
        if events.len() == 128 {
            events.pop_front();
        }
        events.push_back(Event {
            unix_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
            level,
            category,
            status,
            repeats: 1,
            last: now,
        });
    }

    pub fn entries(&self) -> Vec<Event> {
        self.events.lock().unwrap().iter().cloned().collect()
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct Resources {
    pub cpu_percent: Option<f64>,
    pub resident_bytes: Option<u64>,
}

#[derive(Clone)]
pub struct ResourcesMonitor {
    previous: Arc<Mutex<(Instant, Option<Duration>, Resources)>>,
}

impl Default for ResourcesMonitor {
    fn default() -> Self {
        Self {
            previous: Arc::new(Mutex::new((
                Instant::now(),
                cpu_time(),
                Resources {
                    cpu_percent: None,
                    resident_bytes: resident_memory(),
                },
            ))),
        }
    }
}

impl ResourcesMonitor {
    pub fn read(&self) -> Resources {
        let mut previous = self.previous.lock().unwrap();
        let now = Instant::now();
        let since = now.saturating_duration_since(previous.0);
        if since >= Duration::from_secs(1) {
            let cpu = cpu_time();
            let cpu_percent = cpu
                .zip(previous.1)
                .and_then(|(new, old)| new.checked_sub(old))
                .map(|used| 100. * used.as_secs_f64() / since.as_secs_f64());
            *previous = (
                now,
                cpu,
                Resources {
                    cpu_percent,
                    resident_bytes: resident_memory(),
                },
            );
        }
        previous.2
    }
}

#[cfg(target_os = "linux")]
fn cpu_time() -> Option<Duration> {
    let time = nix::time::clock_gettime(nix::time::ClockId::CLOCK_PROCESS_CPUTIME_ID).ok()?;
    Some(Duration::new(
        time.tv_sec().try_into().ok()?,
        time.tv_nsec().try_into().ok()?,
    ))
}

#[cfg(not(target_os = "linux"))]
fn cpu_time() -> Option<Duration> {
    None
}

fn resident_memory() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    parse_rss(&status)
}

fn parse_rss(status: &str) -> Option<u64> {
    let mut words = status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))?
        .split_whitespace();
    let kib: u64 = words.next()?.parse().ok()?;
    (words.next()? == "kB").then_some(())?;
    kib.checked_mul(1024)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_aggregates_repetitions_and_stays_bounded() {
        let log = Log::new(Level::Warn);
        let now = Instant::now();
        log.record_at(now, Level::Info, "camera", "online".into());
        for _ in 0..1000 {
            log.record_at(now, Level::Warn, "camera", "timeout".into());
        }
        assert_eq!(log.entries().len(), 1);
        assert_eq!(log.entries()[0].repeats, 1000);
        for i in 0..200 {
            log.record_at(now, Level::Error, "test", i.to_string());
        }
        assert_eq!(log.entries().len(), 128);
    }

    #[test]
    fn rss_parser_checks_units_and_scales_to_bytes() {
        assert_eq!(parse_rss("VmSize: 9 kB\nVmRSS:\t64 kB"), Some(65_536));
        assert_eq!(parse_rss("VmRSS: 8 bytes"), None);
        assert_eq!(parse_rss("VmSize: 64 kB"), None);
    }
}
