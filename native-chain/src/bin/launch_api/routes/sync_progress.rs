//! How long this node has been behind, connected and not advancing.
//!
//! `/node/sync/status` reports heights and the downloader's state, but neither
//! says how long the applied height has stood still, or that this node keeps
//! refusing the next block. This module keeps both facts for the status page
//! and for [`SyncRecovery`], which restarts the block download of a stuck node
//! and must never touch one that stands still on purpose.
//!
//! Node-local operator telemetry: nothing here is read by block validation,
//! state apply, the wire protocol or storage.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// How often `main` samples the node.
pub const SAMPLE_INTERVAL: Duration = Duration::from_secs(10);
/// A longer gap between samples means the PC slept (or the process was
/// suspended): that time proves nothing, so the clock starts again.
const MAX_SAMPLE_GAP: Duration = Duration::from_secs(60);
/// The Windows launcher's per-user folder. Unset on every other node.
const LAUNCHER_DIR_ENV: &str = "WRFCOIN_LAUNCHER_STATE_DIR";
const MAX_LAUNCHER_FILE_BYTES: u64 = 16 * 1024;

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
    /// What [`SyncRecovery`] last did, for the status route.
    resets: Option<SyncReset>,
}

impl Progress {
    const fn new() -> Self {
        Self {
            clock: None,
            refused: None,
            resets: None,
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

/// Why the node stands still on purpose. Nothing may restart it then.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Hold {
    ValidationHalt,
    MissingGenesisParent,
    StateDivergence,
    RefusesNextBlock,
}

/// The current hold, from the downloader's state, the divergence latch and the
/// last refused block.
pub fn hold(height: u64, sync_state: &str, state_diverged: bool) -> Option<Hold> {
    match sync_state {
        "validation_halted" => Some(Hold::ValidationHalt),
        "stalled" => Some(Hold::MissingGenesisParent),
        _ if state_diverged => Some(Hold::StateDivergence),
        _ => lock().refusal_at(height).map(|_| Hold::RefusesNextBlock),
    }
}

/// Behind and connected without a block for this long: stuck. A slow laptop
/// needs 8-12 s per block, and the downloader's longest retry cycle is 120 s.
const STUCK_SECS: u64 = 1800;
/// The least time since the previous reset before the 1st, 2nd and 3rd in a
/// window. A further need within the window ends the attempts.
const RESET_BACKOFF_SECS: [i64; 3] = [0, 1800, 7200];
const RESET_WINDOW_SECS: i64 = 86_400;

/// `sync-recovery.json`: the resets so far, and the hold for the launcher,
/// which reads it if the node crashes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct ResetHistory {
    resets: Vec<i64>,
    last_height: Option<u64>,
    gave_up: bool,
    hold: Option<Hold>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResetDecision {
    /// Not stuck.
    None,
    /// Not advancing on purpose: left alone.
    Held(Hold),
    /// Restart the download now; this is the n-th in 24 hours.
    Reset(usize),
    /// Stuck, and the next reset is not due yet.
    Wait,
    /// Stuck, and the limit is reached until the user starts the node.
    GaveUp,
    /// Stuck, but the history cannot be read or written, so no limit holds.
    NoHistory,
}

/// Decides when a stuck node restarts its own block download.
#[derive(Debug)]
pub struct SyncRecovery {
    path: Option<PathBuf>,
    /// `None`: the file exists but cannot be read.
    history: Option<ResetHistory>,
}

impl SyncRecovery {
    /// Without a launcher directory the history lives as long as the process.
    pub fn from_env() -> Self {
        Self::load(launcher_file("sync-recovery.json"))
    }

    fn load(path: Option<PathBuf>) -> Self {
        let history = match &path {
            Some(path) if path.exists() => read_small_json(path),
            _ => Some(ResetHistory::default()),
        };
        Self { path, history }
    }

    /// One check. A reset is on disk before it is returned, so it counts even
    /// if the node dies during it.
    pub fn check(
        &mut self,
        height: u64,
        no_progress_secs: u64,
        hold: Option<Hold>,
        now: i64,
    ) -> ResetDecision {
        let stuck = no_progress_secs >= STUCK_SECS;
        let Some(history) = &self.history else {
            return match hold {
                _ if !stuck => ResetDecision::None,
                Some(hold) => ResetDecision::Held(hold),
                None => ResetDecision::NoHistory,
            };
        };
        let mut next = ResetHistory {
            hold,
            ..history.clone()
        };
        let decision = if !stuck {
            ResetDecision::None
        } else if let Some(hold) = hold {
            ResetDecision::Held(hold)
        } else if next.gave_up {
            ResetDecision::GaveUp
        } else {
            // A time in the future (the clock was set back) still counts as recent.
            next.resets
                .retain(|at| now.saturating_sub(*at) < RESET_WINDOW_SECS);
            match RESET_BACKOFF_SECS.get(next.resets.len()) {
                None => {
                    next.gave_up = true;
                    ResetDecision::GaveUp
                },
                Some(wait)
                    if next
                        .resets
                        .iter()
                        .max()
                        .is_some_and(|last| now.saturating_sub(*last) < *wait) =>
                {
                    ResetDecision::Wait
                },
                Some(_) => {
                    next.resets.push(now);
                    next.last_height = Some(height);
                    ResetDecision::Reset(next.resets.len())
                },
            }
        };
        if Some(&next) != self.history.as_ref() {
            if let Err(error) = self.save(&next) {
                log::warn!("sync recovery history could not be written: {error}");
                if matches!(decision, ResetDecision::Reset(_)) {
                    return ResetDecision::NoHistory;
                }
            } else {
                self.history = Some(next);
            }
        }
        lock().resets = self.history.as_ref().map(|history| SyncReset {
            last_reset_unix: history.resets.last().copied(),
            last_height: history.last_height,
            gave_up: history.gave_up,
        });
        decision
    }

    fn save(&self, history: &ResetHistory) -> std::io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let aside = path.with_extension("json.tmp");
        std::fs::write(&aside, serde_json::to_vec(history)?)?;
        std::fs::rename(&aside, path)
    }
}

/// The last download restarts, as the status page shows them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyncReset {
    pub last_reset_unix: Option<i64>,
    pub last_height: Option<u64>,
    pub gave_up: bool,
}

/// The Windows launcher's last start after a crash.
///
/// Only these typed fields leave the file, so whatever else it holds (or
/// becomes) is never served.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoRestart {
    #[serde(default)]
    pub last_restart_unix: Option<i64>,
    /// The limit was reached; it waits for the user to start the node.
    #[serde(default)]
    pub gave_up: bool,
}

/// The Windows background check: what the user switched on, and its last run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackgroundCheck {
    #[serde(default)]
    pub recovery: bool,
    #[serde(default)]
    pub attester: bool,
    #[serde(default)]
    pub last_check_unix: Option<i64>,
}

fn launcher_file(name: &str) -> Option<PathBuf> {
    // determinism-ok: operator config for local recovery and the status page, never a consensus input.
    std::env::var_os(LAUNCHER_DIR_ENV).map(|dir| PathBuf::from(dir).join(name))
}

fn read_small_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_LAUNCHER_FILE_BYTES {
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
    pub sync_reset: Option<SyncReset>,
    pub auto_restart: Option<AutoRestart>,
    pub background_check: Option<BackgroundCheck>,
}

pub fn no_progress_secs(height: u64) -> u64 {
    // determinism-ok: monotonic clock for operator telemetry; never a consensus input.
    lock().no_progress_secs(height, Instant::now())
}

pub fn report(height: u64) -> ProgressReport {
    let auto_restart = launcher_file("recovery.json").and_then(|path| read_small_json(&path));
    let background_check = launcher_file("background.json").and_then(|path| read_small_json(&path));
    let no_progress_secs = no_progress_secs(height);
    let progress = lock();
    ProgressReport {
        no_progress_secs,
        import_refused: progress.refusal_at(height),
        sync_reset: progress.resets.clone(),
        auto_restart,
        background_check,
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
    fn only_typed_fields_leave_the_launcher_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("recovery.json");
        let read = |text: String| {
            std::fs::write(&path, text).expect("write");
            read_small_json::<AutoRestart>(&path).map(|r| serde_json::to_value(r).expect("json"))
        };
        assert_eq!(
            read(
                r#"{"restarts":[1],"last_restart_unix":1750000000,"gave_up":true,"token":"nope"}"#
                    .into()
            ),
            Some(serde_json::json!({"last_restart_unix": 1_750_000_000_i64, "gave_up": true}))
        );
        for bad in [r#"{"last_restart_unix":"<b>text</b>"}"#, "not json", ""] {
            assert_eq!(read(bad.into()), None, "{bad:?}");
        }
        let padding = " ".repeat(MAX_LAUNCHER_FILE_BYTES as usize);
        assert_eq!(read(format!("{{}}{padding}")), None, "oversized");
    }

    const T0: i64 = 1_800_000_000;

    #[::core::prelude::v1::test]
    fn a_stuck_node_resets_three_times_with_backoff_then_stops() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = Some(dir.path().join("sync-recovery.json"));
        // Loaded afresh each time: a node restart does not reset the limit.
        let check = |now| SyncRecovery::load(path.clone()).check(66_203, STUCK_SECS, None, now);
        assert_eq!(check(T0), ResetDecision::Reset(1));
        assert_eq!(check(T0 + 1799), ResetDecision::Wait);
        assert_eq!(check(T0 + 1800), ResetDecision::Reset(2));
        assert_eq!(check(T0 + 8999), ResetDecision::Wait);
        assert_eq!(check(T0 + 9000), ResetDecision::Reset(3));
        assert_eq!(check(T0 + 40_000), ResetDecision::GaveUp);
        assert_eq!(
            check(T0 + 900_000),
            ResetDecision::GaveUp,
            "only the user's start ends it"
        );
        std::fs::remove_file(path.as_ref().expect("path")).expect("the launcher removes it");
        assert_eq!(check(T0 + 900_010), ResetDecision::Reset(1));
        // Resets older than a day no longer count.
        assert_eq!(
            check(T0 + 900_010 + RESET_WINDOW_SECS),
            ResetDecision::Reset(1)
        );
    }

    #[::core::prelude::v1::test]
    fn a_slow_or_deliberately_halted_node_is_never_reset() {
        let mut recovery = SyncRecovery::load(None);
        assert_eq!(
            recovery.check(5, STUCK_SECS - 1, None, T0),
            ResetDecision::None
        );
        for hold in [
            Hold::ValidationHalt,
            Hold::MissingGenesisParent,
            Hold::StateDivergence,
            Hold::RefusesNextBlock,
        ] {
            assert_eq!(
                recovery.check(5, 86_400, Some(hold), T0),
                ResetDecision::Held(hold)
            );
        }
        assert_eq!(
            recovery.check(5, STUCK_SECS, None, T0),
            ResetDecision::Reset(1)
        );
    }

    #[::core::prelude::v1::test]
    fn each_deliberate_halt_is_a_hold() {
        let height = 9_000_000; // no other test refuses a block here
        assert_eq!(
            hold(height, "validation_halted", false),
            Some(Hold::ValidationHalt)
        );
        assert_eq!(
            hold(height, "stalled", false),
            Some(Hold::MissingGenesisParent)
        );
        assert_eq!(
            hold(height, "downloading", true),
            Some(Hold::StateDivergence)
        );
        assert_eq!(hold(height, "downloading", false), None);
    }

    #[::core::prelude::v1::test]
    fn the_hold_is_on_disk_for_the_launcher() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("sync-recovery.json");
        let mut recovery = SyncRecovery::load(Some(path.clone()));
        let _ = recovery.check(5, 0, Some(Hold::ValidationHalt), T0);
        assert!(
            std::fs::read_to_string(&path)
                .expect("file")
                .contains(r#""hold":"validation_halt""#)
        );
        let _ = recovery.check(6, 0, None, T0);
        assert!(
            std::fs::read_to_string(&path)
                .expect("file")
                .contains(r#""hold":null"#)
        );
    }

    #[::core::prelude::v1::test]
    fn without_a_usable_history_nothing_is_reset() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("sync-recovery.json");
        std::fs::write(&path, "not json").expect("write");
        let mut unreadable = SyncRecovery::load(Some(path));
        assert_eq!(
            unreadable.check(5, STUCK_SECS, None, T0),
            ResetDecision::NoHistory
        );
        let mut unwritable = SyncRecovery::load(Some(dir.path().join("missing").join("x.json")));
        assert_eq!(
            unwritable.check(5, STUCK_SECS, None, T0),
            ResetDecision::NoHistory
        );
    }
}
