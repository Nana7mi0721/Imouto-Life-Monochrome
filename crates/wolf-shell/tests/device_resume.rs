use std::cell::Cell;
use std::time::{Duration, Instant};
use wolf_render::RenderError;
use wolf_shell::recovery::{DisplayRecovery, Recovery};

#[test]
fn failed_device_restore_has_a_backoff_and_finite_budget() {
    let now = Instant::now();
    let mut recovery = DisplayRecovery::default();
    let calls = Cell::new(0);
    let fail = || {
        calls.set(calls.get() + 1);
        Err(RenderError::DeviceLost)
    };
    let first = recovery.recover(now, fail);
    let Recovery::RetryAt(deadline) = first else {
        panic!("retry deadline required")
    };
    assert!(deadline > now);
    assert_eq!(recovery.recover(now, fail), Recovery::RetryAt(deadline));
    assert_eq!(calls.get(), 1);
    for index in 1..5 {
        let result = recovery.recover(now + Duration::from_secs(index), fail);
        assert_eq!(matches!(result, Recovery::Exhausted), index == 4);
    }
    assert_eq!(calls.get(), 5);
    assert_eq!(
        recovery.recover(now + Duration::from_secs(600), fail),
        Recovery::Exhausted
    );
    assert_eq!(calls.get(), 5);
}

#[test]
fn successful_creation_cannot_reset_repeated_first_present_failures() {
    let now = Instant::now();
    let mut recovery = DisplayRecovery::default();
    for index in 0..5 {
        let at = now + Duration::from_secs(index);
        assert_eq!(recovery.recover(at, || Ok(())), Recovery::Restored);
        recovery.presented(at);
    }
    assert_eq!(recovery.attempts(), 5);
    assert_eq!(
        recovery.recover(now + Duration::from_secs(6), || Ok(())),
        Recovery::Exhausted
    );
}

#[test]
fn sustained_presentation_replenishes_the_device_retry_budget() {
    let now = Instant::now();
    let mut recovery = DisplayRecovery::default();
    assert_eq!(recovery.recover(now, || Ok(())), Recovery::Restored);
    recovery.presented(now);
    recovery.presented(now + Duration::from_secs(3));
    assert_eq!(recovery.attempts(), 0);
    assert_eq!(
        recovery.recover(now + Duration::from_secs(4), || Ok(())),
        Recovery::Restored
    );
    assert_eq!(recovery.attempts(), 1);
}
