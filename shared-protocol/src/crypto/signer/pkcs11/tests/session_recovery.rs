use super::super::recovery::{SessionGuard, check_binding};
use crate::consensus::block_producer_auth::{MemoryProducerSigningGuard, ProducerSigningGuard};
use std::cell::Cell;
use anyhow::Result;
use cryptoki::context::Function;
use cryptoki::error::{Error, RvError};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

fn fault(code: RvError, function: Function) -> anyhow::Error {
    Error::Pkcs11(code, function).into()
}

#[test]
fn stale_preflight_waits_then_uses_only_the_new_session() {
    for code in [RvError::SessionClosed, RvError::SessionHandleInvalid, RvError::DeviceRemoved] {
        let mut state = SessionGuard::Ready(1);
        let stop = AtomicBool::new(false);
        let now = Instant::now();
        let watermark = MemoryProducerSigningGuard::default();
        watermark.reserve(17, [1; 32]).unwrap();
        let calls = Cell::new(0);
        let issue = |id: &i32, reopened: bool| {
            calls.set(calls.get() + 1);
            assert!(reopened);
            Ok(*id)
        };
        assert!(state.run(now, &stop, |_| Err(fault(code, Function::GetSessionInfo)),
            || panic!("inline reopen"), issue).is_err());
        assert!(state.run(now, &stop, |_| panic!("old session"), || panic!("early reopen"), issue).is_err());
        assert_eq!(calls.get(), 0);
        assert!(watermark.reserve(17, [2; 32]).is_err());
        watermark.reserve(17, [1; 32]).unwrap();
        let result = state.run(
            now + Duration::from_millis(250),
            &stop,
            |_| panic!("old session"),
            || Ok(2),
            issue,
        );
        assert_eq!(result.unwrap(), 2);
        assert_eq!(calls.get(), 1);
        assert!(watermark.reserve(16, [1; 32]).is_err());
        assert!(watermark.reserve(17, [2; 32]).is_err());
    }
}

#[test]
fn repeated_removal_exhausts_the_exact_reopen_budget() {
    let mut state = SessionGuard::Ready(());
    let stop = AtomicBool::new(false);
    let mut now = Instant::now();
    let attempts = Cell::new(0);
    assert!(state.run(now, &stop, |_| Err(fault(RvError::DeviceRemoved, Function::GetSessionInfo)),
        || unreachable!(), |_, _| Ok(())).is_err());
    for delay in [Duration::from_millis(250), Duration::from_secs(1), Duration::from_secs(4)] {
        now += delay;
        let early = state.run(
            now - Duration::from_millis(1),
            &stop,
            |_| unreachable!(),
            || panic!("early reopen"),
            |_, _| -> Result<()> { panic!("no live session") },
        );
        assert!(early.is_err());
        let result = state.run(
            now,
            &stop,
            |_| unreachable!(),
            || {
                attempts.set(attempts.get() + 1);
                Err(fault(RvError::TokenNotPresent, Function::GetTokenInfo))
            },
            |_, _| -> Result<()> { panic!("no live session") },
        );
        assert!(result.is_err());
    }
    assert!(matches!(state, SessionGuard::Halted));
    assert_eq!(attempts.get(), 3);
}

#[test]
fn authentication_and_uncertain_sign_errors_are_terminal_even_for_later_calls() {
    for (code, operation) in [
        (RvError::PinIncorrect, Function::Login),
        (RvError::PinLocked, Function::Login),
        (RvError::SessionClosed, Function::SignInit),
        (RvError::SessionHandleInvalid, Function::Sign),
        (RvError::DeviceRemoved, Function::Sign),
        (RvError::DeviceError, Function::Sign),
    ] {
        let mut state = SessionGuard::Ready(());
        let stop = AtomicBool::new(false);
        let calls = Cell::new(0);
        for seconds in [0, 10, 300] {
            let result = state.run(Instant::now() + Duration::from_secs(seconds), &stop,
                |_| Ok(()), || panic!("must not reopen"), |_, _| {
                    calls.set(calls.get() + 1);
                    Err::<(), _>(fault(code, operation))
                });
            assert!(result.is_err());
        }
        assert_eq!(calls.get(), 1);
        assert!(matches!(state, SessionGuard::Halted));
    }
}

#[test]
fn wrong_device_key_or_login_state_stops_before_request() {
    for mismatch in [0, 1, 2] {
        let mut state = SessionGuard::<()>::Waiting { due: Instant::now(), attempt: 0 };
        let stop = AtomicBool::new(false);
        let result = state.run(Instant::now(), &stop, |_| unreachable!(), || {
            let device = if mismatch == 0 { 2 } else { 1 };
            let public = if mismatch == 1 { [2; 32] } else { [1; 32] };
            check_binding((&1, &[1; 32]), (&device, &public), mismatch == 2)
        }, |_, _| -> Result<()> { panic!("must not sign") });
        assert!(result.is_err());
        assert!(matches!(state, SessionGuard::Halted));
    }
}

#[test]
fn stop_before_or_during_reopen_never_dispatches() {
    for already_stopped in [true, false] {
        let stop = AtomicBool::new(already_stopped);
        let mut state = SessionGuard::Waiting { due: Instant::now(), attempt: 0 };
        let result = state.run(Instant::now(), &stop, |_| unreachable!(), || {
            assert!(!already_stopped);
            stop.store(true, Ordering::Release);
            Ok(())
        }, |_, _| -> Result<()> { panic!("must not sign") });
        assert!(result.is_err());
        assert!(matches!(state, SessionGuard::Halted));
    }
}

#[test]
fn non_session_faults_never_arm_a_reopen() {
    for (code, op) in [
        (RvError::PinIncorrect, Function::Login),
        (RvError::PinLocked, Function::Login),
        (RvError::UserNotLoggedIn, Function::GetSessionInfo),
        (RvError::DeviceError, Function::GetSessionInfo),
        (RvError::DeviceRemoved, Function::Sign),
        (RvError::SessionClosed, Function::Login),
    ] {
        let mut state = SessionGuard::Ready(());
        let stop = AtomicBool::new(false);
        let result = state.run(
            Instant::now(),
            &stop,
            |_| Err(fault(code, op)),
            || panic!("unexpected reopen"),
            |_, _| -> Result<()> { panic!("unexpected dispatch") },
        );
        assert!(result.is_err());
        assert!(matches!(state, SessionGuard::Halted));
    }
}

#[test]
fn a_failed_pair_probe_cannot_dispatch_or_restart_the_request() {
    let mut state = SessionGuard::Waiting { due: Instant::now(), attempt: 0 };
    let stop = AtomicBool::new(false);
    let probes = Cell::new(0);
    for _ in 0..2 {
        let result = state.run(
            Instant::now(),
            &stop,
            |_| unreachable!(),
            || {
                check_binding((&1, &[1; 32]), (&1, &[1; 32]), false)?;
                Ok(())
            },
            |_, reopened| {
                assert!(reopened);
                probes.set(probes.get() + 1);
                Err::<(), _>(fault(RvError::DeviceRemoved, Function::Sign))
            },
        );
        assert!(result.is_err());
    }
    assert_eq!(probes.get(), 1);
    assert!(matches!(state, SessionGuard::Halted));
}

#[test]
fn stop_during_dispatch_discards_the_result_and_latches() {
    let mut state = SessionGuard::Ready(());
    let stop = AtomicBool::new(false);
    let result = state.run(
        Instant::now(),
        &stop,
        |_| Ok(()),
        || unreachable!(),
        |_, _| {
            stop.store(true, Ordering::Release);
            Ok(())
        },
    );
    assert!(result.is_err());
    assert!(matches!(state, SessionGuard::Halted));
}

#[test]
fn a_preflight_status_after_dispatch_is_still_terminal() {
    let mut state = SessionGuard::Ready(());
    let stop = AtomicBool::new(false);
    // Even a stale status cannot trigger recovery after the request crossed
    // the dispatch boundary. The stage matters as well as the return code.
    let result = state.run(
        Instant::now(),
        &stop,
        |_| Ok(()),
        || unreachable!(),
        |_, _| Err::<(), _>(fault(RvError::SessionClosed, Function::GetSessionInfo)),
    );
    assert!(result.is_err());
    assert!(matches!(state, SessionGuard::Halted));
}

#[test]
fn reopening_does_not_retry_an_authentication_fault() {
    for code in [RvError::PinIncorrect, RvError::PinLocked] {
        let mut state = SessionGuard::<()>::Waiting { due: Instant::now(), attempt: 0 };
        let stop = AtomicBool::new(false);
        let result = state.run(
            Instant::now(),
            &stop,
            |_| unreachable!(),
            || Err(fault(code, Function::Login)),
            |_, _| -> Result<()> { panic!("unexpected request") },
        );
        assert!(result.is_err());
        assert!(matches!(state, SessionGuard::Halted));
    }
}

#[test]
fn delayed_and_terminal_errors_preserve_only_driver_status() {
    let now = Instant::now();
    let stop = AtomicBool::new(false);
    let mut state = SessionGuard::Ready(());
    let waiting = state.run(
        now,
        &stop,
        |_| Err(fault(RvError::SessionHandleInvalid, Function::GetSessionInfo)
            .context("synthetic identifier must stay private")),
        || unreachable!(),
        |_, _| -> Result<()> { panic!("unexpected dispatch") },
    ).unwrap_err();
    let detail = format!("{waiting:#}");
    assert!(detail.contains("delayed recovery pending"));
    assert!(detail.contains("GetSessionInfo"));
    assert!(detail.contains("CKR_SESSION_HANDLE_INVALID"));
    assert!(!detail.contains("synthetic identifier"));
    let terminal = state.run(
        now + Duration::from_secs(1),
        &stop,
        |_| unreachable!(),
        || Err(fault(RvError::DeviceError, Function::OpenSession)
            .context("synthetic identifier must stay private")),
        |_, _| -> Result<()> { panic!("unexpected dispatch") },
    ).unwrap_err();
    let detail = format!("{terminal:#}");
    assert!(detail.contains("operator review required"));
    assert!(detail.contains("OpenSession"));
    assert!(detail.contains("CKR_DEVICE_ERROR"));
    assert!(!detail.contains("synthetic identifier"));
    assert!(matches!(state, SessionGuard::Halted));
}

#[test]
fn opaque_errors_cannot_forward_label_or_credential_text() {
    let mut state = SessionGuard::Ready(());
    let stop = AtomicBool::new(false);
    let error = state.run(
        Instant::now(),
        &stop,
        |_| Err(anyhow::anyhow!("synthetic identifier must stay private")),
        || unreachable!(),
        |_, _| -> Result<()> { panic!("unexpected dispatch") },
    ).unwrap_err();
    assert!(!format!("{error:#}").contains("synthetic identifier"));
    assert!(!format!("{error:?}").contains("synthetic identifier"));
    assert!(matches!(state, SessionGuard::Halted));
}

#[test]
fn startup_inspects_once_and_rejects_incompatible_session_metadata() {
    use super::super::validate_session;
    use cryptoki::session::SessionState::{RoPublic, RoUser, RwUser};

    for (same_slot, state, device_error, reason) in [
        (false, RoUser, 0, "slot changed"),
        (true, RoPublic, 0, "not authenticated"),
        (true, RwUser, 0, "not authenticated"),
        (true, RoUser, 7, "device fault"),
    ] {
        let calls = Cell::new(0);
        let result = SessionGuard::checked((), |_| {
            calls.set(calls.get() + 1);
            validate_session(same_slot, state, device_error)
        });
        let error = result.err().expect("startup must refuse");
        assert!(format!("{error:#}").contains(reason));
        assert_eq!(calls.get(), 1);
    }
    let good = SessionGuard::checked((), |_| validate_session(true, RoUser, 0));
    assert!(matches!(good, Ok(SessionGuard::Ready(()))));
}

#[test]
fn startup_driver_failure_does_not_enter_recovery_or_disclose_context() {
    let result = SessionGuard::checked((), |_| {
        Err(fault(RvError::DeviceRemoved, Function::GetTokenInfo)
            .context("synthetic identifier must stay private"))
    });
    let error = result.err().expect("startup must refuse");
    let detail = format!("{error:#}");
    assert!(detail.contains("startup session inspection failed"));
    assert!(detail.contains("CKR_DEVICE_REMOVED"));
    assert!(detail.contains("GetTokenInfo"));
    assert!(!detail.contains("synthetic identifier"));
    assert!(!detail.contains("delayed recovery"));
}

// The subscriber is thread-local, but tracing caches callsite interest across
// the process. Isolate each capture from concurrent signer tests and other
// subscriber registrations. A successful empty test selection must never pass.
fn isolated_capture(case: &str, check: impl FnOnce()) {
    const CHILD: &str = "WRFCOIN_SIGNER_CAPTURE_CHILD";
    let name = format!("crypto::signer::pkcs11::tests::session_recovery::{case}");
    let marker = format!("SIGNER_CAPTURE_PASSED {case}");
    // determinism-ok: child-process test isolation only, never a signing input.
    if std::env::var(CHILD).ok().as_deref() == Some(name.as_str()) {
        check();
        eprintln!("{marker}");
        return;
    }

    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name.as_str(), "--nocapture", "--test-threads=1"])
        .env(CHILD, &name)
        .output()
        .expect("start isolated signer event test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success()
            && stdout.contains("1 passed")
            && stderr.lines().filter(|line| *line == marker.as_str()).count() == 1,
        "isolated capture failed for {name}: {stdout}\n{stderr}"
    );
}

#[derive(Clone, Default)]
struct SessionEvents(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

impl tracing::Subscriber for SessionEvents {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.target() == "signer_session"
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        assert!(event.is_root());
        let mut fields = Vec::new();
        event.record(&mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
            fields.push(format!("{}={value:?}", field.name()));
        });
        assert_eq!(fields.len(), 1);
        let level = event.metadata().level();
        self.0.lock().unwrap().push(format!("{level} {}", fields[0]));
    }
}

#[test]
fn recovery_events_report_waiting_and_exhaustion_once() {
    isolated_capture(
        "recovery_events_report_waiting_and_exhaustion_once",
        || check_recovery_events(Instant::now()),
    );
}

fn check_recovery_events(now: Instant) {
    let events = SessionEvents::default();
    tracing::subscriber::with_default(events.clone(), || {
        let mut state = SessionGuard::Ready(());
        let stop = AtomicBool::new(false);
        for millis in [0, 1, 250, 251, 1250, 5250, 6000, 12000] {
            let result = state.run(
                now + Duration::from_millis(millis),
                &stop,
                |_| Err(fault(RvError::SessionClosed, Function::GetSessionInfo)),
                || Err(fault(RvError::TokenNotPresent, Function::GetTokenInfo)),
                |_, _| -> Result<()> { panic!("unexpected dispatch") },
            );
            assert!(result.is_err());
        }
        assert!(matches!(state, SessionGuard::Halted));
    });
    assert_eq!(
        events.0.lock().unwrap().as_slice(),
        [
            "WARN event_code=SIGNER_SESSION_WAITING",
            "ERROR event_code=SIGNER_SESSION_EXHAUSTED",
        ]
    );
}

#[test]
fn terminal_events_exclude_error_context_and_do_not_repeat() {
    isolated_capture(
        "terminal_events_exclude_error_context_and_do_not_repeat",
        || check_terminal_events(Instant::now()),
    );
}

fn check_terminal_events(now: Instant) {
    let events = SessionEvents::default();
    tracing::subscriber::with_default(events.clone(), || {
        for step in 0..3 {
            let mut state = SessionGuard::Ready(());
            let stop = AtomicBool::new(false);
            for _ in 0..3 {
                let result = state.run(
                    now,
                    &stop,
                    |_| {
                        if step == 0 {
                            anyhow::bail!("synthetic inspection context");
                        }
                        Ok(())
                    },
                    || panic!("unexpected reopen"),
                    |_, _| {
                        if step == 1 {
                            anyhow::bail!("synthetic dispatch context");
                        }
                        stop.store(true, Ordering::Release);
                        Ok(())
                    },
                );
                assert!(result.is_err());
                assert!(matches!(state, SessionGuard::Halted));
            }
        }
    });
    assert_eq!(events.0.lock().unwrap().as_slice(), ["ERROR event_code=SIGNER_SESSION_HALTED"; 3]);
}

#[test]
fn reconnect_requires_every_device_field_and_the_original_public_key() {
    use super::super::DeviceIdentity;
    let device = || DeviceIdentity {
        label: "fixture".into(),
        manufacturer: "synthetic".into(),
        model: "model".into(),
        serial: "serial".into(),
    };
    let original = device();
    let stop = AtomicBool::new(false);
    let now = Instant::now();
    for change in 0..=5 {
        let mut replacement = device();
        let mut key = [1u8; 32];
        match change {
            0 => replacement.label.push('x'),
            1 => replacement.manufacturer.push('x'),
            2 => replacement.model.push('x'),
            3 => replacement.serial.push('x'),
            4 => key[31] ^= 1,
            _ => {},
        }
        let mut guard = SessionGuard::Waiting { due: now, attempt: 0 };
        let calls = Cell::new(0);
        let result = guard.run(now, &stop, |_| unreachable!(), || {
            check_binding((&original, &[1u8; 32]), (&replacement, &key), false)
        }, |_, reopened| {
            assert!(reopened);
            calls.set(calls.get() + 1);
            Ok(())
        });
        assert_eq!(result.is_ok(), change == 5);
        assert_eq!(calls.get(), if change == 5 { 1 } else { 0 });
        assert_eq!(matches!(guard, SessionGuard::Halted), change != 5);
    }
}

#[test]
fn final_reopen_uses_only_current_request_and_resets_budget_after_success() {
    let stop = AtomicBool::new(false);
    let mut now = Instant::now();
    let mut guard = SessionGuard::Ready(0u8);
    let mut issued = Vec::new();
    for episode in [1u8, 2] {
        assert!(guard.run(now, &stop, // secret-leak-ok: synthetic token-absent error, no secret value
            |_| Err(fault(RvError::TokenNotPresent, Function::GetTokenInfo)),
            || unreachable!(), |_, _| -> Result<()> { panic!("stale request") }).is_err());
        for delay in [250, 1000] {
            now += Duration::from_millis(delay);
            assert!(guard.run(now, &stop, |_| unreachable!(),
                || Err(fault(RvError::DeviceRemoved, Function::OpenSession)),
                |_, _| -> Result<()> { panic!("failed reopen") }).is_err());
        }
        now += Duration::from_secs(4);
        guard.run(now, &stop, |_| unreachable!(), || Ok(episode), |id, reopened| {
            assert!(reopened);
            issued.push((*id, episode));
            Ok(())
        }).unwrap();
    }
    assert_eq!(issued, [(1, 1), (2, 2)]);
}

#[test]
fn uncertain_reopened_request_never_retries_in_instance() {
    let now = Instant::now();
    let stop = AtomicBool::new(false);
    let mut guard = SessionGuard::Waiting { due: now, attempt: 2 };
    let calls = Cell::new(0);
    for seconds in [0, 60] {
        let result = guard.run(now + Duration::from_secs(seconds), &stop,
            |_| panic!("reused uncertain session"), || Ok(()), |_, reopened| {
                assert!(reopened);
                calls.set(calls.get() + 1);
                Err::<(), _>(fault(RvError::DeviceRemoved, Function::Sign))
            });
        assert!(result.is_err());
        assert!(matches!(guard, SessionGuard::Halted));
    }
    assert_eq!(calls.get(), 1);
}

#[test]
fn reconstruction_forgets_terminal_login_and_uncertain_dispatch() {
    // Characterize the missing cross-instance fence. No driver, PIN or key.
    for (code, function) in [
        (RvError::PinIncorrect, Function::Login),
        (RvError::DeviceRemoved, Function::Sign),
    ] {
        let reservations = MemoryProducerSigningGuard::default();
        let calls = Cell::new(0);
        for _ in 0..2 {
            let stop = AtomicBool::new(false);
            let mut guard = SessionGuard::checked((), |_| Ok(())).unwrap();
            // Even retaining the prior watermark permits the identical digest.
            reservations.reserve(17, [1; 32]).unwrap();
            assert!(reservations.reserve(17, [2; 32]).is_err());
            let result = guard.run(Instant::now(), &stop, |_| Ok(()), || unreachable!(), |_, _| {
                calls.set(calls.get() + 1);
                Err::<(), _>(fault(code, function))
            });
            assert!(result.is_err());
            assert!(matches!(guard, SessionGuard::Halted));
        }
        assert_eq!(calls.get(), 2);
    }
}
