use super::*;

#[path = "../support/mod.rs"]
mod support;

#[test]
fn stopping_a_second_ring_keeps_a_live_check_and_replaces_an_expired_one() {
    let directory = tempfile::tempdir().unwrap();
    let prefs = &support::preferences(directory.path());
    let persist = |next: Phase, previous, now: Duration| {
        next.persist_after_with_clock(previous, prefs, now, || (None, now.as_secs_f64()));
    };
    let load = |now: Duration| Phase::load_at(prefs, None, now, now.as_secs_f64());
    let start = Duration::ZERO;
    let first = Phase::Idle.ring(true);
    let waiting = first.stop(start, WakeTiming::default());
    persist(waiting, first, start);
    let second = waiting.ring(true);
    let overlap = start + Duration::from_secs(60);
    persist(second, waiting, overlap);
    assert_eq!(second.stop(overlap, WakeTiming::default()), waiting);
    assert_eq!(second.advance(start + Duration::from_secs(270)), second);
    let later = start + Duration::from_secs(240);
    let restored = load(later).unwrap();
    let Phase::Checking(check) = restored else {
        panic!("wake check lost on relaunch")
    };
    assert_eq!(check.remaining_seconds(later), 30);
    // If the second ring lasts past the first check, Stop starts a fresh wake cycle.
    let expired = start + Duration::from_secs(270);
    persist(second.stop(expired, WakeTiming::default()), second, expired);
    let prompt = expired + Duration::from_secs(180);
    let Some(restored @ Phase::Checking(check)) = load(prompt) else {
        panic!("new wake check lost on relaunch")
    };
    assert_eq!(check.remaining_seconds(prompt), 90);
    persist(restored.confirm(prompt), restored, prompt);
    assert!(load(prompt).is_none());
}

#[test]
fn only_a_visible_unexpired_check_can_finish_a_wake_cycle() {
    let waiting = Phase::Idle
        .ring(true)
        .stop(Duration::ZERO, WakeTiming::default());
    assert!(waiting.protected());
    assert_eq!(waiting.advance(Duration::from_secs(179)), waiting);
    let checking = waiting.advance(Duration::from_secs(180));
    assert!(checking.protected());

    assert_eq!(waiting.confirm(Duration::from_secs(180)), checking);
    assert_eq!(
        checking.confirm(Duration::from_millis(269_999)),
        Phase::Idle
    );
    assert!(checking.confirm(Duration::from_secs(270)).is_ringing());
}

#[test]
fn turning_off_only_the_check_keeps_the_ring_protected() {
    let off = WakeTiming {
        delay_secs: 0,
        ..WakeTiming::default()
    };
    let ringing = Phase::Idle.ring(true);
    assert!(ringing.protected());
    assert_eq!(ringing.stop(Duration::ZERO, off), Phase::Idle);
}

#[test]
fn disabling_protection_skips_pending_and_future_checks_and_keeps_the_timing() {
    let directory = tempfile::tempdir().unwrap();
    let prefs = &support::preferences(directory.path());
    let now = continuous_now();
    let timing = WakeTiming {
        delay_secs: 300,
        timeout_secs: 30,
    };
    timing.save(prefs);
    let ring = || Phase::Idle.ring(protection_enabled(prefs));
    let waiting = ring().stop(now, timing);
    waiting.persist_after(ring(), prefs, now);
    assert!(Phase::load(prefs, now).is_some());

    prefs.setBool_forKey(true, ns_string!("alarmProtectionDisabled"));
    assert!(Phase::load(prefs, now).is_none());
    let ordinary = ring();
    assert!(ordinary.is_ringing());
    assert!(!ordinary.protected());
    assert_eq!(ordinary.stop(now, timing), Phase::Idle);

    prefs.setBool_forKey(false, ns_string!("alarmProtectionDisabled"));
    assert!(Phase::load(prefs, now).is_none());
    assert!(ring().protected());
    assert_eq!(ring().stop(now, WakeTiming::load(prefs)), waiting);
}

#[test]
fn custom_wake_deadlines_survive_reboot_and_a_change_of_preferences() {
    let directory = tempfile::tempdir().unwrap();
    let prefs = &support::preferences(directory.path());
    let timing = WakeTiming {
        delay_secs: 900,
        timeout_secs: 45,
    };
    timing.save(prefs);
    let waiting = Phase::Idle
        .ring(true)
        .stop(Duration::ZERO, WakeTiming::load(prefs));
    let Phase::Waiting(check) = waiting else {
        panic!("missing wake check")
    };
    check.store(prefs, Some(Uuid::from_u128(1)), Duration::ZERO, 10_000.);
    WakeTiming::default().save(prefs);

    // A new boot starts 100 seconds into the 15-minute wait.
    let restored =
        Phase::load_at(prefs, Some(Uuid::from_u128(2)), Duration::ZERO, 10_100.).unwrap();
    assert!(matches!(
        restored.advance(Duration::from_secs(799)),
        Phase::Waiting(_)
    ));
    let Phase::Checking(prompt) = restored.advance(Duration::from_secs(800)) else {
        panic!("wrong prompt time")
    };
    assert_eq!(prompt.remaining_seconds(Duration::from_secs(800)), 45);
    let expired = Duration::from_secs(845);
    let ringing = restored.advance(expired);
    assert!(ringing.is_ringing());
    ringing.persist_after(restored, prefs, expired);
    let resumed = Phase::load_at(prefs, Some(Uuid::from_u128(2)), expired, 10_945.).unwrap();
    assert_eq!(resumed, ringing);
    assert!(matches!(resumed.stop(expired, timing), Phase::Waiting(_)));
}

#[test]
fn restoring_a_wall_deadline_pins_it_to_the_current_boot() {
    let directory = tempfile::tempdir().unwrap();
    let prefs = &support::preferences(directory.path());
    let date = NSDate::dateWithTimeIntervalSince1970(10_180.);
    unsafe {
        prefs.setObject_forKey(Some(&date), ns_string!("wakeCheckAt"));
    }
    let boot = Some(Uuid::from_u128(17));
    let next_boot = Some(Uuid::from_u128(18));
    let load = |boot, seconds, wall| {
        Phase::load_at(prefs, boot, Duration::from_secs(seconds), wall).unwrap()
    };
    let first = load(boot, 0, 10_000.);
    assert_eq!(load(boot, 60, 6_460.), first);
    let restored = load(next_boot, 10, 10_245.);
    let Phase::Checking(check) = restored else {
        panic!("missing prompt")
    };
    assert_eq!(check.remaining_seconds(Duration::from_secs(10)), 25);
    assert!(load(next_boot, 35, 7_000.).is_ringing());
    assert!(load(boot, 0, 11_000.).is_ringing());
}
