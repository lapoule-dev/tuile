// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The shaped network: `docs/23-flight-bench.md` §6.
//!
//! A [`Profile`] is the scenario's `[network]` table. What it says is applied
//! by the corridor server in three independent parts, each a component that
//! needs neither a socket nor a wall clock to be tested:
//!
//! - **Latency and loss are draws**, pure functions of the profile's seed and
//!   of the request ([`Profile::latency_us`], [`Profile::is_lost`]). A draw is
//!   keyed by the request's route, level, column and row and by how many
//!   times that very tile was asked for before, never by the order requests
//!   arrive in: two runs of one scenario draw the same latency for the same
//!   request however the viewer's connections interleave.
//! - **Bandwidth is one [`Link`] shared by every connection**: a virtual-time
//!   schedule held in an atomic. A response reserves the slot its next chunk
//!   takes on the link and sleeps until the slot ends; no lock is held across
//!   an await, and responses that are in flight together interleave chunk by
//!   chunk, so a small one is never held behind a large one beyond one chunk
//!   of the link's time.
//! - **Concurrency** is a bound on requests in flight, enforced by the server
//!   with a semaphore of [`Profile::concurrency`] permits.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::time::Instant;

/// The standard normal's 95th percentile: a log-normal latency whose median
/// is `m` and whose 95th percentile is `p` has `σ = ln(p / m) / Z95`.
pub const Z95: f64 = 1.644_853_626_951_472_2;

/// Bits in a megabit's worth of bytes: the profile states Mbit/s.
const BYTES_PER_MBIT: f64 = 1_000_000.0 / 8.0;

/// Latency per request: log-normal.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LatencyProfile {
    pub median: f64,
    pub p95: f64,
}

impl LatencyProfile {
    /// The log-normal's `σ`.
    pub fn sigma(&self) -> f64 {
        (self.p95 / self.median).ln() / Z95
    }
}

/// The scenario's `[network]` table, checked.
#[derive(Debug, Clone, PartialEq)]
pub struct Profile {
    pub name: String,
    pub seed: u64,
    /// Milliseconds; `None` adds no latency.
    pub latency_ms: Option<LatencyProfile>,
    /// Shared by every connection; `None` is unbounded.
    pub bandwidth_mbps: Option<f64>,
    /// Requests in flight at once.
    pub concurrency: usize,
    /// Share of requests answered 503.
    pub loss: f64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    profile: String,
    seed: u64,
    latency_ms: Option<LatencyProfile>,
    bandwidth_mbps: Option<f64>,
    concurrency: usize,
    loss: Option<f64>,
}

/// What a request is, for the draws: the route (`terrain`, `imagery`,
/// `layer.json`), the level, the column and the row as the client asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DrawKey<'a> {
    pub route: &'a str,
    pub level: u32,
    pub x: u64,
    pub y: u64,
}

/// SplitMix64's finaliser: a full-avalanche mix of 64 bits.
fn mix(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// Folds a value into a running hash.
fn fold(h: u64, v: u64) -> u64 {
    mix(h ^ v.wrapping_mul(0xff51_afd7_ed55_8ccd))
}

/// A uniform number in the open interval (0, 1) from 64 bits: 53 bits, offset
/// by half a step so that neither end is reachable (its logarithm is taken).
fn unit(h: u64) -> f64 {
    ((h >> 11) as f64 + 0.5) / (1u64 << 53) as f64
}

/// What a scenario that states no profile answers at once: nothing of the
/// link is shaped, so the only bound left is how many requests the server
/// takes together. The viewer's own in-flight quota is what bounds such a
/// run.
const DEFAULT_CONCURRENCY: usize = 128;

/// Streams of draws that share a seed and a key and must not agree.
const STREAM_LATENCY_A: u64 = 1;
const STREAM_LATENCY_B: u64 = 2;
const STREAM_LOSS: u64 = 3;

impl Profile {
    /// A network that adds nothing: no latency, no bandwidth bound, no loss.
    /// What a test runs against to see that the shaping is what it measures.
    pub fn unshaped(seed: u64, concurrency: usize) -> Self {
        Self {
            name: "unshaped".to_owned(),
            seed,
            latency_ms: None,
            bandwidth_mbps: None,
            concurrency,
            loss: 0.0,
        }
    }

    /// Reads the profile of a scenario file (its `[network]` table), or of a
    /// file that is only such a table.
    ///
    /// A scenario file that states no `[network]` adds nothing to the link
    /// (§3.8: "with neither it adds nothing"). It is told from a file that is
    /// only a profile by its `[scenario]` table: without that, the file's own
    /// values are the profile, and a missing field is an error.
    pub fn parse(text: &str) -> Result<Self, String> {
        let table: toml::Table = toml::from_str(text).map_err(|e| format!("network: {e}"))?;
        if !table.contains_key("network") && table.contains_key("scenario") {
            return Ok(Self::unshaped(0, DEFAULT_CONCURRENCY));
        }
        let value = match table.get("network") {
            Some(network) => network.clone(),
            None => toml::Value::Table(table),
        };
        let file: File = value.try_into().map_err(|e| format!("network: {e}"))?;
        Self::from_file(file)
    }

    fn from_file(file: File) -> Result<Self, String> {
        if file.profile.is_empty() {
            return Err("network.profile is a name".to_owned());
        }
        if file.concurrency == 0 {
            return Err("network.concurrency is at least 1".to_owned());
        }
        let loss = file.loss.unwrap_or(0.0);
        if !(0.0..=1.0).contains(&loss) {
            return Err(format!("network.loss is a share within [0, 1], not {loss}"));
        }
        if let Some(l) = file.latency_ms {
            if !(l.median.is_finite() && l.median > 0.0) {
                return Err(format!(
                    "network.latency_ms.median is above zero, not {}",
                    l.median
                ));
            }
            if !(l.p95.is_finite() && l.p95 >= l.median) {
                return Err(format!(
                    "network.latency_ms.p95 ({}) is not below the median ({})",
                    l.p95, l.median
                ));
            }
        }
        if let Some(b) = file.bandwidth_mbps {
            if !(b.is_finite() && b > 0.0) {
                return Err(format!("network.bandwidth_mbps is above zero, not {b}"));
            }
        }
        Ok(Self {
            name: file.profile,
            seed: file.seed,
            latency_ms: file.latency_ms,
            bandwidth_mbps: file.bandwidth_mbps,
            concurrency: file.concurrency,
            loss,
        })
    }

    /// The profile as the table the manifest's digest is taken of.
    fn table(&self) -> toml::Value {
        let mut t = toml::Table::new();
        t.insert("profile".into(), self.name.clone().into());
        t.insert("seed".into(), toml::Value::Integer(self.seed as i64));
        if let Some(l) = self.latency_ms {
            let mut lt = toml::Table::new();
            lt.insert("median".into(), toml::Value::Float(l.median));
            lt.insert("p95".into(), toml::Value::Float(l.p95));
            t.insert("latency_ms".into(), toml::Value::Table(lt));
        }
        if let Some(b) = self.bandwidth_mbps {
            t.insert("bandwidth_mbps".into(), toml::Value::Float(b));
        }
        t.insert(
            "concurrency".into(),
            toml::Value::Integer(self.concurrency as i64),
        );
        t.insert("loss".into(), toml::Value::Float(self.loss));
        toml::Value::Table(t)
    }

    /// The manifest's `network.digest`: the first 16 hex digits of the
    /// SHA-256 of the profile's canonical TOML (the scenario's canonical form,
    /// of the values and not of the file's text).
    pub fn digest(&self) -> String {
        let mut canonical = String::new();
        crate::digest::canonical_value(&self.table(), &mut canonical);
        Sha256::digest(canonical.as_bytes())
            .iter()
            .take(8)
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// A uniform draw in (0, 1) of one stream for one request.
    fn draw(&self, stream: u64, key: &DrawKey<'_>, nth: u32) -> f64 {
        let mut h = fold(self.seed, stream);
        for b in key.route.bytes() {
            h = fold(h, u64::from(b));
        }
        h = fold(h, u64::from(key.level));
        h = fold(h, key.x);
        h = fold(h, key.y);
        h = fold(h, u64::from(nth));
        unit(h)
    }

    /// The latency of the `nth` request (from 0) for `key`, microseconds.
    ///
    /// Log-normal with the profile's median and 95th percentile, from a
    /// Box-Muller transform of two keyed uniform draws; rounded to the
    /// microsecond. Zero when the profile states no latency. A pure function:
    /// the same seed, key and count give the same number on every call.
    pub fn latency_us(&self, key: &DrawKey<'_>, nth: u32) -> u64 {
        let Some(l) = self.latency_ms else { return 0 };
        let u1 = self.draw(STREAM_LATENCY_A, key, nth);
        let u2 = self.draw(STREAM_LATENCY_B, key, nth);
        let z = (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos();
        let ms = l.median * (l.sigma() * z).exp();
        (ms * 1000.0).round() as u64
    }

    /// Whether the `nth` request for `key` is one the profile loses (answered
    /// 503). Never when the profile's loss is 0, always when it is 1.
    pub fn is_lost(&self, key: &DrawKey<'_>, nth: u32) -> bool {
        self.draw(STREAM_LOSS, key, nth) < self.loss
    }

    /// The link this profile's bandwidth makes, its clock starting at `base`.
    pub fn link(&self, base: Instant) -> Link {
        Link::new(self.bandwidth_mbps, base)
    }
}

/// The bandwidth shared by every connection: a schedule of virtual time.
///
/// `free_at` is the instant the link next has nothing reserved, in
/// nanoseconds after `base`. A response reserves the time its chunk takes
/// (`bytes / rate`) from the later of now and `free_at`, with a
/// compare-and-swap, and waits until its slot ends. Nothing is held while it
/// waits: the schedule is one integer, so a slow response does not hold a
/// lock another response needs, and the aggregate rate is the profile's by
/// construction, whatever the number of responses.
#[derive(Debug)]
pub struct Link {
    base: Instant,
    bytes_per_s: Option<f64>,
    free_at_ns: AtomicU64,
}

impl Link {
    /// `bandwidth_mbps` megabits a second; `None` is unbounded.
    pub fn new(bandwidth_mbps: Option<f64>, base: Instant) -> Self {
        Self {
            base,
            bytes_per_s: bandwidth_mbps.map(|m| m * BYTES_PER_MBIT),
            free_at_ns: AtomicU64::new(0),
        }
    }

    /// The time `bytes` take on the link, nanoseconds, rounded up; zero when
    /// the link is unbounded.
    pub fn cost_ns(&self, bytes: usize) -> u64 {
        match self.bytes_per_s {
            Some(rate) => (bytes as f64 / rate * 1e9).ceil() as u64,
            None => 0,
        }
    }

    /// Reserves the next `bytes` of the link at `now` and returns the instant
    /// the reservation ends: when those bytes have been sent.
    pub fn reserve(&self, now: Instant, bytes: usize) -> Instant {
        let now_ns = now.saturating_duration_since(self.base).as_nanos() as u64;
        let cost = self.cost_ns(bytes);
        let mut free = self.free_at_ns.load(Ordering::Relaxed);
        loop {
            let end = free.max(now_ns) + cost;
            match self.free_at_ns.compare_exchange_weak(
                free,
                end,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return self.base + Duration::from_nanos(end),
                Err(seen) => free = seen,
            }
        }
    }

    /// Sends `bytes` over the link: reserves them and sleeps until they are
    /// sent. Returns how long it waited. An unbounded link returns at once.
    pub async fn transmit(&self, bytes: usize) -> Duration {
        if self.bytes_per_s.is_none() {
            return Duration::ZERO;
        }
        let started = Instant::now();
        let end = self.reserve(started, bytes);
        tokio::time::sleep_until(end).await;
        Instant::now().saturating_duration_since(started)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scenario_with_no_network_table_adds_nothing_to_the_link() {
        // The flight's own tables are not a profile: before this, a scenario
        // without `[network]` was read as one and a run was refused for an
        // "unknown field `follow`" — which is how the bench's first run on a
        // job failed.
        let profile = Profile::parse(
            r#"
[scenario]
name = "x"
corridor = "c"

[follow]
lead_s = 2.0
"#,
        )
        .expect("a scenario that states no profile runs unshaped");
        assert_eq!(profile.name, "unshaped");
        assert_eq!(profile.latency_ms, None);
        assert_eq!(profile.bandwidth_mbps, None);
        assert_eq!(profile.loss, 0.0);
    }

    #[test]
    fn a_file_that_is_only_a_profile_still_states_every_field() {
        // Not a scenario: its own values are the profile, and a missing one
        // is an error rather than an unshaped run.
        assert!(Profile::parse("concurrency = 4\n").is_err());
    }

    const SCENARIO: &str = r#"
[scenario]
name = "x"

[network]
profile = "fibre"
seed = 1
latency_ms = { median = 40, p95 = 120 }
bandwidth_mbps = 50
concurrency = 16
loss = 0.0
"#;

    fn profile() -> Profile {
        Profile::parse(SCENARIO).expect("a profile")
    }

    #[test]
    fn a_scenarios_network_table_is_read() {
        let p = profile();
        assert_eq!(p.name, "fibre");
        assert_eq!(p.seed, 1);
        assert_eq!(
            p.latency_ms,
            Some(LatencyProfile {
                median: 40.0,
                p95: 120.0
            })
        );
        assert_eq!(p.bandwidth_mbps, Some(50.0));
        assert_eq!(p.concurrency, 16);
        assert_eq!(p.loss, 0.0);
    }

    #[test]
    fn the_digest_is_of_the_values_not_the_text() {
        let a = profile();
        let spaced = SCENARIO
            .replace("median = 40", "median   =   40.0")
            .replace("loss = 0.0", "loss = 0");
        let b = Profile::parse(&spaced).expect("profile");
        assert_eq!(a.digest(), b.digest());
        assert_eq!(a.digest().len(), 16);
        let other = Profile::parse(&SCENARIO.replace("seed = 1", "seed = 2")).expect("profile");
        assert_ne!(a.digest(), other.digest());
    }

    #[test]
    fn what_cannot_be_a_network_is_refused() {
        for (from, to) in [
            ("concurrency = 16", "concurrency = 0"),
            ("loss = 0.0", "loss = 1.5"),
            ("p95 = 120", "p95 = 10"),
            ("median = 40", "median = 0"),
            ("bandwidth_mbps = 50", "bandwidth_mbps = -1"),
            ("seed = 1", "seed = 1\nbogus = 1"),
        ] {
            assert!(
                Profile::parse(&SCENARIO.replace(from, to)).is_err(),
                "{to} is refused"
            );
        }
    }

    /// The median and the 95th percentile of the pure draws are the profile's:
    /// many draws, no socket, no clock. The log-normal's sampling error at
    /// this size is well under the bounds asserted.
    #[test]
    fn the_latency_draws_have_the_profiles_median_and_p95() {
        let p = profile();
        let n: u32 = 200_000;
        let mut draws: Vec<u64> = (0..n)
            .map(|i| {
                p.latency_us(
                    &DrawKey {
                        route: "imagery",
                        level: 12,
                        x: u64::from(i),
                        y: 7,
                    },
                    0,
                )
            })
            .collect();
        draws.sort_unstable();
        let at = |q: f64| draws[(q * f64::from(n)) as usize] as f64 / 1000.0;
        let (median, p95) = (at(0.5), at(0.95));
        assert!(
            (median - 40.0).abs() < 0.5,
            "median {median} ms against 40 ms"
        );
        assert!((p95 - 120.0).abs() < 2.5, "p95 {p95} ms against 120 ms");
    }

    #[test]
    fn one_seed_draws_one_sequence_and_another_seed_another() {
        let key = |x| DrawKey {
            route: "terrain",
            level: 9,
            x,
            y: 3,
        };
        let a = profile();
        let b = profile();
        let mut other = profile();
        other.seed = 2;
        let seq =
            |p: &Profile| -> Vec<u64> { (0..500).map(|x| p.latency_us(&key(x), 0)).collect() };
        assert_eq!(seq(&a), seq(&b), "the same seed, the same latencies");
        assert_ne!(seq(&a), seq(&other), "another seed, other latencies");
        // The count of earlier requests for the tile is part of the key: a
        // second ask for one tile is a new draw.
        assert_ne!(a.latency_us(&key(1), 0), a.latency_us(&key(1), 1));
    }

    #[test]
    fn an_unshaped_profile_adds_nothing() {
        let p = Profile::unshaped(1, 4);
        let key = DrawKey {
            route: "terrain",
            level: 1,
            x: 1,
            y: 1,
        };
        assert_eq!(p.latency_us(&key, 0), 0);
        assert!(!p.is_lost(&key, 0));
    }

    #[test]
    fn the_loss_share_is_the_profiles() {
        let mut p = profile();
        p.loss = 0.1;
        let n = 100_000u64;
        let lost = (0..n)
            .filter(|i| {
                p.is_lost(
                    &DrawKey {
                        route: "imagery",
                        level: 5,
                        x: *i,
                        y: 0,
                    },
                    0,
                )
            })
            .count() as f64;
        assert!((lost / n as f64 - 0.1).abs() < 0.005, "lost {lost} of {n}");
        p.loss = 0.0;
        assert!(!p.is_lost(
            &DrawKey {
                route: "a",
                level: 0,
                x: 0,
                y: 0
            },
            0
        ));
    }

    // The link, on tokio's paused clock: instants are exact, nothing sleeps.

    /// 8 Mbit/s is 1 000 000 bytes a second: a kilobyte takes a millisecond.
    fn link_8mbps() -> Link {
        Link::new(Some(8.0), Instant::now())
    }

    #[tokio::test(start_paused = true)]
    async fn a_lone_response_takes_its_bytes_at_the_rate() {
        let link = link_8mbps();
        let t0 = Instant::now();
        let waited = link.transmit(250_000).await;
        assert_eq!(waited, Duration::from_millis(250));
        assert_eq!(Instant::now() - t0, Duration::from_millis(250));
    }

    /// Four responses of 100 kB sent chunk by chunk (10 kB) all at once: the
    /// link's aggregate rate is the profile's, exactly, and they finish
    /// within one chunk of one another (they interleave).
    #[tokio::test(start_paused = true)]
    async fn concurrent_responses_share_the_rate_and_interleave() {
        let link = std::sync::Arc::new(link_8mbps());
        let t0 = Instant::now();
        let mut tasks = Vec::new();
        for _ in 0..4 {
            let link = link.clone();
            tasks.push(tokio::spawn(async move {
                for _ in 0..10 {
                    link.transmit(10_000).await;
                }
                Instant::now()
            }));
        }
        let mut ends = Vec::new();
        for t in tasks {
            ends.push(t.await.expect("task") - t0);
        }
        ends.sort();
        // 400 kB at 1 MB/s: the last bytes are sent at 400 ms exactly.
        assert_eq!(*ends.last().expect("ends"), Duration::from_millis(400));
        // Round-robin by reservation: the first to finish is within one
        // round (4 chunks = 40 ms) of the last.
        assert!(
            ends[3] - ends[0] <= Duration::from_millis(30),
            "{ends:?}: they finished one after another, not together"
        );
    }

    /// A small response asked for while a large one is being sent is held
    /// behind at most the chunk in front of it, not behind the large one.
    #[tokio::test(start_paused = true)]
    async fn a_small_response_is_not_held_behind_a_large_one() {
        let link = std::sync::Arc::new(link_8mbps());
        let t0 = Instant::now();
        let big = {
            let link = link.clone();
            tokio::spawn(async move {
                for _ in 0..100 {
                    link.transmit(10_000).await;
                }
                Instant::now() - t0
            })
        };
        // The large response is well under way.
        tokio::time::sleep(Duration::from_millis(105)).await;
        let asked = Instant::now();
        link.transmit(5_000).await;
        let small = Instant::now() - asked;
        let big = big.await.expect("big");
        // Its own 5 ms plus the chunk in front of it (10 ms), nothing more.
        assert!(small <= Duration::from_millis(15), "small took {small:?}");
        // And the large one lost exactly the small one's time to it.
        assert_eq!(big, Duration::from_millis(1000 + 5));
    }

    #[tokio::test(start_paused = true)]
    async fn an_unbounded_link_never_waits() {
        let link = Link::new(None, Instant::now());
        let t0 = Instant::now();
        assert_eq!(link.transmit(usize::MAX / 2).await, Duration::ZERO);
        assert_eq!(Instant::now(), t0);
    }
}
