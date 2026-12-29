//! Optional, standalone review journal. Never open a node database here.
use super::{Anchor, Event, NativeGrades, Policy, Receipt, Review};
use anyhow::{Context, Result, ensure};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;
use wrfcoin_shared_protocol::blockchain::chain::Blockchain;

const MAGIC: &[u8] = b"FORECAST-REVIEW\x01";
pub(super) const MAX_EVENT_BYTES: usize = 16 * 1024 * 1024;

// On Unix a fork can retain the locked open file description until exec,
// even with CLOEXEC. Release explicitly at the end of the writer's lifetime,
// including early returns during initialization or replay.
struct LockedFile {
    file: File,
    #[cfg(unix)]
    owner: u32,
}

impl LockedFile {
    fn acquire(file: File) -> Result<Self> {
        file.try_lock()?;
        Ok(Self {
            file,
            #[cfg(unix)]
            owner: std::process::id(),
        })
    }
}

#[cfg(unix)]
impl Drop for LockedFile {
    fn drop(&mut self) {
        // An inherited copy must never unlock the parent's active writer.
        if self.owner == std::process::id() {
            let _ = self.file.unlock(); // Close remains the fallback on error.
        }
    }
}

/// One local file and exclusive writer per review. Records are never truncated
/// or automatically repaired. Keep the expected anchor outside the journal.
pub struct Journal {
    locked: LockedFile,
    review: Review,
    uncertain: bool,
}

impl Journal {
    /// Never overwrite an existing journal, including an incomplete one.
    pub fn create(path: &Path, policy: Policy) -> Result<Self> {
        let review = Review::new(policy)?;
        let mut options = OpenOptions::new();
        options.create_new(true).read(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let locked = LockedFile::acquire(options.open(path)?)?;
        let mut file = &locked.file;
        file.write_all(MAGIC)?;
        file.write_all(&review.scope)?;
        file.sync_all()?;
        #[cfg(unix)]
        File::open(
            path.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new(".")),
        )?
        .sync_all()?;
        Ok(Self {
            locked,
            review,
            uncertain: false,
        })
    }

    /// Replay exactly the independently anchored prefix. Even a valid extra
    /// event requires reconciliation if the caller lost the last receipt.
    pub fn open(path: &Path, policy: Policy, expected: Anchor) -> Result<Self> {
        let mut review = Review::new(policy)?;
        ensure!(
            path.symlink_metadata()?.is_file(),
            "expected a regular journal"
        );
        let mut options = OpenOptions::new();
        options.read(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW);
        }
        let locked = LockedFile::acquire(options.open(path)?)?;
        let mut file = &locked.file;
        let mut header = [0; MAGIC.len()];
        file.read_exact(&mut header)?;
        let mut scope = [0; 32];
        file.read_exact(&mut scope)?;
        ensure!(
            header.as_slice() == MAGIC && scope == review.scope,
            "wrong journal version or policy"
        );
        for _ in 0..expected.events {
            let mut length = [0; 4];
            file.read_exact(&mut length)
                .context("missing journal event")?;
            let n = u32::from_be_bytes(length) as usize;
            ensure!(n > 0 && n <= MAX_EVENT_BYTES, "bad journal frame length");
            let mut bytes = vec![0; n];
            file.read_exact(&mut bytes)?;
            let prepared = review.prepare(serde_json::from_slice(&bytes)?)?;
            ensure!(prepared.bytes == bytes, "noncanonical journal event");
            review.commit(prepared);
        }
        ensure!(
            file.read(&mut [0])? == 0 && review.anchor() == expected,
            "journal anchor mismatch"
        );
        Ok(Self {
            locked,
            review,
            uncertain: false,
        })
    }

    #[cfg(all(test, unix))]
    pub(super) fn duplicate_for_test(&self) -> std::io::Result<File> {
        self.locked.file.try_clone()
    }

    pub fn anchor(&self) -> Anchor {
        self.review.anchor()
    }

    /// Validate two native replay views before appending a projected close.
    /// Reopening replays the derived accounting event, not the underlying chain.
    pub fn append_native(
        &mut self,
        parent: &Blockchain,
        observed: &Blockchain,
        input: NativeGrades,
    ) -> Result<Receipt> {
        let event = self.review.native_event(parent, observed, input)?;
        self.append(event)
    }

    /// Reject invalid input before writing. After any uncertain write or sync,
    /// refuse further appends on this handle instead of retrying blindly.
    pub fn append(&mut self, event: Event) -> Result<Receipt> {
        ensure!(!self.uncertain, "journal requires reconciliation");
        let prepared = self.review.prepare(event)?;
        let size = u32::try_from(prepared.bytes.len())?;
        self.uncertain = true;
        self.locked.file.write_all(&size.to_be_bytes())?;
        self.locked.file.write_all(&prepared.bytes)?;
        self.locked.file.sync_all()?;
        self.uncertain = false;
        Ok(self.review.commit(prepared))
    }
}

#[cfg(all(test, unix))]
#[test]
fn journal_lock_child_drop_preserves_parent_lock() {
    use std::fs::TryLockError;
    use std::os::fd::AsFd;
    use std::process::{Command, id};

    const OWNER: &str = "WRF_TEST_FORECAST_LOCK_PARENT_PID";
    const DONE: &str = "inherited guard dropped";
    if let Ok(parent) = std::env::var(OWNER) {
        // Exec preserves the shared open file description via stdin. Rebuild
        // the inherited guard with its original owner, without reacquiring.
        let owner = parent.parse::<u32>().unwrap();
        assert_ne!(owner, id());
        let file = File::from(std::io::stdin().as_fd().try_clone_to_owned().unwrap());
        drop(LockedFile { file, owner });
        println!("{DONE}");
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("child-drop");
    let parent = LockedFile::acquire(File::create_new(&path).unwrap()).unwrap();
    let contender = File::options().read(true).write(true).open(&path).unwrap();
    let child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "forecast_settlement::journal::journal_lock_child_drop_preserves_parent_lock",
            "--nocapture",
        ])
        .env(OWNER, parent.owner.to_string())
        .stdin(parent.file.try_clone().unwrap())
        .output()
        .unwrap();
    assert!(
        child.status.success() && String::from_utf8_lossy(&child.stdout).contains(DONE),
        "{child:?}"
    );
    assert!(matches!(
        contender.try_lock(),
        Err(TryLockError::WouldBlock)
    ));
    drop(parent);
    contender.try_lock().unwrap();
}
