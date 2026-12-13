//! The in-memory double pinned to the Redis behaviour the crate relies on. A smoke tool outside
//! the crate runs the same commands on a real server and compares the answers.

use std::time::Duration;

use legit_streams::{Clock, EntryId, Error, GroupBacklog, LostLease, MemoryStreams, Renewal, Streams, Waiting};

use crate::support::START_MS;

const S: &str = "tasks";
const G: &str = "workers";

fn double() -> (MemoryStreams, Clock) {
    let clock = Clock::manual(START_MS);
    (MemoryStreams::with_clock(clock.clone()), clock)
}

fn add(streams: &MemoryStreams, value: &str) -> EntryId {
    streams.xadd(S, &[(b"k".as_slice(), value.as_bytes())]).expect("xadd")
}

#[test]
fn ids_are_the_clocks_milliseconds_with_a_sequence_within_one() {
    let (streams, clock) = double();
    assert_eq!(add(&streams, "a"), EntryId::new(START_MS, 0));
    assert_eq!(add(&streams, "b"), EntryId::new(START_MS, 1));
    clock.advance(Duration::from_millis(7));
    assert_eq!(add(&streams, "c"), EntryId::new(START_MS + 7, 0));
    let empty: &[(&[u8], &[u8])] = &[];
    assert!(
        matches!(streams.xadd(S, empty), Err(Error::Redis(_))),
        "XADD needs a field"
    );
}

#[test]
fn a_group_reads_from_the_start_and_each_entry_once() {
    let (streams, _) = double();
    let first = add(&streams, "a");
    assert!(matches!(
        streams.xreadgroup(S, G, "c", 1, None),
        Err(Error::NoGroup { .. })
    ));
    assert_eq!(streams.xgroup_create(S, G), Ok(true));
    assert_eq!(streams.xgroup_create(S, G), Ok(false));
    let second = add(&streams, "b");
    let read = streams.xreadgroup(S, G, "c1", 1, None).expect("read");
    assert_eq!(read.iter().map(|entry| entry.id).collect::<Vec<_>>(), [first]);
    let read = streams.xreadgroup(S, G, "c2", 0, None).expect("read");
    assert_eq!(
        read.iter().map(|entry| entry.id).collect::<Vec<_>>(),
        [second],
        "COUNT 0 reads every entry"
    );
    assert!(streams.xreadgroup(S, G, "c1", 10, None).expect("read").is_empty());
    assert_eq!(streams.xgroup_create("new", G), Ok(true));
    assert_eq!(streams.xlen("new"), Ok(0), "MKSTREAM makes an empty stream");
}

#[test]
fn the_pending_list_records_owner_idle_time_and_deliveries() {
    let (streams, clock) = double();
    streams.xgroup_create(S, G).expect("group");
    let id = add(&streams, "a");
    streams.xreadgroup(S, G, "c1", 1, None).expect("read");
    clock.advance(Duration::from_millis(1_500));
    let pending = streams.xpending_entry(S, G, id).expect("xpending").expect("pending");
    assert_eq!(
        (pending.consumer.as_str(), pending.idle, pending.deliveries),
        ("c1", Duration::from_millis(1_500), 1)
    );
    assert_eq!(streams.xpending_entry(S, G, EntryId::new(1, 0)), Ok(None));
    assert!(matches!(
        streams.xpending_entry(S, "other", id),
        Err(Error::NoGroup { .. })
    ));
    assert_eq!(streams.xpending_consumer(S, G, "c1", 10).expect("xpending").len(), 1);
    assert!(streams.xpending_consumer(S, G, "c2", 10).expect("xpending").is_empty());
}

#[test]
fn autoclaim_takes_idle_entries_and_counts_a_delivery() {
    let (streams, clock) = double();
    streams.xgroup_create(S, G).expect("group");
    let old = add(&streams, "a");
    streams.xreadgroup(S, G, "c1", 1, None).expect("read");
    clock.advance(Duration::from_secs(10));
    let fresh = add(&streams, "b");
    streams.xreadgroup(S, G, "c1", 1, None).expect("read");

    let claim = streams
        .xautoclaim(S, G, "c2", Duration::from_secs(5), EntryId::ZERO, 10)
        .expect("claim");
    assert_eq!(claim.claimed.iter().map(|entry| entry.id).collect::<Vec<_>>(), [old]);
    assert_eq!(claim.claimed[0].field("k"), Some(&b"a"[..]));
    assert_eq!(claim.next, EntryId::ZERO, "the whole list was scanned");
    let pending = streams.xpending_entry(S, G, old).expect("xpending").expect("pending");
    assert_eq!(
        (pending.consumer.as_str(), pending.idle, pending.deliveries),
        ("c2", Duration::ZERO, 2)
    );
    assert_eq!(
        streams
            .xpending_entry(S, G, fresh)
            .expect("xpending")
            .map(|p| p.consumer),
        Some("c1".to_owned())
    );
}

#[test]
fn autoclaim_drops_deleted_entries_from_the_pending_list_and_reports_them() {
    let (streams, _) = double();
    streams.xgroup_create(S, G).expect("group");
    let gone = add(&streams, "a");
    let kept = add(&streams, "b");
    streams.xreadgroup(S, G, "c1", 2, None).expect("read");
    streams.xdel(S, &[gone]).expect("xdel");
    // A deleted entry is dropped even when it isn't idle, and counts toward COUNT...
    let claim = streams
        .xautoclaim(S, G, "c2", Duration::from_secs(60), EntryId::ZERO, 1)
        .expect("claim");
    assert_eq!(claim.deleted, [gone]);
    assert!(claim.claimed.is_empty());
    assert_eq!(claim.next, kept);
    assert_eq!(streams.xpending_entry(S, G, gone), Ok(None));
}

#[test]
fn autoclaim_examines_ten_entries_per_count_and_returns_a_cursor() {
    let (streams, _) = double();
    streams.xgroup_create(S, G).expect("group");
    let ids: Vec<EntryId> = (0..25).map(|n| add(&streams, &n.to_string())).collect();
    streams.xreadgroup(S, G, "c1", 0, None).expect("read");
    let claim = streams
        .xautoclaim(S, G, "c2", Duration::from_secs(60), EntryId::ZERO, 1)
        .expect("claim");
    assert!(claim.claimed.is_empty());
    assert_eq!(claim.next, ids[10]);
    let claim = streams
        .xautoclaim(S, G, "c2", Duration::from_secs(60), claim.next, 2)
        .expect("claim");
    assert_eq!(claim.next, EntryId::ZERO, "the last 15 fit in 20 attempts");
}

#[test]
fn xclaim_justid_renews_or_sets_idle_without_counting_a_delivery() {
    let (streams, clock) = double();
    streams.xgroup_create(S, G).expect("group");
    let id = add(&streams, "a");
    let gone = add(&streams, "b");
    streams.xreadgroup(S, G, "c1", 2, None).expect("read");
    streams.xdel(S, &[gone]).expect("xdel");
    clock.advance(Duration::from_secs(30));

    let claimed = streams
        .xclaim_justid(S, G, "c1", &[id, gone, EntryId::new(1, 0)], None)
        .expect("xclaim");
    assert_eq!(claimed, [id]);
    let pending = streams.xpending_entry(S, G, id).expect("xpending").expect("pending");
    assert_eq!((pending.idle, pending.deliveries), (Duration::ZERO, 1));
    assert_eq!(
        streams.xpending_entry(S, G, gone),
        Ok(None),
        "a deleted entry leaves the pending list"
    );

    streams
        .xclaim_justid(S, G, "c2", &[id], Some(Duration::from_secs(300)))
        .expect("xclaim");
    let pending = streams.xpending_entry(S, G, id).expect("xpending").expect("pending");
    assert_eq!(
        (pending.consumer.as_str(), pending.idle, pending.deliveries),
        ("c2", Duration::from_secs(300), 1)
    );
    assert!(matches!(
        streams.xclaim_justid(S, "other", "c", &[id], None),
        Err(Error::NoGroup { .. })
    ));
}

#[test]
fn a_renewal_restarts_the_owners_idle_time_and_nothing_else() {
    let (streams, clock) = double();
    streams.xgroup_create(S, G).expect("group");
    let [owned, claimed, acked, deleted] = ["a", "b", "c", "d"].map(|value| add(&streams, value));
    streams.xreadgroup(S, G, "c1", 0, None).expect("read");
    clock.advance(Duration::from_secs(30));

    assert_eq!(streams.renew_lease(S, G, "c1", owned), Ok(Renewal::Renewed));
    let pending = streams.xpending_entry(S, G, owned).expect("xpending").expect("pending");
    assert_eq!(
        (pending.consumer.as_str(), pending.idle, pending.deliveries),
        ("c1", Duration::ZERO, 1),
        "the idle time restarts; the owner and the delivery count don't change"
    );

    // Another consumer's renewal changes nothing...
    clock.advance(Duration::from_secs(5));
    assert_eq!(
        streams.renew_lease(S, G, "c2", owned),
        Ok(Renewal::Lost(LostLease::OtherConsumer))
    );
    let pending = streams.xpending_entry(S, G, owned).expect("xpending").expect("pending");
    assert_eq!(
        (pending.consumer.as_str(), pending.idle),
        ("c1", Duration::from_secs(5))
    );

    // ...nor does the old owner's, once another worker has claimed the entry.
    let claim = streams
        .xautoclaim(S, G, "c2", Duration::from_secs(30), claimed, 1)
        .expect("claim");
    assert_eq!(claim.claimed[0].id, claimed);
    clock.advance(Duration::from_secs(1));
    assert_eq!(
        streams.renew_lease(S, G, "c1", claimed),
        Ok(Renewal::Lost(LostLease::OtherConsumer))
    );
    let pending = streams
        .xpending_entry(S, G, claimed)
        .expect("xpending")
        .expect("pending");
    assert_eq!(
        (pending.consumer.as_str(), pending.idle, pending.deliveries),
        ("c2", Duration::from_secs(1), 2)
    );

    streams.xack(S, G, &[acked]).expect("xack");
    assert_eq!(
        streams.renew_lease(S, G, "c1", acked),
        Ok(Renewal::Lost(LostLease::NotPending))
    );
    streams.xdel(S, &[deleted]).expect("xdel");
    assert_eq!(
        streams.renew_lease(S, G, "c1", deleted),
        Ok(Renewal::Lost(LostLease::NotPending))
    );
    assert_eq!(
        streams.xpending_entry(S, G, deleted),
        Ok(None),
        "a deleted entry leaves the pending list"
    );
    assert!(matches!(
        streams.renew_lease(S, "other", "c1", owned),
        Err(Error::NoGroup { .. })
    ));
}

#[test]
fn a_release_sets_the_owners_idle_time_so_the_next_claim_takes_it() {
    let (streams, clock) = double();
    streams.xgroup_create(S, G).expect("group");
    let [released, claimed] = ["a", "b"].map(|value| add(&streams, value));
    streams.xreadgroup(S, G, "c1", 0, None).expect("read");
    let threshold = Duration::from_secs(300);

    assert_eq!(streams.release_lease(S, G, "c1", released, threshold), Ok(true));
    let pending = streams
        .xpending_entry(S, G, released)
        .expect("xpending")
        .expect("pending");
    assert_eq!(
        (pending.consumer.as_str(), pending.idle, pending.deliveries),
        ("c1", threshold, 1)
    );
    let claim = streams
        .xautoclaim(S, G, "c3", threshold, EntryId::ZERO, 1)
        .expect("claim");
    assert_eq!(claim.claimed[0].id, released, "the next claim takes it at once");

    // A late release, after another consumer claimed the entry, changes nothing...
    clock.advance(Duration::from_secs(10));
    streams
        .xclaim_justid(S, G, "c2", &[claimed], None)
        .expect("another consumer claims it");
    clock.advance(Duration::from_secs(1));
    assert_eq!(streams.release_lease(S, G, "c1", claimed, threshold), Ok(false));
    let pending = streams
        .xpending_entry(S, G, claimed)
        .expect("xpending")
        .expect("pending");
    assert_eq!(
        (pending.consumer.as_str(), pending.idle),
        ("c2", Duration::from_secs(1))
    );
    assert!(matches!(
        streams.release_lease(S, "other", "c1", claimed, threshold),
        Err(Error::NoGroup { .. })
    ));
}

#[test]
fn ack_delete_and_delconsumer_count_what_they_touch() {
    let (streams, _) = double();
    streams.xgroup_create(S, G).expect("group");
    let a = add(&streams, "a");
    let b = add(&streams, "b");
    streams.xreadgroup(S, G, "c1", 1, None).expect("read");
    streams.xreadgroup(S, G, "c2", 1, None).expect("read");
    assert_eq!(streams.xack(S, G, &[a, a, EntryId::new(1, 0)]), Ok(1));
    assert_eq!(streams.xack(S, "other", &[b]), Ok(0));
    assert_eq!(streams.xack("missing", G, &[b]), Ok(0));
    assert_eq!(streams.xdel(S, &[a, EntryId::new(1, 0)]), Ok(1));
    assert_eq!(streams.xdel("missing", &[a]), Ok(0));
    assert_eq!(streams.xgroup_delconsumer(S, G, "c2"), Ok(1));
    assert_eq!(streams.xgroup_delconsumer(S, G, "c2"), Ok(0));
    assert_eq!(
        streams.xpending_entry(S, G, b),
        Ok(None),
        "the consumer's entries go with it"
    );
    assert!(matches!(
        streams.xgroup_delconsumer(S, "other", "c1"),
        Err(Error::NoGroup { .. })
    ));
    streams.xack_xdel(S, G, &[b]).expect("xack_xdel");
    assert_eq!(streams.xlen(S), Ok(0));
}

#[test]
fn a_group_backlog_counts_the_pending_list_and_the_entries_not_yet_delivered() {
    let (streams, clock) = double();
    let backlog = |streams: &MemoryStreams| streams.group_backlog(S, G).expect("a backlog");
    assert!(
        matches!(streams.group_backlog(S, G), Err(Error::NoGroup { .. })),
        "no stream"
    );
    streams.xgroup_create(S, G).expect("group");
    assert_eq!(backlog(&streams), Some(GroupBacklog::new(0, Some(0)).with_length(0)));
    let ids: Vec<EntryId> = ["a", "b", "c", "d", "e"]
        .iter()
        .map(|value| add(&streams, value))
        .collect();
    assert_eq!(backlog(&streams), Some(GroupBacklog::new(0, Some(5)).with_length(5)));
    streams.xreadgroup(S, G, "c1", 2, None).expect("read");
    streams.xreadgroup(S, G, "c2", 1, None).expect("read");
    assert_eq!(backlog(&streams), Some(GroupBacklog::new(3, Some(2)).with_length(5)));
    streams.xack(S, G, &[ids[0]]).expect("ack");
    assert_eq!(backlog(&streams), Some(GroupBacklog::new(2, Some(2)).with_length(5)));
    // A claim moves an entry between consumers: the counts stay...
    clock.advance(Duration::from_secs(10));
    let claim = streams
        .xautoclaim(S, G, "c3", Duration::from_secs(5), EntryId::ZERO, 10)
        .expect("claim");
    assert_eq!(claim.claimed.len(), 2);
    assert_eq!(backlog(&streams), Some(GroupBacklog::new(2, Some(2)).with_length(5)));
    // ...deleting entries already delivered changes neither, only the length, and acknowledging and
    // deleting one changes the pending count too.
    streams.xdel(S, &[ids[0]]).expect("xdel");
    assert_eq!(backlog(&streams), Some(GroupBacklog::new(2, Some(2)).with_length(4)));
    streams.xack_xdel(S, G, &[ids[1]]).expect("xack_xdel");
    assert_eq!(backlog(&streams), Some(GroupBacklog::new(1, Some(2)).with_length(3)));
    // The double's lag is always known, so what waits is always exact.
    let read = backlog(&streams).expect("a group");
    assert_eq!(read.waiting(), Some(Waiting::Exact(2)));
    // Another group on the same stream has its own counts, and a missing one is `NoGroup`.
    streams.xgroup_create(S, "other").expect("group");
    assert_eq!(
        streams.group_backlog(S, "other").expect("a backlog"),
        Some(GroupBacklog::new(0, Some(3)).with_length(3))
    );
    assert!(matches!(
        streams.group_backlog(S, "missing"),
        Err(Error::NoGroup { .. })
    ));
}

#[test]
fn a_blocking_read_wakes_for_a_new_entry() {
    let (streams, clock) = double();
    streams.xgroup_create(S, G).expect("group");
    let reader = std::thread::spawn({
        let streams = streams.clone();
        move || streams.xreadgroup(S, G, "c", 1, Some(Duration::from_secs(60)))
    });
    std::thread::sleep(Duration::from_millis(20));
    let id = add(&streams, "a");
    let read = reader.join().expect("the reader ran").expect("read");
    assert_eq!(read[0].id, id);
    assert_eq!(clock.now_ms(), START_MS);
}

#[test]
fn the_double_shows_its_streams_but_never_their_contents() {
    let (streams, _) = double();
    add(&streams, "secret value");
    let shown = format!("{streams:?}");
    assert!(shown.contains("tasks"), "{shown}");
    assert!(!shown.contains("secret value"), "{shown}");
}

#[test]
fn the_largest_entry_id_overflows_nothing() {
    let largest = EntryId::new(u64::MAX, u64::MAX);
    // Reading after the largest id finds nothing...
    let (streams, _) = double();
    add(&streams, "a");
    assert_eq!(streams.xread(S, largest, 10, None), Ok(Vec::new()));

    // ...and a stream at the clock's end goes on in sequence.
    let clock = Clock::manual(u64::MAX);
    let streams = MemoryStreams::with_clock(clock);
    assert_eq!(add(&streams, "a"), EntryId::new(u64::MAX, 0));
    assert_eq!(add(&streams, "b"), EntryId::new(u64::MAX, 1));
    streams.xgroup_create(S, G).expect("group");
    assert_eq!(streams.xreadgroup(S, G, "c", 10, None).expect("read").len(), 2);
    assert_eq!(streams.xreadgroup(S, G, "c", 10, None), Ok(Vec::new()));
    let backlog = streams.group_backlog(S, G).expect("backlog").expect("the double tells");
    assert_eq!(backlog.waiting(), Some(Waiting::Exact(0)));
}

#[test]
fn a_destroyed_group_takes_its_pending_list_and_leaves_the_entries() {
    let (streams, _) = double();
    streams.xgroup_create(S, G).expect("group");
    let id = add(&streams, "a");
    streams.xreadgroup(S, G, "c", 1, None).expect("read");
    assert!(streams.xgroup_destroy(S, G));
    assert!(!streams.xgroup_destroy(S, G), "gone already");
    assert!(matches!(streams.xpending_entry(S, G, id), Err(Error::NoGroup { .. })));
    // Made again from the start, it delivers the entry again, as a first delivery...
    streams.xgroup_create(S, G).expect("group again");
    let again = streams.xreadgroup(S, G, "c", 1, None).expect("read");
    assert_eq!(again.iter().map(|entry| entry.id).collect::<Vec<_>>(), [id]);
    assert_eq!(
        streams.xpending_entry(S, G, id).expect("pending").map(|p| p.deliveries),
        Some(1)
    );
}
