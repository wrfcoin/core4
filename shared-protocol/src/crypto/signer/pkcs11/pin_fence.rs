//! One pre-provisioned empty file per shared PIN domain. All cooperating
//! roles and containers must resolve the same persistent inode. Never create,
//! truncate, unlink or infer a fresh device from a changed slot or label.
use anyhow::{Result, ensure};
use cryptoki::error::{Error, RvError};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

struct Exclusive {
    file: File,
    #[cfg(unix)]
    owner: u32,
}

#[cfg(unix)]
impl Drop for Exclusive {
    fn drop(&mut self) {
        if self.owner == std::process::id() {
            let _ = self.file.unlock();
        }
    }
}

fn open_marker(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    options.open(path)
}

fn lock_marker(file: &File, on_wait: impl FnOnce()) -> std::io::Result<()> {
    match file.try_lock() {
        Ok(()) => Ok(()),
        Err(std::fs::TryLockError::WouldBlock) => {
            on_wait();
            // No timeout: strict serialization of PIN-domain device calls.
            file.lock()
        },
        Err(std::fs::TryLockError::Error(err)) => Err(err),
    }
}

impl Exclusive {
    fn acquire(path: &Path) -> Result<Self> {
        ensure!(
            path.is_absolute() && path.symlink_metadata()?.is_file(),
            "PIN fence unavailable"
        );
        let file = open_marker(path)?;
        // Serialize check, device access and publication, including across
        // independent opens in the same process. No retry of a device call.
        lock_marker(&file, || {
            log::warn!("PIN fence marker is busy; waiting without timeout for exclusive lock");
        })?;
        let guard = Self {
            file,
            #[cfg(unix)]
            owner: std::process::id(),
        };
        let meta = guard.file.metadata()?;
        ensure!(
            meta.is_file() && meta.len() == 0,
            "PIN fence requires owner review"
        );
        Ok(guard)
    }
}

pub(super) fn login_error(error: Error) -> anyhow::Error {
    anyhow::Error::new(error).context("PIN LOGIN FAILED: STOP pending custody review")
}

fn write_marker(file: &mut File) -> std::io::Result<()> {
    file.write_all(b"!")?;
    file.sync_all()
}

fn run_with_marker<T>(
    path: &Path,
    operation: impl FnOnce() -> Result<T>,
    mark: impl FnOnce(&mut File) -> std::io::Result<()>,
) -> Result<T> {
    let mut guard = Exclusive::acquire(path)?;
    match operation() {
        Ok(value) => Ok(value),
        Err(error) => {
            if matches!(
                error.downcast_ref::<Error>(),
                Some(Error::Pkcs11(
                    RvError::PinIncorrect | RvError::PinLocked | RvError::PinExpired,
                    _
                ))
            ) {
                // No PIN, role, device ID or module text. Any nonempty file holds.
                if let Err(io_err) = mark(&mut guard.file) {
                    log::error!(
                        "PIN fence marker write/sync failed after PIN rejection: {io_err}; \
                         stop immediately pending custody review"
                    );
                    return Err(error.context(format!(
                        "PIN LOGIN FAILED: STOP pending custody review (PIN fence marker write failed: {io_err})"
                    )));
                }
            }
            Err(error)
        },
    }
}

fn run<T>(path: &Path, operation: impl FnOnce() -> Result<T>) -> Result<T> {
    run_with_marker(path, operation, write_marker)
}

pub(super) fn configured<T>(operation: impl FnOnce() -> Result<T>) -> Result<T> {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    let path = PATH.get_or_init(|| {
        // determinism-ok: local custody configuration only, never a consensus input.
        std::env::var_os("WRFCOIN_PIN_FENCE_FILE")
            .map(PathBuf::from)
            .unwrap_or_default()
    });
    run(path, operation)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cryptoki::context::Function;
    use std::{cell::Cell, fs};

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "pin-fence-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            File::create_new(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    fn failed(code: RvError, op: Function) -> Result<()> {
        Err(anyhow::Error::new(Error::Pkcs11(code, op)).context("synthetic context"))
    }

    #[test]
    fn rejection_denies_all_later_roles_even_with_corrected_config() {
        for code in [
            RvError::PinIncorrect,
            RvError::PinLocked,
            RvError::PinExpired,
        ] {
            let f = Fixture::new();
            let calls = Cell::new(0);
            for role in ["producer", "snapshot", "oracle", "producer"] {
                let result = run(&f.0, || {
                    calls.set(calls.get() + 1);
                    if calls.get() == 1 {
                        Err(login_error(Error::Pkcs11(code, Function::Login)))
                    } else {
                        Ok(())
                    }
                });
                assert!(result.is_err(), "{role}");
            }
            assert_eq!(calls.get(), 1);
            assert_eq!(fs::read(&f.0).unwrap(), b"!");
            // Offline owner action modeled on a disposable fixture.
            fs::write(&f.0, b"").unwrap();
            run(&f.0, || Ok(())).unwrap();
        }
    }

    #[test]
    fn split_and_typed_signing_preserve_pin_status() {
        for op in ["C_SignInit", "C_Sign"] {
            for code in [
                cryptoki_sys::CKR_PIN_EXPIRED,
                cryptoki_sys::CKR_PIN_LOCKED,
                cryptoki_sys::CKR_PIN_INCORRECT,
            ] {
                let f = Fixture::new();
                assert!(run(&f.0, || super::super::ensure_ck_ok(code, op)).is_err()); // secret-leak-ok: synthetic error variant, no secret value
                assert!(run::<()>(&f.0, || panic!("replayed")).is_err());
            }
        }
        let f = Fixture::new();
        assert!(run(&f.0, || failed(RvError::PinExpired, Function::SignInit)).is_err()); // secret-leak-ok: synthetic error variant, no secret value
        assert_eq!(fs::read(&f.0).unwrap(), b"!");
    }

    #[test]
    fn transport_and_uncertain_results_never_write_a_pin_marker() {
        let f = Fixture::new();
        for (status, op) in [
            (RvError::DeviceRemoved, Function::Sign),
            (RvError::SessionClosed, Function::GetSessionInfo),
            (RvError::DeviceError, Function::Login),
            (RvError::UserAlreadyLoggedIn, Function::Login),
        ] {
            assert!(run(&f.0, || failed(status, op)).is_err()); // secret-leak-ok: synthetic error variant, no secret value
            run(&f.0, || Ok(())).unwrap();
        }
        assert!(run::<()>(&f.0, || anyhow::bail!("CKR_PIN_INCORRECT")).is_err());
        assert!(fs::read(&f.0).unwrap().is_empty());
    }

    #[test]
    fn separate_opens_exclude_competitors_and_missing_or_dirty_refuses() {
        let f = Fixture::new();
        run(&f.0, || {
            let other = OpenOptions::new().read(true).append(true).open(&f.0)?;
            assert!(matches!(
                other.try_lock(),
                Err(std::fs::TryLockError::WouldBlock)
            ));
            Ok(())
        })
        .unwrap();
        fs::write(&f.0, b"damaged").unwrap();
        assert!(run::<()>(&f.0, || panic!("dirty")).is_err());
        fs::remove_file(&f.0).unwrap();
        assert!(run::<()>(&f.0, || panic!("missing")).is_err());
    }

    #[test]
    fn marker_write_failure_preserves_original_pin_rejection() {
        let f = Fixture::new();
        let err = run_with_marker(
            &f.0,
            || Err::<(), _>(login_error(Error::Pkcs11(RvError::PinIncorrect, Function::Login))),
            |_| Err(std::io::Error::new(std::io::ErrorKind::Other, "synthetic disk full")),
        )
        .unwrap_err();
        assert!(matches!( // secret-leak-ok: matches PKCS#11 error variant only, no secret value
            err.downcast_ref::<Error>(),
            Some(Error::Pkcs11(RvError::PinIncorrect, Function::Login))
        ));
        let rendered = format!("{err:#}");
        assert!(rendered.contains("PIN LOGIN FAILED: STOP pending custody review"), "{rendered}");
        assert!(rendered.contains("synthetic disk full"), "{rendered}");
    }

    #[cfg(unix)]
    #[test]
    fn marker_open_refuses_symlink_without_precheck() {
        let f = Fixture::new();
        let link = f.0.with_extension("link");
        std::os::unix::fs::symlink(&f.0, &link).unwrap();
        let err = open_marker(&link).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::ELOOP));
        assert!(run::<()>(&link, || panic!("followed symlink")).is_err());
        let _ = fs::remove_file(&link);
    }

    #[test]
    fn busy_marker_logs_before_waiting_without_timeout() {
        let f = Fixture::new();
        let holder = open_marker(&f.0).unwrap();
        holder.try_lock().unwrap();
        let (waiting_tx, waiting_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let path = f.0.clone();
        let handle = std::thread::spawn(move || {
            let waiter = open_marker(&path).unwrap();
            lock_marker(&waiter, || {
                waiting_tx.send(()).unwrap();
            })
            .unwrap();
            done_tx.send(()).unwrap();
            drop(waiter);
        });
        waiting_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("expected pre-wait hook to fire on busy marker");
        assert!(matches!(
            done_rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
        drop(holder);
        done_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("waiter should acquire lock once holder releases");
        handle.join().unwrap();
    }

    #[test]
    fn lost_response_before_publication_can_consume_another_attempt() {
        // Each child sees the same inode under an independent process lock.
        // Only use a synthetic fixture, never the configured production path.
        const CHILD: &str = "SYNTHETIC_PIN_FENCE_CHILD";
        if let Some(path) = std::env::var_os(CHILD) {
            let result = run(Path::new(&path), || -> Result<()> {
                let rejection = failed(RvError::PinIncorrect, Function::Login);
                assert!(rejection.is_err());
                // Device has rejected, but the status never reaches run().
                std::process::exit(71);
            });
            assert_eq!(
                result.unwrap_err().to_string(),
                "PIN fence requires owner review"
            );
            std::process::exit(72);
        }
        let f = Fixture::new();
        let child = || {
            std::process::Command::new(std::env::current_exe().unwrap())
                .arg("--exact")
                .arg(std::thread::current().name().unwrap())
                .env(CHILD, &f.0)
                .status()
                .unwrap()
                .code()
        };
        for _ in 0..2 {
            assert_eq!(child(), Some(71));
            assert!(fs::read(&f.0).unwrap().is_empty());
        }
        assert!(run(&f.0, || failed(RvError::PinIncorrect, Function::Login)).is_err()); // secret-leak-ok: synthetic error variant, no secret value
        assert_eq!(child(), Some(72));
    }
}
