//! The clocks: a manual one moves only when told, the system one only by itself.

use std::time::Duration;

use legit_streams::Clock;

#[test]
fn a_manual_clock_moves_only_when_advanced() {
    let clock = Clock::manual(5_000);
    assert!(clock.is_manual());
    std::thread::sleep(Duration::from_millis(5));
    assert_eq!(clock.now_ms(), 5_000);
    let start = clock.monotonic();
    clock.advance(Duration::from_millis(1_234));
    assert_eq!(clock.now_ms(), 6_234);
    assert_eq!(clock.monotonic() - start, Duration::from_millis(1_234));
    let shared = clock.clone();
    shared.advance(Duration::from_secs(1));
    assert_eq!(clock.now_ms(), 7_234, "clones share one time");
    clock.settle();
}

#[test]
fn the_system_clock_follows_real_time() {
    let clock = Clock::system();
    assert!(!clock.is_manual());
    let start = clock.monotonic();
    std::thread::sleep(Duration::from_millis(5));
    assert!(clock.monotonic() - start >= Duration::from_millis(5));
    clock.settle();
    assert!(format!("{clock:?}").contains("system"));
}

#[test]
#[should_panic(expected = "only a manual clock can be advanced")]
fn the_system_clock_cant_be_advanced() {
    Clock::system().advance(Duration::from_secs(1));
}
