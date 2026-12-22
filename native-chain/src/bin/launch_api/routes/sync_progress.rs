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

/// Record that this node refused the block at `block_height`.
pub fn note_import_refused(block_height: u64, why: ImportRefusal) {
    lock().refused = Some((block_height, why));
}

/// Why the node stands still on purpose. Nothing may restart it then.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Hold {
    ValidationHalt,
    MissingGenesisParent,
    StateDivergence,
    RefusesNextBlock,
}

/// The current hold, from the downloader's state, the divergence latch and the
/// refusal of the next block, if any.
fn hold(sync_state: &str, state_diverged: bool, refusal: Option<ImportRefusal>) -> Option<Hold> {
    match sync_state {
        "validation_halted" => Some(Hold::ValidationHalt),
        "stalled" => Some(Hold::MissingGenesisParent),
        _ if state_diverged => Some(Hold::StateDivergence),
        _ => refusal.map(|_| Hold::RefusesNextBlock),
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
enum ResetDecision {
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
struct SyncRecovery {
    path: Option<PathBuf>,
    /// `None`: the file exists but cannot be read.
    history: Option<ResetHistory>,
}

impl SyncRecovery {
    /// Without a launcher directory the history lives as long as the process.
    fn from_env() -> Self {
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
    fn check(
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
        decision
    }

    fn view(&self) -> Option<SyncReset> {
        self.history.as_ref().map(|history| SyncReset {
            last_reset_unix: history.resets.last().copied(),
            last_height: history.last_height,
            gave_up: history.gave_up,
        })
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

/// What one look at the node sees.
#[derive(Debug, Clone, Copy)]
pub struct NodeView<'a> {
    pub height: u64,
    pub target: u64,
    pub peers: usize,
    pub sync_state: &'a str,
    pub state_diverged: bool,
}

/// When it looked: the monotonic clock measures, the Unix time is kept on disk.
#[derive(Debug, Clone, Copy)]
pub struct Clocks {
    pub monotonic: Instant,
    pub unix: i64,
}

impl Clocks {
    pub fn now() -> Self {
        Self {
            // determinism-ok: clocks for operator telemetry and the local reset limit; never a consensus input.
            monotonic: Instant::now(),
            // determinism-ok: as above.
            unix: chrono::Utc::now().timestamp(),
        }
    }
}

/// Looks at the node every [`SAMPLE_INTERVAL`]: keeps the clock the status route
/// reads and, on a node that only follows the chain, restarts a stuck download.
pub struct SyncWatch {
    progress: &'static Mutex<Progress>,
    /// `None` on a producing node, whose download is never restarted.
    recovery: Option<SyncRecovery>,
    last_decision: ResetDecision,
}

impl SyncWatch {
    pub fn new(sync_only: bool) -> Self {
        Self::with(&PROGRESS, sync_only.then(SyncRecovery::from_env))
    }

    fn with(progress: &'static Mutex<Progress>, recovery: Option<SyncRecovery>) -> Self {
        Self {
            progress,
            recovery,
            last_decision: ResetDecision::None,
        }
    }

    #[cfg(test)]
    pub fn restarts_download(&self) -> bool {
        self.recovery.is_some()
    }

    /// A watch with a clock and a history of its own.
    #[cfg(test)]
    fn isolated(sync_only: bool) -> Self {
        let progress = Box::leak(Box::new(Mutex::new(Progress::new())));
        Self::with(progress, sync_only.then(|| SyncRecovery::load(None)))
    }

    /// One look. Calls `restart` exactly when the download is to be restarted;
    /// each change of decision is one log line.
    pub fn step(&mut self, node: NodeView<'_>, clocks: Clocks, restart: impl FnOnce()) {
        let NodeView {
            height,
            target,
            peers,
            ..
        } = node;
        let mut progress = self
            .progress
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        progress.sample(height, target, peers, clocks.monotonic);
        let Some(recovery) = &mut self.recovery else {
            return;
        };
        let still = progress.no_progress_secs(height, clocks.monotonic);
        let hold = hold(
            node.sync_state,
            node.state_diverged,
            progress.refusal_at(height),
        );
        let decision = recovery.check(height, still, hold, clocks.unix);
        progress.resets = recovery.view();
        if matches!(decision, ResetDecision::Reset(_)) {
            // Each restart gets its own 30 minutes to work, the last one too.
            progress.clock = None;
        }
        drop(progress);
        if decision == self.last_decision {
            return;
        }
        self.last_decision = decision;
        match decision {
            ResetDecision::None => {},
            ResetDecision::Held(why) => log::warn!(
                "[sync-recovery] no block applied for {still} s at height {height}; left alone: {why:?}"
            ),
            ResetDecision::Reset(n) => {
                log::warn!(
                    "[sync-recovery] no block applied for {still} s at height {height} with {peers} \
                     peer(s) and target {target}: restarting the download ({n} of 3 in 24 hours)"
                );
                restart();
            },
            ResetDecision::Wait => log::warn!(
                "[sync-recovery] still stuck at height {height}; the next download restart is not due yet"
            ),
            ResetDecision::GaveUp => log::error!(
                "[sync-recovery] stuck at height {height}; 3 download restarts in 24 hours did not \
                 help, so there will be no more until the node is started by hand"
            ),
            ResetDecision::NoHistory => log::error!(
                "[sync-recovery] stuck at height {height}; not restarting the download, because \
                 its history cannot be read or written"
            ),
        }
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

pub fn launcher_file(name: &str) -> Option<PathBuf> {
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

pub fn report(height: u64) -> ProgressReport {
    let auto_restart = launcher_file("recovery.json").and_then(|path| read_small_json(&path));
    let background_check = launcher_file("background.json").and_then(|path| read_small_json(&path));
    let progress = lock();
    // determinism-ok: monotonic clock for operator telemetry; never a consensus input.
    let no_progress_secs = progress.no_progress_secs(height, Instant::now());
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
        assert_eq!(recovery.check(5, 1799, None, T0), ResetDecision::None);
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
        assert_eq!(recovery.check(5, 1800, None, T0), ResetDecision::Reset(1));
    }

    #[::core::prelude::v1::test]
    fn each_deliberate_halt_is_a_hold() {
        let refused = Some(ImportRefusal::LocalFailure);
        assert_eq!(
            hold("validation_halted", false, None),
            Some(Hold::ValidationHalt)
        );
        assert_eq!(
            hold("stalled", false, None),
            Some(Hold::MissingGenesisParent)
        );
        assert_eq!(hold("downloading", true, None), Some(Hold::StateDivergence));
        assert_eq!(
            hold("downloading", false, refused),
            Some(Hold::RefusesNextBlock)
        );
        assert_eq!(hold("downloading", false, None), None);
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

    const BEHIND: NodeView<'static> = NodeView {
        height: 66_203,
        target: 66_900,
        peers: 3,
        sync_state: "downloading",
        state_diverged: false,
    };

    /// Looks every 10 s for `secs`, `view` saying what each look sees, and
    /// returns the seconds at which the download was restarted.
    fn restarts<'a>(
        watch: &mut SyncWatch,
        t0: Instant,
        from: i64,
        secs: i64,
        view: impl Fn(i64) -> NodeView<'a>,
    ) -> Vec<i64> {
        let mut fired = Vec::new();
        for at in (from..from + secs).step_by(10) {
            let clocks = Clocks {
                monotonic: t0 + Duration::from_secs(at.unsigned_abs()),
                unix: T0 + at,
            };
            watch.step(view(at), clocks, || fired.push(at));
        }
        fired
    }

    #[::core::prelude::v1::test]
    fn the_download_is_restarted_once_at_thirty_minutes() {
        let mut watch = SyncWatch::isolated(true);
        // Nothing more until the second is due, 30 minutes later.
        assert_eq!(
            restarts(&mut watch, Instant::now(), 0, 3590, |_| BEHIND),
            [1800]
        );
    }

    #[::core::prelude::v1::test]
    fn at_most_three_restarts_in_a_day_each_after_its_backoff() {
        let mut watch = SyncWatch::isolated(true);
        let fired = restarts(&mut watch, Instant::now(), 0, 86_400, |_| BEHIND);
        assert_eq!(fired.len(), 3, "{fired:?}");
        assert!(fired[1] - fired[0] >= 1800, "{fired:?}");
        assert!(fired[2] - fired[1] >= 7200, "{fired:?}");
        assert!(
            fired[2] <= 11_000,
            "each comes as soon as it is due: {fired:?}"
        );
    }

    #[::core::prelude::v1::test]
    fn an_advancing_node_is_never_restarted() {
        let mut watch = SyncWatch::isolated(true);
        // One block every 29 minutes: very slow, and not stuck.
        let slow = |at: i64| NodeView {
            height: 66_203 + at.unsigned_abs() / 1740,
            ..BEHIND
        };
        assert!(restarts(&mut watch, Instant::now(), 0, 86_400, slow).is_empty());
    }

    #[::core::prelude::v1::test]
    fn a_producer_or_a_halted_node_is_never_restarted() {
        let mut producer = SyncWatch::isolated(false);
        assert!(restarts(&mut producer, Instant::now(), 0, 86_400, |_| BEHIND).is_empty());
        for view in [
            NodeView {
                sync_state: "validation_halted",
                ..BEHIND
            },
            NodeView {
                sync_state: "stalled",
                ..BEHIND
            },
            NodeView {
                state_diverged: true,
                ..BEHIND
            },
        ] {
            let mut watch = SyncWatch::isolated(true);
            assert!(
                restarts(&mut watch, Instant::now(), 0, 86_400, |_| view).is_empty(),
                "{view:?}"
            );
        }
        let mut refusing = SyncWatch::isolated(true);
        refusing.progress.lock().expect("lock").refused =
            Some((BEHIND.height + 1, ImportRefusal::Validation));
        assert!(restarts(&mut refusing, Instant::now(), 0, 86_400, |_| BEHIND).is_empty());
    }

    /// The seconds right after the third restart: it must get its 30 minutes
    /// before the node gives up, and must not give up if it worked.
    #[::core::prelude::v1::test]
    fn the_last_restart_gets_its_full_time() {
        for works in [true, false] {
            let t0 = Instant::now();
            let mut watch = SyncWatch::isolated(true);
            let gave_up = |watch: &SyncWatch| {
                watch
                    .recovery
                    .as_ref()
                    .and_then(SyncRecovery::view)
                    .expect("history")
                    .gave_up
            };
            let third = *restarts(&mut watch, t0, 0, 10_820, |_| BEHIND)
                .last()
                .expect("third");
            assert_eq!(third, 10_810);
            restarts(&mut watch, t0, 10_820, 1790, |_| BEHIND);
            assert!(
                !gave_up(&watch),
                "gave up before the third restart had its time"
            );
            let after = |_| NodeView {
                height: BEHIND.height + u64::from(works),
                ..BEHIND
            };
            restarts(&mut watch, t0, 12_610, 60, after);
            assert_eq!(gave_up(&watch), !works);
        }
    }
}
