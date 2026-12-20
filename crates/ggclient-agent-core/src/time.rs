use std::time::{Duration, Instant};

use chrono::{DateTime, SecondsFormat, Utc};

/// Deterministic time source abstraction so heartbeat/scheduling logic can be
/// tested with a fake clock.
pub trait Clock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
    /// Monotonic milliseconds since an arbitrary fixed origin. Only differences
    /// are meaningful; never compare with wall-clock time.
    fn mono_ms(&self) -> u64;
}

#[derive(Debug)]
pub struct SystemClock {
    origin: Instant,
}

impl SystemClock {
    pub fn new() -> Self {
        Self {
            origin: Instant::now(),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }

    fn mono_ms(&self) -> u64 {
        self.origin.elapsed().as_millis() as u64
    }
}

/// Formats timestamps consistently as UTC RFC 3339 with milliseconds.
pub fn iso(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Parse a persisted RFC 3339 timestamp back into UTC.
pub fn parse_iso(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

/// Source of jitter in `[0, 1)`. Tests inject a deterministic implementation.
pub trait Jitter: Send + Sync {
    fn unit(&self) -> f64;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct RandomJitter;

impl Jitter for RandomJitter {
    fn unit(&self) -> f64 {
        use rand::Rng;
        rand::thread_rng().gen::<f64>()
    }
}

/// Deterministic jitter source used by tests and by explicit fixed-jitter runs.
#[derive(Debug, Clone, Copy)]
pub struct FixedJitter(pub f64);

impl FixedJitter {
    pub fn midpoint() -> Self {
        Self(0.5)
    }
}

impl Jitter for FixedJitter {
    fn unit(&self) -> f64 {
        self.0.clamp(0.0, 1.0)
    }
}

/// Applies symmetric jitter: factor in `[1 - fraction, 1 + fraction)`.
pub fn apply_jitter(base: Duration, jitter_fraction: f64, unit: f64) -> Duration {
    if jitter_fraction <= 0.0 {
        return base;
    }
    let factor = 1.0 + jitter_fraction * (2.0 * unit - 1.0);
    let millis = (base.as_secs_f64() * 1000.0 * factor).round();
    if millis <= 1.0 {
        Duration::from_millis(1)
    } else {
        Duration::from_millis(millis as u64)
    }
}

/// Small persisted runtime status shared with IPC without storing it in SQLite.
#[derive(Debug, Default)]
pub struct RuntimeStatus {
    api_reachable: std::sync::atomic::AtomicBool,
}

impl RuntimeStatus {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_api_reachable(&self, reachable: bool) {
        self.api_reachable
            .store(reachable, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn api_reachable(&self) -> bool {
        self.api_reachable.load(std::sync::atomic::Ordering::SeqCst)
    }
}
