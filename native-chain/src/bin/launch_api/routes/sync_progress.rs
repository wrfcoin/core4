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
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

/// How often `main` samples the node.
pub const SAMPLE_INTERVAL: Duration = Duration::from_secs(10);
/// The sampler never waits for the chain, so a longer gap between samples means
/// the PC slept or suspended the process: the clock starts again. (On Windows
/// the monotonic clock runs on during sleep, so the gap is what shows it.)
const MAX_SAMPLE_GAP: Duration = Duration::from_secs(60);
/// Elsewhere the monotonic clock stops during sleep and the wall clock does not.
const MAX_CLOCK_DISAGREEMENT: Duration = Duration::from_secs(60);
/// A slow PC can drop every peer for moments while it applies a block. That only
/// pauses the clock; longer than this, the node is offline and it starts again.
const MAX_OFFLINE: Duration = Duration::from_secs(300);
/// A full event queue can hold the network loop behind a slow block applier.
/// Only sustained silence at an unchanged readable tip warrants intervention.
const PUBLISHER_GRACE: Duration = Duration::from_secs(180);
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

/// One look at the node. `height` is `None` while a block is being applied (the
/// chain is locked): no news, but proof that the PC is awake.
#[derive(Debug, Clone, Copy)]
struct Sample {
    height: Option<u64>,
    target: u64,
    peers: usize,
}

#[derive(Debug, Clone, Copy)]
struct Clock {
    height: u64,
    /// Time spent connected and behind at `height`, and only that.
    counted: Duration,
    /// Since when there has been no peer; `None` while connected.
    offline_since: Option<Instant>,
    last_sample: Instant,
    last_wall: SystemTime,
}

#[derive(Debug, Default)]
struct Progress {
    /// Running only while the node is behind.
    clock: Option<Clock>,
    /// The last block this node refused: its height and why.
    refused: Option<(u64, ImportRefusal)>,
    /// What [`SyncRecovery`] last did, for the status route.
    resets: Option<SyncReset>,
    publisher: PublisherClock,
    peer_ahead: bool,
}

impl Progress {
    const fn new() -> Self {
        Self {
            clock: None,
            refused: None,
            resets: None,
            publisher: PublisherClock::new(),
            peer_ahead: false,
        }
    }

    fn sample(&mut self, sample: Sample, now: Instant, wall: SystemTime) {
        let online = sample.peers > 0;
        let height = sample.height.or(self.clock.map(|clock| clock.height));
        let Some(height) = height.filter(|height| sample.target > *height) else {
            self.clock = None;
            return;
        };
        if let Some(clock) = &mut self.clock {
            let elapsed = now.saturating_duration_since(clock.last_sample);
            // A wall clock set back reads as no time passed; only a jump ahead
            // of the monotonic clock looks like sleep.
            let wall_elapsed = wall.duration_since(clock.last_wall).unwrap_or(elapsed);
            let slept = elapsed > MAX_SAMPLE_GAP
                || wall_elapsed.saturating_sub(elapsed) > MAX_CLOCK_DISAGREEMENT;
            let was_online = clock.offline_since.is_none();
            if !online && was_online {
                clock.offline_since = Some(now);
            }
            let offline = clock
                .offline_since
                .is_some_and(|since| now.saturating_duration_since(since) > MAX_OFFLINE);
            if clock.height == height && !slept && !offline {
                if online && was_online {
                    clock.counted += elapsed;
                }
                if online {
                    clock.offline_since = None;
                }
                clock.last_sample = now;
                clock.last_wall = wall;
                return;
            }
        }
        // Without a peer there is nothing to count yet.
        self.clock = online.then_some(Clock {
            height,
            counted: Duration::ZERO,
            offline_since: None,
            last_sample: now,
            last_wall: wall,
        });
    }

    fn no_progress_secs(&self, height: u64, now: Instant) -> u64 {
        match &self.clock {
            // The gap is checked here too: a read right after a resume can come
            // before the next sample.
            Some(clock)
                if clock.height == height
                    && now.saturating_duration_since(clock.last_sample) <= MAX_SAMPLE_GAP =>
            {
                clock.counted.as_secs()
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
const DELIVERY_RETRY: Duration = Duration::from_secs(60);
const REPLY_WARNING: Duration = Duration::from_secs(120);
const MAX_REFUSALS: u8 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Delivery {
    Unknown,
    Pending,
    Refused,
    Applied,
}

/// `sync-recovery.json`: the resets so far, and the hold for the launcher,
/// which reads it if the node crashes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct ResetHistory {
    // Persist before sending. An interrupted process cannot know whether
    // the receiver acted. Keep that reservation separate from confirmed resets.
    #[serde(default)]
    pending: Option<(i64, u64)>,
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
    reply: Option<(oneshot::Receiver<bool>, Instant)>,
    slow_reply: bool,
    refusals: Option<(u64, u8)>,
    retry_at: Option<Instant>,
    dirty: bool,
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
        Self {
            path,
            history,
            reply: None,
            slow_reply: false,
            refusals: None,
            retry_at: None,
            dirty: false,
        }
    }

    fn manual_restart(&self) -> bool {
        self.slow_reply || self.refusals.is_some_and(|(_, count)| count >= MAX_REFUSALS)
    }

    /// Poll without blocking the sampler. Only the downloader can confirm a
    /// restart. Dropping an unsent command also drops its reply sender.
    fn poll(&mut self, now: i64, instant: Instant) -> bool {
        let Some((reply, sent)) = &mut self.reply else { return false };
        let applied = match reply.try_recv() {
            Ok(applied) => applied,
            Err(oneshot::error::TryRecvError::Empty) => {
                // Keep the receiver alive. A late confirmation must still
                // count, and a timeout does not authorize a duplicate.
                self.slow_reply = instant.saturating_duration_since(*sent) >= REPLY_WARNING;
                return false;
            },
            Err(oneshot::error::TryRecvError::Closed) => false,
        };
        self.reply = None;
        self.slow_reply = false;
        self.finish(applied, now, instant);
        applied
    }

    fn finish(&mut self, applied: bool, now: i64, instant: Instant) {
        let Some(history) = &mut self.history else { return };
        let Some((_, height)) = history.pending.take() else { return };
        if applied {
            self.refusals = None;
            history.resets.push(now);
            history.last_height = Some(height);
            self.retry_at = None;
            log::info!("[sync-recovery] downloader confirmed restart at height {height}");
        } else {
            let count = self.refusals
                .filter(|(previous, _)| *previous == height)
                .map_or(1, |(_, count)| count.saturating_add(1));
            self.refusals = Some((height, count));
            if count >= MAX_REFUSALS {
                self.retry_at = None;
                log::warn!("[sync-recovery] repeated refusal at height {height}; stop the node and start it again");
            } else {
                self.retry_at = Some(instant + DELIVERY_RETRY);
                log::warn!("[sync-recovery] restart not applied at height {height}; retry in 60 s if still eligible");
            }
        }
        // If this write fails the disk still contains the reservation. Retry
        // persisting the decision before permitting another request.
        self.dirty = true;
        self.flush();
    }

    fn flush(&mut self) {
        if self.dirty {
            if let Some(history) = &self.history {
                match self.save(history) {
                    Ok(()) => self.dirty = false,
                    Err(error) => log::warn!("sync restart outcome could not be saved: {error}"),
                }
            }
        }
    }

    /// A reservation must reach disk before any command can be sent.
    fn check(
        &mut self,
        height: u64,
        no_progress_secs: u64,
        hold: Option<Hold>,
        now: i64,
    ) -> ResetDecision {
        if self.refusals.is_some_and(|(previous, _)| previous != height) {
            self.refusals = None;
            self.retry_at = None;
        }
        self.flush();
        let stuck = no_progress_secs >= STUCK_SECS;
        if self.dirty {
            return if stuck { ResetDecision::NoHistory } else { ResetDecision::None };
        }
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
        // A reservation inherited from a previous process has no live
        // acknowledgement. Expire the hold even on a healthy node.
        if self.reply.is_none()
            && next.pending.is_some_and(|(at, _)| now.saturating_sub(at) >= RESET_WINDOW_SECS)
        {
            next.pending = None;
        }
        let decision = if !stuck {
            ResetDecision::None
        } else if let Some(hold) = hold {
            ResetDecision::Held(hold)
        } else if next.pending.is_some() || self.retry_at.is_some() || self.manual_restart() {
            // Never duplicate a queued request. A pending reservation surviving
            // a crash waits out its safety window or an explicit manual start.
            ResetDecision::Wait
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
                    next.pending = Some((now, height));
                    ResetDecision::Reset(next.resets.len() + 1)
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
            manual_restart: self.manual_restart(),
            delivery: if self.reply.is_some() {
                Some(Delivery::Pending)
            } else if history.pending.is_some() {
                Some(Delivery::Unknown)
            } else if self.refusals.is_some() {
                Some(Delivery::Refused)
            } else {
                history.resets.last().map(|_| Delivery::Applied)
            },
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
    /// Highest recent direct advertisement from a connected non-banned peer.
    pub recent_peer_height: Option<u64>,
    /// `None` while a block is being applied: the watch never waits for it.
    pub height: Option<u64>,
    pub target: u64,
    pub peers: usize,
    pub sync_state: &'a str,
    pub state_diverged: bool,
}

/// When it looked: the monotonic clock measures, the wall clock shows sleep and
/// is what the history on disk holds.
#[derive(Debug, Clone, Copy)]
pub struct Clocks {
    pub monotonic: Instant,
    pub wall: SystemTime,
}

impl Clocks {
    pub fn now() -> Self {
        Self {
            // determinism-ok: clocks for operator telemetry and the local reset limit; never a consensus input.
            monotonic: Instant::now(),
            // determinism-ok: as above.
            wall: SystemTime::now(),
        }
    }
}

/// The network loop awaits space in the application queue. During catch-up
/// it can stop publishing status while the application continues to advance.
#[derive(Debug, Default)]
struct PublisherClock {
    height: Option<u64>,
    last_read: Option<Clocks>,
    quiet: Duration,
}

impl PublisherClock {
    const fn new() -> Self {
        Self { height: None, last_read: None, quiet: Duration::ZERO }
    }

    fn sample(&mut self, node: NodeView<'_>, clocks: Clocks) {
        if node.recent_peer_height.is_some() {
            *self = Self::new();
            return;
        }
        let Some(height) = node.height else {
            // Neither edge of a chain write lock proves a lack of progress.
            // Retain previously observed quiet time, excluding the busy gap.
            self.last_read = None;
            return;
        };
        if self.height != Some(height) {
            self.height = Some(height);
            self.quiet = Duration::ZERO;
        } else if let Some(previous) = self.last_read {
            let elapsed = clocks.monotonic.saturating_duration_since(previous.monotonic);
            let wall = clocks.wall.duration_since(previous.wall).unwrap_or(elapsed);
            if elapsed > MAX_SAMPLE_GAP || wall.saturating_sub(elapsed) > MAX_CLOCK_DISAGREEMENT {
                self.quiet = Duration::ZERO;
            } else {
                self.quiet += elapsed;
            }
        }
        self.last_read = Some(clocks);
    }

    fn stalled_at(&self, height: u64) -> bool {
        // The API can observe a new tip before the next scheduled sample.
        self.height == Some(height) && self.last_read.is_some() && self.quiet >= PUBLISHER_GRACE
    }
}

/// Looks at the node every [`SAMPLE_INTERVAL`]: keeps the clock the status route
/// reads and, on a node that only follows the chain, restarts a stuck download.
pub struct SyncWatch {
    progress: &'static Mutex<Progress>,
    /// `None` on a producing node, whose download is never restarted.
    recovery: Option<SyncRecovery>,
    last_decision: ResetDecision,
    /// The restart allowance requires stronger evidence than the dashboard.
    eligible: Progress,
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
            eligible: Progress::new(),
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
    pub fn step(&mut self, node: NodeView<'_>, clocks: Clocks, restart: impl FnOnce(oneshot::Sender<bool>)) {
        let NodeView { target, peers, .. } = node;
        let mut progress = self
            .progress
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Preserve the observed stall when the task stops updating its
        // peer list. Only count verified ahead time toward disconnection.
        let applied = node.height.or_else(|| progress.clock.map(|clock| clock.height));
        progress.peer_ahead = peers > 0 && node.recent_peer_height.zip(applied)
            .is_some_and(|(peer, local)| peer > local);
        progress.publisher.sample(node, clocks);
        let look = Sample { height: node.height, target, peers };
        let eligible_peers = if progress.peer_ahead { peers } else { 0 };
        let unix = clocks.wall.duration_since(SystemTime::UNIX_EPOCH);
        let unix = unix.map_or(0, |since| {
            i64::try_from(since.as_secs()).unwrap_or(i64::MAX)
        });
        if let Some(recovery) = &mut self.recovery {
            if recovery.poll(unix, clocks.monotonic) {
                progress.clock = None;
                self.eligible.clock = None;
            }
            if recovery.retry_at.is_some_and(|at| clocks.monotonic >= at) {
                recovery.retry_at = None;
            }
            progress.resets = recovery.view();
        }
        progress.sample(look, clocks.monotonic, clocks.wall);
        self.eligible.sample(
            Sample { peers: eligible_peers, ..look },
            clocks.monotonic,
            clocks.wall,
        );
        // While a block is being applied there is nothing to decide.
        let Some(height) = node.height else { return };
        let Some(recovery) = &mut self.recovery else {
            return;
        };
        // Without a peer a restart cannot help and would use up a try: wait for one.
        let still = if eligible_peers == 0 {
            0
        } else {
            self.eligible.no_progress_secs(height, clocks.monotonic)
        };
        let hold = hold(
            node.sync_state,
            node.state_diverged,
            progress.refusal_at(height),
        );
        let decision = recovery.check(height, still, hold, unix);
        let request = if matches!(decision, ResetDecision::Reset(_)) {
            let (reply, receive) = oneshot::channel();
            recovery.reply = Some((receive, clocks.monotonic));
            Some(reply)
        } else {
            None
        };
        progress.resets = recovery.view();
        drop(progress);
        if let (ResetDecision::Reset(n), Some(reply)) = (decision, request) {
            // Sending is deliberately independent of log deduplication.
            self.last_decision = decision;
            log::info!("[sync-recovery] requesting download restart at height {height} ({n} of 3)");
            restart(reply);
            let applied = recovery.poll(unix, clocks.monotonic);
            let mut progress = self.progress.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if applied {
                progress.clock = None;
                self.eligible.clock = None;
            }
            progress.resets = recovery.view();
            return;
        }
        // A short loss of peers is no news either: nothing is logged twice for it.
        if peers == 0 || decision == self.last_decision {
            return;
        }
        self.last_decision = decision;
        match decision {
            ResetDecision::None => {},
            ResetDecision::Held(why) => log::warn!(
                "[sync-recovery] no block applied for {still} s at height {height}; left alone: {why:?}"
            ),
            ResetDecision::Reset(_) => {},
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
    delivery: Option<Delivery>,
    manual_restart: bool,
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
    /// From a file of its own, which each pass writes.
    #[serde(skip_deserializing)]
    pub last_check_unix: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct LastCheck {
    last_check_unix: Option<i64>,
}

fn read_background(choices: &Path, last_check: &Path) -> Option<BackgroundCheck> {
    let mut background: BackgroundCheck = read_small_json(choices)?;
    background.last_check_unix =
        read_small_json::<LastCheck>(last_check).and_then(|check| check.last_check_unix);
    Some(background)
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
    /// A watchdog warning independent of the last published peer count.
    pub publisher_stalled: bool,
    pub peer_ahead: bool,
    /// Set while this node refuses the very block it needs next.
    pub import_refused: Option<ImportRefusal>,
    pub sync_reset: Option<SyncReset>,
    pub auto_restart: Option<AutoRestart>,
    pub background_check: Option<BackgroundCheck>,
}

pub fn report(height: u64) -> ProgressReport {
    let auto_restart = launcher_file("recovery.json").and_then(|path| read_small_json(&path));
    let background_check = launcher_file("background.json")
        .zip(launcher_file("background-check.json"))
        .and_then(|(choices, last_check)| read_background(&choices, &last_check));
    let progress = lock();
    // determinism-ok: monotonic clock for operator telemetry; never a consensus input.
    let no_progress_secs = progress.no_progress_secs(height, Instant::now());
    ProgressReport {
        no_progress_secs,
        publisher_stalled: progress.publisher.stalled_at(height),
        peer_ahead: progress.peer_ahead,
        import_refused: progress.refusal_at(height),
        sync_reset: progress.resets.clone(),
        auto_restart,
        background_check,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A PC sampled every 10 s, with both clocks under the test's control.
    struct Pc {
        progress: Progress,
        now: Instant,
        wall: SystemTime,
    }

    impl Pc {
        fn new() -> Self {
            Self {
                progress: Progress::new(),
                now: Instant::now(),
                wall: SystemTime::now(),
            }
        }

        fn pass(&mut self, monotonic: u64, wall: u64) {
            self.now += Duration::from_secs(monotonic);
            self.wall += Duration::from_secs(wall);
        }

        fn run(&mut self, secs: u64, height: Option<u64>, target: u64, peers: usize) {
            for _ in 0..secs / 10 {
                self.pass(10, 10);
                self.progress.sample(
                    Sample {
                        height,
                        target,
                        peers,
                    },
                    self.now,
                    self.wall,
                );
            }
        }

        fn secs(&self, height: u64) -> u64 {
            self.progress.no_progress_secs(height, self.now)
        }
    }

    #[::core::prelude::v1::test]
    fn counts_while_behind_and_connected() {
        let mut pc = Pc::new();
        pc.run(1810, Some(100), 200, 2);
        assert_eq!(pc.secs(100), 1800);
        // Nothing ahead: at the tip, standing still is normal.
        pc.run(10, Some(100), 100, 2);
        assert_eq!(pc.secs(100), 0);
    }

    #[::core::prelude::v1::test]
    fn any_applied_block_restarts_the_clock() {
        let mut pc = Pc::new();
        pc.run(1700, Some(100), 200, 2);
        pc.run(10, Some(101), 200, 2);
        assert_eq!(pc.secs(101), 0);
        // A block applied since the last sample counts at once.
        assert_eq!(pc.secs(102), 0);
        // And the new height gets a clock of its own.
        pc.run(100, Some(101), 200, 2);
        assert_eq!(pc.secs(101), 100);
    }

    /// A slow laptop loses every peer for 20-40 s in every two minutes.
    #[::core::prelude::v1::test]
    fn flapping_peers_pause_the_clock_and_still_reach_stuck() {
        let mut pc = Pc::new();
        let mut minutes = 0;
        while pc.secs(100) < 1800 {
            let away = [20, 30, 40][minutes / 2 % 3];
            pc.run(120 - away, Some(100), 200, 2);
            let before = pc.secs(100);
            pc.run(away, Some(100), 200, 0);
            assert_eq!(pc.secs(100), before, "time without a peer must not count");
            minutes += 2;
            assert!(
                minutes <= 60,
                "stuck must be reached within an hour, got {}",
                pc.secs(100)
            );
        }
        assert!(minutes >= 30, "only connected time counts");
    }

    #[::core::prelude::v1::test]
    fn an_offline_machine_is_never_stuck() {
        // Offline from the start, and for a day after a while online.
        let mut pc = Pc::new();
        pc.run(86_400, Some(100), 200, 0);
        assert_eq!(pc.secs(100), 0);
        pc.run(1700, Some(100), 200, 2);
        pc.run(300, Some(100), 200, 0);
        assert!(pc.secs(100) > 1600, "five minutes only pause it");
        pc.run(20, Some(100), 200, 0);
        assert_eq!(pc.secs(100), 0, "longer than that starts it again");
        pc.run(86_400, Some(100), 200, 0);
        assert_eq!(pc.secs(100), 0);
        pc.run(110, Some(100), 200, 2);
        assert_eq!(pc.secs(100), 100);
    }

    /// Windows: the monotonic clock runs on during sleep. Elsewhere it stops.
    #[::core::prelude::v1::test]
    fn sleep_restarts_the_clock_on_every_system() {
        for (monotonic, wall) in [(28_800, 28_800), (90, 90), (5, 28_800)] {
            let mut pc = Pc::new();
            pc.run(1700, Some(100), 200, 2);
            pc.pass(monotonic, wall);
            if monotonic > 60 {
                assert_eq!(
                    pc.secs(100),
                    0,
                    "read before the first sample after the resume"
                );
            }
            pc.run(10, Some(100), 200, 2);
            assert_eq!(pc.secs(100), 0, "slept {monotonic}/{wall} s");
        }
        // The user moving the wall clock back an hour is not sleep.
        let mut pc = Pc::new();
        pc.run(1010, Some(100), 200, 2);
        pc.wall -= Duration::from_secs(3600);
        pc.run(10, Some(100), 200, 2);
        assert_eq!(pc.secs(100), 1010);
    }

    /// The chain is locked for minutes while a block is applied: awake, no news.
    #[::core::prelude::v1::test]
    fn a_long_block_neither_looks_like_sleep_nor_hides_progress() {
        let mut pc = Pc::new();
        pc.run(1010, Some(100), 200, 2);
        pc.run(180, None, 200, 2);
        assert_eq!(pc.secs(100), 1180);
        pc.run(10, Some(101), 200, 2);
        assert_eq!(pc.secs(101), 0);
        // Busy before anything is known about the height.
        let mut fresh = Pc::new();
        fresh.run(100, None, 200, 2);
        assert_eq!(fresh.secs(0), 0);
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

    #[::core::prelude::v1::test]
    fn the_last_check_comes_from_its_own_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (choices, check) = (dir.path().join("a.json"), dir.path().join("b.json"));
        assert_eq!(read_background(&choices, &check), None, "nothing chosen yet");
        std::fs::write(&choices, r#"{"recovery":true,"attester":false,"last_check_unix":1}"#)
            .expect("write");
        let read = |last_check_unix| {
            Some(BackgroundCheck { recovery: true, attester: false, last_check_unix })
        };
        assert_eq!(read_background(&choices, &check), read(None));
        std::fs::write(&check, r#"{"last_check_unix":1800000000}"#).expect("write");
        assert_eq!(read_background(&choices, &check), read(Some(T0)));
    }

    const T0: i64 = 1_800_000_000;

    #[::core::prelude::v1::test]
    fn a_stuck_node_resets_three_times_with_backoff_then_stops() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = Some(dir.path().join("sync-recovery.json"));
        // Loaded afresh each time: a node restart does not reset the limit.
        let check = |now| {
            let mut recovery = SyncRecovery::load(path.clone());
            let result = recovery.check(66_203, STUCK_SECS, None, now);
            if matches!(result, ResetDecision::Reset(_)) {
                recovery.finish(true, now, Instant::now());
            }
            result
        };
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

    const HEIGHT: u64 = 66_203;
    const BEHIND: NodeView<'static> = NodeView {
        height: Some(HEIGHT),
        target: 66_900,
        recent_peer_height: Some(66_900),
        peers: 3,
        sync_state: "downloading",
        state_diverged: false,
    };

    fn delivery_tick(watch: &mut SyncWatch, start: Instant, at: u64, send: impl FnOnce(oneshot::Sender<bool>)) {
        let clocks = Clocks {
            monotonic: start + Duration::from_secs(at),
            wall: SystemTime::UNIX_EPOCH + Duration::from_secs(T0 as u64 + at),
        };
        watch.step(BEHIND, clocks, send);
    }

    fn failed_delivery(closed: bool) {
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        if closed {
            rx.close();
        } else {
            tx.try_send(oneshot::channel().0).expect("fill queue");
        }
        let start = Instant::now();
        let mut watch = SyncWatch::isolated(true);
        assert!(restarts(&mut watch, start, 0, 1800, |_| BEHIND).is_empty());
        let mut attempts = 0;
        for at in (1800..2100).step_by(10) {
            delivery_tick(&mut watch, start, at, |reply| {
                attempts += 1;
                let error = tx.try_send(reply).expect_err("delivery must fail");
                assert_eq!(matches!(error, tokio::sync::mpsc::error::TrySendError::Closed(_)), closed);
            });
            let progress = watch.progress.lock().expect("lock");
            let view = progress.resets.as_ref().expect("status");
            assert_eq!(view.delivery, Some(Delivery::Refused));
            assert_eq!(view.last_reset_unix, None);
            assert!(!view.gave_up);
            assert_eq!(view.manual_restart, at >= 1920);
            assert!(progress.clock.expect("still stuck").counted.as_secs() >= STUCK_SECS);
        }
        assert_eq!(attempts, 3, "stop requesting after three refusals");
        assert!(watch.recovery.as_ref().unwrap().history.as_ref().unwrap().resets.is_empty());
        let fired = restarts(&mut watch, start, 2100, 1810, |_| NodeView {
            height: Some(HEIGHT + 1),
            ..BEHIND
        });
        assert_eq!(fired, [3900], "new progress clears the delivery warning");
        let view = watch.recovery.as_ref().unwrap().view().unwrap();
        assert_eq!(view.delivery, Some(Delivery::Applied));
        assert_eq!(view.last_reset_unix, Some(T0 + 3900));
        assert!(!view.manual_restart);
        assert!(watch.progress.lock().unwrap().clock.is_none());
    }

    #[::core::prelude::v1::test]
    fn full_restart_queue_does_not_consume_allowance() {
        failed_delivery(false);
    }

    #[::core::prelude::v1::test]
    fn closed_restart_queue_does_not_consume_allowance() {
        failed_delivery(true);
    }

    #[::core::prelude::v1::test]
    fn unanswered_delivery_requests_manual_restart_without_duplicating() {
        let start = Instant::now();
        let mut watch = SyncWatch::isolated(true);
        assert!(restarts(&mut watch, start, 0, 1800, |_| BEHIND).is_empty());
        let mut ack = None;
        delivery_tick(&mut watch, start, 1800, |reply| ack = Some(reply));
        for at in (1810..=2100).step_by(10) {
            delivery_tick(&mut watch, start, at, |_| panic!("duplicate request"));
            let view = watch.recovery.as_ref().unwrap().view().unwrap();
            assert_eq!(view.delivery, Some(Delivery::Pending));
            assert_eq!(view.manual_restart, at >= 1920);
            assert_eq!(view.last_reset_unix, None);
        }
        ack.unwrap().send(true).unwrap();
        delivery_tick(&mut watch, start, 2110, |_| panic!("duplicate after reply"));
        let view = watch.recovery.as_ref().unwrap().view().unwrap();
        assert!(!view.manual_restart);
        assert_eq!(view.last_reset_unix, Some(T0 + 2110));
    }

    #[::core::prelude::v1::test]
    fn unknown_delivery_expires_without_needing_another_stall() {
        let dir = tempfile::tempdir().unwrap();
        let path = Some(dir.path().join("sync-recovery.json"));
        let mut original = SyncRecovery::load(path.clone());
        assert_eq!(original.check(HEIGHT, STUCK_SECS, None, T0), ResetDecision::Reset(1));
        let mut saved = SyncRecovery::load(path.clone());
        assert_eq!(saved.view().unwrap().delivery, Some(Delivery::Unknown));
        assert_eq!(saved.check(HEIGHT, STUCK_SECS, None, T0 + RESET_WINDOW_SECS - 1), ResetDecision::Wait);
        assert_eq!(saved.check(HEIGHT + 1, 0, None, T0 + RESET_WINDOW_SECS), ResetDecision::None);
        let view = SyncRecovery::load(path).view().unwrap();
        assert_eq!(view.delivery, None);
        assert_eq!(view.last_reset_unix, None);
    }

    #[::core::prelude::v1::test]
    fn pending_restart_is_reserved_until_a_late_refusal_or_acceptance() {
        let dir = tempfile::tempdir().unwrap();
        let path = Some(dir.path().join("sync-recovery.json"));
        let mut watch = SyncWatch::isolated(true);
        watch.recovery = Some(SyncRecovery::load(path.clone()));
        let start = Instant::now();
        assert!(restarts(&mut watch, start, 0, 1800, |_| BEHIND).is_empty());
        let mut ack = None;
        delivery_tick(&mut watch, start, 1800, |reply| {
            let mut saved = SyncRecovery::load(path.clone());
            let view = saved.view().unwrap();
            assert_eq!(view.delivery, Some(Delivery::Unknown));
            assert_eq!(view.last_reset_unix, None);
            assert_eq!(saved.check(HEIGHT, STUCK_SECS, None, T0 + 1800), ResetDecision::Wait);
            ack = Some(reply);
        });
        delivery_tick(&mut watch, start, 1810, |_| panic!("duplicate pending restart"));
        ack.take().unwrap().send(false).unwrap();
        delivery_tick(&mut watch, start, 1820, |_| panic!("no immediate retry"));
        assert_eq!(watch.recovery.as_ref().unwrap().view().unwrap().delivery, Some(Delivery::Refused));
        assert!(SyncRecovery::load(path.clone()).history.unwrap().resets.is_empty());
        assert!(restarts(&mut watch, start, 1830, 50, |_| BEHIND).is_empty());
        delivery_tick(&mut watch, start, 1880, |reply| ack = Some(reply));
        ack.take().unwrap().send(true).unwrap();
        delivery_tick(&mut watch, start, 1890, |_| panic!("duplicate applied restart"));
        let saved = SyncRecovery::load(path);
        assert_eq!(saved.view().unwrap().last_height, Some(HEIGHT));
        assert_eq!(saved.history.unwrap().resets, vec![T0 + 1890]);
    }

    #[::core::prelude::v1::test]
    fn silent_publisher_while_applying_a_backlog_is_not_a_stall() {
        let mut watch = SyncWatch::isolated(true);
        let start = Instant::now();
        // A full handoff queue can stop network ticks for an entire range.
        // Check every sample, including periods between slow block applies.
        for at in (0_i64..=2400).step_by(10) {
            let advancing = |_| NodeView {
                height: Some(HEIGHT + at.unsigned_abs() / 80),
                recent_peer_height: None,
                ..BEHIND
            };
            assert!(restarts(&mut watch, start, at, 10, advancing).is_empty());
            assert!(!watch.progress.lock().unwrap().publisher.stalled_at(HEIGHT + at.unsigned_abs() / 80), "false alarm at {at}");
        }
    }

    #[::core::prelude::v1::test]
    fn silent_publisher_timer_pauses_during_apply_then_resumes_at_same_height() {
        let mut watch = SyncWatch::isolated(true);
        let start = Instant::now();
        let quiet = |_| NodeView { recent_peer_height: None, ..BEHIND };
        let busy = |_| NodeView { height: None, recent_peer_height: None, ..BEHIND };
        // 100 seconds without progress, then five minutes applying a block.
        assert!(restarts(&mut watch, start, 0, 110, quiet).is_empty());
        assert!(restarts(&mut watch, start, 110, 300, busy).is_empty());
        assert!(!watch.progress.lock().unwrap().publisher.stalled_at(HEIGHT));
        // The apply did not advance height. Only the next 80 readable seconds count.
        assert!(restarts(&mut watch, start, 410, 80, quiet).is_empty());
        assert!(!watch.progress.lock().unwrap().publisher.stalled_at(HEIGHT));
        assert!(restarts(&mut watch, start, 490, 10, quiet).is_empty());
        assert!(watch.progress.lock().unwrap().publisher.stalled_at(HEIGHT));
        assert!(!watch.progress.lock().unwrap().publisher.stalled_at(HEIGHT + 1));
        let advanced = |_| NodeView { height: Some(HEIGHT + 1), recent_peer_height: None, ..BEHIND };
        assert!(restarts(&mut watch, start, 500, 10, advanced).is_empty());
        assert!(!watch.progress.lock().unwrap().publisher.stalled_at(HEIGHT + 1));
    }

    #[::core::prelude::v1::test]
    fn publisher_stops_while_behind_and_the_stall_remains_visible() {
        let mut watch = SyncWatch::isolated(true);
        let start = Instant::now();
        assert!(restarts(&mut watch, start, 0, 1200, |_| BEHIND).is_empty());
        let stale = |_| NodeView { recent_peer_height: None, ..BEHIND };
        assert!(restarts(&mut watch, start, 1200, 180, stale).is_empty());
        assert!(!watch.progress.lock().unwrap().publisher.stalled_at(HEIGHT));
        assert!(restarts(&mut watch, start, 1380, 10, stale).is_empty());
        assert!(watch.progress.lock().unwrap().publisher.stalled_at(HEIGHT));
        assert!(restarts(&mut watch, start, 1390, 2210, stale).is_empty());
        let progress = watch.progress.lock().unwrap();
        assert_eq!(progress.no_progress_secs(HEIGHT, start + Duration::from_secs(3590)), 3590);
        assert!(progress.publisher.stalled_at(HEIGHT));
        assert!(!progress.peer_ahead);
        assert!(progress.resets.as_ref().unwrap().last_reset_unix.is_none());
        drop(progress);
        let idle = |_| NodeView { recent_peer_height: Some(0), ..BEHIND };
        assert!(restarts(&mut watch, start, 3600, 60, idle).is_empty());
        assert!(!watch.progress.lock().unwrap().publisher.stalled_at(HEIGHT));
        assert_eq!(restarts(&mut watch, start, 3660, 1810, |_| BEHIND), [5460]);
    }

    #[cfg(feature = "p2p")]
    #[::core::prelude::v1::test]
    fn level_peer_with_remembered_target_cannot_spend_restart_budget() {
        use wrfcoin_p2p::sync::SyncManager;
        let start = Instant::now();
        let mut sync = SyncManager::new(100);
        let ahead = libp2p::PeerId::random();
        let level = libp2p::PeerId::random();
        sync.record_peer_status_at(ahead, 108, start);
        sync.record_peer_status_at(level, 100, start);
        sync.remove_peer_at(&ahead, start);
        let mut watch = SyncWatch::isolated(true);
        let mut fired = Vec::new();
        for at in (0_u64..=5400).step_by(10) {
            let now = start + Duration::from_secs(at);
            if at % 120 == 0 {
                sync.record_peer_status_at(level, if at < 3600 { 100 } else { 108 }, now);
            }
            let view = NodeView {
                height: Some(100),
                target: sync.target_height(),
                recent_peer_height: Some(sync.recent_peer_height(now)),
                peers: 1,
                sync_state: "idle",
                state_diverged: false,
            };
            let clocks = Clocks {
                monotonic: now,
                wall: SystemTime::UNIX_EPOCH + Duration::from_secs(T0 as u64 + at),
            };
            watch.step(view, clocks, |reply| {
                fired.push(at);
                reply.send(true).unwrap();
            });
        }
        assert_eq!(sync.target_height(), 108);
        assert_eq!(fired, [5400], "only the half hour with a peer ahead counts");
    }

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
                wall: SystemTime::UNIX_EPOCH + Duration::from_secs((T0 + at).unsigned_abs()),
            };
            watch.step(view(at), clocks, |reply| {
                fired.push(at);
                reply.send(true).expect("watch is listening");
            });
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

    /// The third falls due while all peers are gone for 30 seconds.
    #[::core::prelude::v1::test]
    fn a_restart_that_falls_due_without_a_peer_waits_for_one() {
        let mut watch = SyncWatch::isolated(true);
        let view = |at: i64| NodeView {
            peers: if (10_800..10_830).contains(&at) { 0 } else { 3 },
            ..BEHIND
        };
        let t0 = Instant::now();
        let fired = restarts(&mut watch, t0, 0, 10_830, view);
        assert_eq!(fired.len(), 2, "one was used up without a peer: {fired:?}");
        assert_eq!(watch.last_decision, ResetDecision::Wait);
        let fired = restarts(&mut watch, t0, 10_830, 60, view);
        assert_eq!(fired, [10_830]);
    }

    #[::core::prelude::v1::test]
    fn an_advancing_node_is_never_restarted() {
        let mut watch = SyncWatch::isolated(true);
        // One block every 29 minutes: very slow, and not stuck.
        let slow = |at: i64| NodeView {
            height: Some(HEIGHT + at.unsigned_abs() / 1740),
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
            Some((HEIGHT + 1, ImportRefusal::Validation));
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
                height: Some(HEIGHT + u64::from(works)),
                ..BEHIND
            };
            restarts(&mut watch, t0, 12_610, 60, after);
            assert_eq!(gave_up(&watch), !works);
        }
    }

    /// The machine this is for: all peers gone for 20-40 s every two minutes.
    #[::core::prelude::v1::test]
    fn a_laptop_with_flapping_peers_is_restarted_and_an_offline_one_is_not() {
        let flapping = |at: i64| {
            let away = [20, 30, 40][usize::try_from(at / 120 % 3).expect("index")];
            NodeView {
                peers: if at % 120 < away { 0 } else { 3 },
                ..BEHIND
            }
        };
        let mut watch = SyncWatch::isolated(true);
        let fired = restarts(&mut watch, Instant::now(), 0, 3600, flapping);
        assert_eq!(fired.len(), 1, "{fired:?}");
        assert!(fired[0] > 1800, "only connected time counts: {fired:?}");

        let mut watch = SyncWatch::isolated(true);
        let offline = |_| NodeView { peers: 0, ..BEHIND };
        assert!(restarts(&mut watch, Instant::now(), 0, 86_400, offline).is_empty());
    }
}
