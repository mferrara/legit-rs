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

#[test]
fn a_manual_clock_moves_past_a_deadline_between_two_milliseconds() {
    use legit_streams::{MemoryStreams, Streams};

    // A read blocking 1.5 ms waits for a deadline half a millisecond past a whole one...
    let clock = Clock::manual(5_000);
    let streams = MemoryStreams::with_clock(clock.clone());
    let reading = std::thread::spawn({
        move || {
            streams.xread(
                "tasks",
                legit_streams::EntryId::ZERO,
                1,
                Some(Duration::from_micros(1_500)),
            )
        }
    });
    std::thread::sleep(Duration::from_millis(20));
    // ...which `advance` once rounded down to where the time already was, and looped for ever.
    let advancing = std::thread::spawn({
        let clock = clock.clone();
        move || clock.advance(Duration::from_millis(10))
    });
    let started = std::time::Instant::now();
    while !advancing.is_finished() {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "advance spun on the deadline"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    advancing.join().expect("advance returned");
    assert_eq!(clock.now_ms(), 5_010);
    assert_eq!(reading.join().expect("the read returned"), Ok(Vec::new()));
}
