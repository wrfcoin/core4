//! How long this node has been behind, connected and not advancing.
//!
//! `/node/sync/status` reports heights and the downloader's state, but neither
//! says how long the applied height has stood still, or that this node keeps
//! refusing the next block. This module keeps both facts for the status page
//! and for the Windows launcher's recovery check, which restarts a stuck node
//! and must never restart one that stopped on purpose.
//!
//! Node-local operator telemetry: nothing here is read by block validation,
//! state apply, the wire protocol or storage.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// How often `main` samples the node.
pub const SAMPLE_INTERVAL: Duration = Duration::from_secs(10);
/// A longer gap between samples means the PC slept (or the process was
/// suspended): that time proves nothing, so the clock starts again.
const MAX_SAMPLE_GAP: Duration = Duration::from_secs(60);
/// Names the launcher's `recovery.json`. Unset on every other node.
const AUTO_RESTART_FILE_ENV: &str = "WRFCOIN_AUTO_RESTART_STATUS_FILE";
const MAX_AUTO_RESTART_FILE_BYTES: u64 = 16 * 1024;

/// Why this node itself refused a block it was given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportRefusal {
    /// The block failed this node's validation rules.
    Validation,
    /// The block could not be applied here: a state-root mismatch, a failed
    /// disk write, or an upgrade this binary does not have.
    LocalFailure,
}

#[derive(Debug, Clone, Copy)]
struct Clock {
    height: u64,
    since: Instant,
    last_sample: Instant,
}

#[derive(Debug, Default)]
struct Progress {
    /// Running only while the node is behind and has a peer.
    clock: Option<Clock>,
    /// The last block this node refused: its height and why.
    refused: Option<(u64, ImportRefusal)>,
}

impl Progress {
    const fn new() -> Self {
        Self {
            clock: None,
            refused: None,
        }
    }

    fn sample(&mut self, height: u64, target: u64, peers: usize, now: Instant) {
        if peers == 0 || target <= height {
            self.clock = None;
            return;
        }
        match &mut self.clock {
            Some(clock)
                if clock.height == height
                    && now.saturating_duration_since(clock.last_sample) <= MAX_SAMPLE_GAP =>
            {
                clock.last_sample = now;
            },
            _ => {
                self.clock = Some(Clock {
                    height,
                    since: now,
                    last_sample: now,
                })
            },
        }
    }

    fn no_progress_secs(&self, height: u64, now: Instant) -> u64 {
        match &self.clock {
            // The gap is checked here too: a read right after a resume can come
            // before the next sample.
            Some(clock)
                if clock.height == height
                    && now.saturating_duration_since(clock.last_sample) <= MAX_SAMPLE_GAP =>
            {
                now.saturating_duration_since(clock.since).as_secs()
            },
            _ => 0,
        }
    }

    /// A refusal counts only while it is about the block this node needs next.
    fn refusal_at(&self, height: u64) -> Option<ImportRefusal> {
        self.refused
            .filter(|(refused, _)| *refused == height.saturating_add(1))
            .map(|(_, why)| why)
    }
}

static PROGRESS: Mutex<Progress> = Mutex::new(Progress::new());

fn lock() -> std::sync::MutexGuard<'static, Progress> {
    PROGRESS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Record one sample of the applied height, the peers' target and the peer count.
pub fn sample(height: u64, target: u64, peers: usize) {
    // determinism-ok: monotonic clock for operator telemetry; never a consensus input.
    lock().sample(height, target, peers, Instant::now());
}

/// Record that this node refused the block at `block_height`.
pub fn note_import_refused(block_height: u64, why: ImportRefusal) {
    lock().refused = Some((block_height, why));
}

/// The launcher's last automatic restart, as the status page may show it.
///
/// Only these typed fields leave the file, so whatever else it holds (or
/// becomes) is never served.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoRestart {
    #[serde(default)]
    pub last_restart_unix: Option<i64>,
    #[serde(default)]
    pub last_reason: Option<RestartReason>,
    #[serde(default)]
    pub last_height: Option<u64>,
    /// The limit was reached; it waits for the user to start the node.
    #[serde(default)]
    pub gave_up: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestartReason {
    Crash,
    Stuck,
}

fn read_auto_restart(path: &std::path::Path) -> Option<AutoRestart> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_AUTO_RESTART_FILE_BYTES {
        return None;
    }
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// The `progress` object of `/node/sync/status`.
#[derive(Debug, Serialize)]
pub struct ProgressReport {
    /// Seconds spent behind and connected with no block applied; 0 otherwise.
    pub no_progress_secs: u64,
    /// Set while this node refuses the very block it needs next.
    pub import_refused: Option<ImportRefusal>,
    pub auto_restart: Option<AutoRestart>,
}

pub fn report(height: u64) -> ProgressReport {
    // determinism-ok: operator config for the status page, never a consensus input.
    let auto_restart = std::env::var_os(AUTO_RESTART_FILE_ENV)
        .and_then(|path| read_auto_restart(std::path::Path::new(&path)));
    let progress = lock();
    ProgressReport {
        // determinism-ok: monotonic clock for operator telemetry; never a consensus input.
        no_progress_secs: progress.no_progress_secs(height, Instant::now()),
        import_refused: progress.refusal_at(height),
        auto_restart,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Samples every 10 s from `from` to `to` seconds after `t0`.
    fn run(
        p: &mut Progress,
        t0: Instant,
        from: u64,
        to: u64,
        height: u64,
        target: u64,
        peers: usize,
    ) {
        for s in (from..=to).step_by(10) {
            p.sample(height, target, peers, t0 + Duration::from_secs(s));
        }
    }

    #[::core::prelude::v1::test]
    fn counts_only_while_behind_and_connected() {
        let t0 = Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        let mut p = Progress::new();
        run(&mut p, t0, 0, 1800, 100, 200, 2);
        assert_eq!(p.no_progress_secs(100, at(1800)), 1800);
        // No peers: the wait is not the node's fault, so a returning peer starts at 0.
        run(&mut p, t0, 1810, 1810, 100, 200, 0);
        assert_eq!(p.no_progress_secs(100, at(1810)), 0);
        run(&mut p, t0, 1820, 1830, 100, 200, 1);
        assert_eq!(p.no_progress_secs(100, at(1830)), 10);
        // Nothing ahead: at the tip, standing still is normal.
        run(&mut p, t0, 1840, 1840, 100, 100, 1);
        assert_eq!(p.no_progress_secs(100, at(1840)), 0);
    }

    #[::core::prelude::v1::test]
    fn any_applied_block_restarts_the_clock() {
        let t0 = Instant::now();
        let mut p = Progress::new();
        run(&mut p, t0, 0, 1700, 100, 200, 2);
        run(&mut p, t0, 1710, 1710, 101, 200, 2);
        assert_eq!(p.no_progress_secs(101, t0 + Duration::from_secs(1710)), 0);
        // A block applied since the last sample counts at once.
        assert_eq!(p.no_progress_secs(102, t0 + Duration::from_secs(1715)), 0);
    }

    #[::core::prelude::v1::test]
    fn a_sleep_gap_restarts_the_clock() {
        let t0 = Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        let mut p = Progress::new();
        run(&mut p, t0, 0, 600, 100, 200, 2);
        // Eight hours asleep: read before the first sample after the resume, then after it.
        assert_eq!(p.no_progress_secs(100, at(600 + 28_800)), 0);
        p.sample(100, 200, 2, at(600 + 28_800));
        assert_eq!(p.no_progress_secs(100, at(600 + 28_805)), 5);
    }

    #[::core::prelude::v1::test]
    fn a_refusal_counts_only_for_the_next_block() {
        let mut p = Progress::new();
        p.refused = Some((101, ImportRefusal::LocalFailure));
        assert_eq!(p.refusal_at(100), Some(ImportRefusal::LocalFailure));
        assert_eq!(p.refusal_at(101), None, "the block was applied after all");
        assert_eq!(
            p.refusal_at(50),
            None,
            "a block far ahead is not the one needed"
        );
    }

    #[::core::prelude::v1::test]
    fn only_typed_fields_leave_the_launcher_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("recovery.json");
        assert_eq!(read_auto_restart(&path), None);
        std::fs::write(
            &path,
            r#"{"restarts":[1],"last_restart_unix":1750000000,"last_reason":"stuck",
                "last_height":66203,"gave_up":true,"hold":"x","operator_token":"nope"}"#,
        )
        .expect("write");
        let read = read_auto_restart(&path).expect("parses");
        assert_eq!(
            serde_json::to_value(&read).expect("json"),
            serde_json::json!({"last_restart_unix": 1_750_000_000_i64, "last_reason": "stuck",
                "last_height": 66_203, "gave_up": true})
        );
        for bad in [r#"{"last_reason":"<b>free text</b>"}"#, "not json", ""] {
            std::fs::write(&path, bad).expect("write");
            assert_eq!(read_auto_restart(&path), None, "{bad:?}");
        }
        let padding = " ".repeat(MAX_AUTO_RESTART_FILE_BYTES as usize);
        std::fs::write(&path, format!("{{}}{padding}")).expect("write");
        assert_eq!(read_auto_restart(&path), None, "oversized");
    }
}
