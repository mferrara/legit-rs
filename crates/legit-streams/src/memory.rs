//! An in-memory double of the stream commands, for tests.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::ops::Bound;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crate::clock::{Clock, Signal};
use crate::entry::{AutoClaim, Entry, EntryId, GroupBacklog, LostLease, Pending, RawFields, Renewal};
use crate::error::{Error, Result};
use crate::streams::{Streams, expire_seconds};

/// The stream commands of [`Streams`] run in memory, with the semantics Redis 7 gives them, on a
/// [`Clock`] the test controls: entry ids, idle times and blocking reads follow its time, so lease
/// expiry, idle claims and delivery counts can be tested to the millisecond.
///
/// It implements exactly the commands the trait names, and keeps no trimming or persistence. A key
/// given an expiry with `EXPIRE` goes once the clock passes it, as Redis expires keys: every
/// command and inspection sees it gone. `XAUTOCLAIM` reports deleted entries the Redis 7 way. A
/// blocking read on a manual clock waits until an entry arrives or the test advances the clock
/// past its timeout.
///
/// The double is a cheap handle; clones share one set of streams.
///
/// ```
/// use std::time::Duration;
/// use legit_streams::{Clock, EntryId, MemoryStreams, Streams};
///
/// let clock = Clock::manual(1_000);
/// let streams = MemoryStreams::with_clock(clock.clone());
/// streams.xgroup_create("hash_tasks", "hash_workers")?;
/// let id = streams.xadd("hash_tasks", &[(b"task_id".as_slice(), b"app_1".as_slice())])?;
/// streams.xreadgroup("hash_tasks", "hash_workers", "a", 1, None)?;
///
/// clock.advance(Duration::from_secs(300));
/// let claim = streams.xautoclaim("hash_tasks", "hash_workers", "b", Duration::from_secs(300), EntryId::ZERO, 1)?;
/// assert_eq!(claim.claimed[0].id, id);
/// assert_eq!(streams.xpending_entry("hash_tasks", "hash_workers", id)?.map(|p| p.deliveries), Some(2));
/// # Ok::<(), legit_streams::Error>(())
/// ```
#[derive(Clone)]
pub struct MemoryStreams {
    inner: Arc<Inner>,
}

struct Inner {
    clock: Clock,
    state: Mutex<HashMap<String, Stream>>,
    added: Signal,
}

#[derive(Default)]
struct Stream {
    entries: BTreeMap<EntryId, RawFields>,
    last_id: EntryId,
    groups: HashMap<String, Group>,
    /// When the key goes, in milliseconds since the epoch on the double's clock.
    expires_at: Option<u64>,
}

#[derive(Default)]
struct Group {
    last_delivered: EntryId,
    pending: BTreeMap<EntryId, Nack>,
    consumers: BTreeSet<String>,
}

struct Nack {
    consumer: String,
    delivered_ms: u64,
    deliveries: u64,
}

impl MemoryStreams {
    /// An empty double on the system clock.
    ///
    /// ```
    /// use legit_streams::{MemoryStreams, Streams};
    ///
    /// assert_eq!(MemoryStreams::new().xlen("hash_tasks")?, 0);
    /// # Ok::<(), legit_streams::Error>(())
    /// ```
    #[must_use]
    pub fn new() -> Self {
        Self::with_clock(Clock::system())
    }

    /// An empty double on `clock`.
    ///
    /// ```
    /// use legit_streams::{Clock, MemoryStreams};
    ///
    /// let streams = MemoryStreams::with_clock(Clock::manual(0));
    /// assert!(streams.clock().is_manual());
    /// ```
    #[must_use]
    pub fn with_clock(clock: Clock) -> Self {
        let added = Signal::new(&clock);
        Self {
            inner: Arc::new(Inner {
                clock,
                state: Mutex::new(HashMap::new()),
                added,
            }),
        }
    }

    /// The clock the double runs on.
    ///
    /// ```
    /// use legit_streams::MemoryStreams;
    ///
    /// assert!(!MemoryStreams::new().clock().is_manual());
    /// ```
    #[must_use]
    pub fn clock(&self) -> &Clock {
        &self.inner.clock
    }

    /// Every entry of a stream, oldest first, as `XRANGE stream - +` gives them.
    ///
    /// ```
    /// use legit_streams::{MemoryStreams, Streams};
    ///
    /// let streams = MemoryStreams::new();
    /// streams.xadd("hash_tasks", &[(b"k".as_slice(), b"v".as_slice())])?;
    /// assert_eq!(streams.entries("hash_tasks")[0].field("k"), Some(&b"v"[..]));
    /// # Ok::<(), legit_streams::Error>(())
    /// ```
    #[must_use]
    pub fn entries(&self, stream: &str) -> Vec<Entry> {
        self.lock().get(stream).map_or_else(Vec::new, |stream| {
            stream
                .entries
                .iter()
                .map(|(id, fields)| Entry::new(*id, fields.clone()))
                .collect()
        })
    }

    /// A group's whole pending list, oldest first, as `XPENDING stream group - + <all>` gives it;
    /// empty when the group doesn't exist.
    ///
    /// ```
    /// use legit_streams::{MemoryStreams, Streams};
    ///
    /// let streams = MemoryStreams::new();
    /// streams.xgroup_create("hash_tasks", "hash_workers")?;
    /// streams.xadd("hash_tasks", &[(b"k".as_slice(), b"v".as_slice())])?;
    /// streams.xreadgroup("hash_tasks", "hash_workers", "c", 1, None)?;
    /// assert_eq!(streams.pending("hash_tasks", "hash_workers")[0].consumer, "c");
    /// # Ok::<(), legit_streams::Error>(())
    /// ```
    #[must_use]
    pub fn pending(&self, stream: &str, group: &str) -> Vec<Pending> {
        let now = self.inner.clock.now_ms();
        self.lock()
            .get(stream)
            .and_then(|stream| stream.groups.get(group))
            .map_or_else(Vec::new, |group| {
                group.pending.iter().map(|(id, nack)| pending(*id, nack, now)).collect()
            })
    }

    /// A group's consumers, in name order; empty when the group doesn't exist.
    ///
    /// ```
    /// use legit_streams::{MemoryStreams, Streams};
    ///
    /// let streams = MemoryStreams::new();
    /// streams.xgroup_create("hash_tasks", "hash_workers")?;
    /// streams.xreadgroup("hash_tasks", "hash_workers", "c", 1, None)?;
    /// assert_eq!(streams.consumers("hash_tasks", "hash_workers"), ["c"]);
    /// # Ok::<(), legit_streams::Error>(())
    /// ```
    #[must_use]
    pub fn consumers(&self, stream: &str, group: &str) -> Vec<String> {
        self.lock()
            .get(stream)
            .and_then(|stream| stream.groups.get(group))
            .map_or_else(Vec::new, |group| group.consumers.iter().cloned().collect())
    }

    /// Destroy a consumer group, as `XGROUP DESTROY` does: its pending list and its consumers go
    /// with it, the stream's entries stay, and a read blocked on the group returns `NOGROUP`.
    /// Returns whether the group existed. A helper for tests that stage an operator's action:
    /// [`Streams`] has no such command, since nothing in this crate destroys a group.
    ///
    /// ```
    /// use legit_streams::{Error, MemoryStreams, Streams};
    ///
    /// let streams = MemoryStreams::new();
    /// streams.xgroup_create("hash_tasks", "hash_workers")?;
    /// assert!(streams.xgroup_destroy("hash_tasks", "hash_workers"));
    /// let read = streams.xreadgroup("hash_tasks", "hash_workers", "c", 1, None);
    /// assert!(matches!(read, Err(Error::NoGroup { .. })));
    /// # Ok::<(), legit_streams::Error>(())
    /// ```
    pub fn xgroup_destroy(&self, stream: &str, group: &str) -> bool {
        let destroyed = self
            .lock()
            .get_mut(stream)
            .is_some_and(|stream| stream.groups.remove(group).is_some());
        if destroyed {
            self.inner.added.raise();
        }
        destroyed
    }

    /// How long until a key's expiry, or `None` when the key doesn't exist or has none, as `PTTL`
    /// tells it.
    ///
    /// ```
    /// use std::time::Duration;
    /// use legit_streams::{Clock, MemoryStreams, Streams};
    ///
    /// let clock = Clock::manual(0);
    /// let streams = MemoryStreams::with_clock(clock.clone());
    /// streams.xadd("results:app:hash:rpc:app_1", &[(b"k".as_slice(), b"v".as_slice())])?;
    /// assert_eq!(streams.ttl("results:app:hash:rpc:app_1"), None);
    /// streams.expire("results:app:hash:rpc:app_1", Duration::from_secs(60))?;
    /// clock.advance(Duration::from_secs(15));
    /// assert_eq!(streams.ttl("results:app:hash:rpc:app_1"), Some(Duration::from_secs(45)));
    /// # Ok::<(), legit_streams::Error>(())
    /// ```
    #[must_use]
    pub fn ttl(&self, key: &str) -> Option<Duration> {
        let now = self.inner.clock.now_ms();
        self.lock()
            .get(key)
            .and_then(|stream| stream.expires_at)
            .map(|at| Duration::from_millis(at.saturating_sub(now)))
    }

    /// The streams, without any key whose expiry the clock has passed.
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Stream>> {
        // Read before the lock: the clock's own lock is never taken inside this one...
        let now = self.inner.clock.now_ms();
        let mut streams = self.inner.state.lock().unwrap_or_else(PoisonError::into_inner);
        // Redis keeps a key until the time is past its expiry...
        streams.retain(|_, stream| stream.expires_at.is_none_or(|at| now <= at));
        streams
    }

    fn try_read_after(&self, stream: &str, after: EntryId, count: usize) -> Vec<Entry> {
        let limit = if count == 0 { usize::MAX } else { count };
        self.lock().get(stream).map_or_else(Vec::new, |stream| {
            stream
                .entries
                .range((Bound::Excluded(after), Bound::Unbounded))
                .take(limit)
                .map(|(id, fields)| Entry::new(*id, fields.clone()))
                .collect()
        })
    }

    /// The atomic step behind [`Streams::renew_lease`] and [`Streams::release_lease`]: under one
    /// hold of the lock, as Redis runs a script with no other command in between, check that the
    /// entry is pending for `consumer` and set the time it was last delivered.
    fn claim_if_owned(
        &self,
        stream: &str,
        group: &str,
        consumer: &str,
        id: EntryId,
        delivered_ms: u64,
    ) -> Result<Renewal> {
        let mut streams = self.lock();
        let (entries, group) = group_mut(&mut streams, stream, group)?;
        let Some(nack) = group.pending.get_mut(&id) else {
            return Ok(Renewal::Lost(LostLease::NotPending));
        };
        if nack.consumer != consumer {
            return Ok(Renewal::Lost(LostLease::OtherConsumer));
        }
        // `XCLAIM` of an entry deleted from the stream drops it from the pending list...
        if !entries.contains_key(&id) {
            group.pending.remove(&id);
            return Ok(Renewal::Lost(LostLease::NotPending));
        }
        nack.delivered_ms = delivered_ms;
        Ok(Renewal::Renewed)
    }

    fn try_read(&self, stream: &str, group: &str, consumer: &str, count: usize) -> Result<Vec<Entry>> {
        let now = self.inner.clock.now_ms();
        let mut streams = self.lock();
        let (entries, group) = group_mut(&mut streams, stream, group)?;
        group.consumers.insert(consumer.to_owned());
        let limit = if count == 0 { usize::MAX } else { count };
        let delivered: Vec<Entry> = entries
            .range((Bound::Excluded(group.last_delivered), Bound::Unbounded))
            .take(limit)
            .map(|(id, fields)| Entry::new(*id, fields.clone()))
            .collect();
        for entry in &delivered {
            group.last_delivered = entry.id;
            group.pending.insert(
                entry.id,
                Nack {
                    consumer: consumer.to_owned(),
                    delivered_ms: now,
                    deliveries: 1,
                },
            );
        }
        Ok(delivered)
    }
}

impl Default for MemoryStreams {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for MemoryStreams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let streams = self.lock();
        let mut names: Vec<&str> = streams.keys().map(String::as_str).collect();
        names.sort_unstable();
        f.debug_struct("MemoryStreams")
            .field("clock", &self.inner.clock)
            .field("streams", &names)
            .finish()
    }
}

impl Streams for MemoryStreams {
    fn xadd(&self, stream: &str, fields: &[(&[u8], &[u8])]) -> Result<EntryId> {
        if fields.is_empty() {
            return Err(Error::Redis(
                "ERR wrong number of arguments for 'xadd' command".to_owned(),
            ));
        }
        let now = self.inner.clock.now_ms();
        let id = {
            let mut streams = self.lock();
            let stream = streams.entry(stream.to_owned()).or_default();
            let last = stream.last_id;
            let id = if now > last.ms() {
                EntryId::new(now, 0)
            } else {
                next_after(last).ok_or_else(|| {
                    Error::Redis(
                        "ERR The stream has exhausted the last possible ID, unable to add more items".to_owned(),
                    )
                })?
            };
            stream.last_id = id;
            stream.entries.insert(
                id,
                fields
                    .iter()
                    .map(|(name, value)| (name.to_vec(), value.to_vec()))
                    .collect(),
            );
            id
        };
        self.inner.added.raise();
        Ok(id)
    }

    fn xlen(&self, stream: &str) -> Result<u64> {
        Ok(self.lock().get(stream).map_or(0, |stream| stream.entries.len() as u64))
    }

    fn xgroup_create(&self, stream: &str, group: &str) -> Result<bool> {
        let mut streams = self.lock();
        let stream = streams.entry(stream.to_owned()).or_default();
        if stream.groups.contains_key(group) {
            return Ok(false);
        }
        stream.groups.insert(group.to_owned(), Group::default());
        Ok(true)
    }

    fn xreadgroup(
        &self,
        stream: &str,
        group: &str,
        consumer: &str,
        count: usize,
        block: Option<Duration>,
    ) -> Result<Vec<Entry>> {
        let clock = &self.inner.clock;
        let deadline = block.map(|block| clock.monotonic().saturating_add(block.max(Duration::from_millis(1))));
        loop {
            let seen = self.inner.added.seen();
            let entries = self.try_read(stream, group, consumer, count)?;
            let Some(deadline) = deadline else { return Ok(entries) };
            if !entries.is_empty() || clock.monotonic() >= deadline {
                return Ok(entries);
            }
            clock.wait(Some((&self.inner.added, seen)), Some(deadline));
        }
    }

    fn xautoclaim(
        &self,
        stream: &str,
        group: &str,
        consumer: &str,
        min_idle: Duration,
        start: EntryId,
        count: usize,
    ) -> Result<AutoClaim> {
        let now = self.inner.clock.now_ms();
        let min_idle = u64::try_from(min_idle.as_millis()).unwrap_or(u64::MAX);
        let mut streams = self.lock();
        let (entries, group) = group_mut(&mut streams, stream, group)?;
        group.consumers.insert(consumer.to_owned());
        let ids: Vec<EntryId> = group.pending.range(start..).map(|(id, _)| *id).collect();
        let mut claim = AutoClaim::default();
        let mut left = count.max(1);
        let mut attempts = left.saturating_mul(10);
        let mut examined = 0;
        for id in &ids {
            if attempts == 0 || left == 0 {
                break;
            }
            attempts -= 1;
            examined += 1;
            let Some(fields) = entries.get(id) else {
                group.pending.remove(id);
                claim.deleted.push(*id);
                left -= 1;
                continue;
            };
            let Some(nack) = group.pending.get_mut(id) else {
                continue;
            };
            if now.saturating_sub(nack.delivered_ms) < min_idle {
                continue;
            }
            consumer.clone_into(&mut nack.consumer);
            nack.delivered_ms = now;
            nack.deliveries += 1;
            claim.claimed.push(Entry::new(*id, fields.clone()));
            left -= 1;
        }
        claim.next = ids.get(examined).copied().unwrap_or(EntryId::ZERO);
        Ok(claim)
    }

    fn xclaim_justid(
        &self,
        stream: &str,
        group: &str,
        consumer: &str,
        ids: &[EntryId],
        idle: Option<Duration>,
    ) -> Result<Vec<EntryId>> {
        let now = self.inner.clock.now_ms();
        let delivered_ms =
            now.saturating_sub(idle.map_or(0, |idle| u64::try_from(idle.as_millis()).unwrap_or(u64::MAX)));
        let mut streams = self.lock();
        let (entries, group) = group_mut(&mut streams, stream, group)?;
        group.consumers.insert(consumer.to_owned());
        let mut claimed = Vec::new();
        for id in ids {
            if !group.pending.contains_key(id) {
                continue;
            }
            if !entries.contains_key(id) {
                group.pending.remove(id);
                continue;
            }
            if let Some(nack) = group.pending.get_mut(id) {
                consumer.clone_into(&mut nack.consumer);
                nack.delivered_ms = delivered_ms;
                claimed.push(*id);
            }
        }
        Ok(claimed)
    }

    fn xpending_entry(&self, stream: &str, group: &str, id: EntryId) -> Result<Option<Pending>> {
        let now = self.inner.clock.now_ms();
        let mut streams = self.lock();
        let (_, group) = group_mut(&mut streams, stream, group)?;
        Ok(group.pending.get(&id).map(|nack| pending(id, nack, now)))
    }

    fn xpending_consumer(&self, stream: &str, group: &str, consumer: &str, count: usize) -> Result<Vec<Pending>> {
        let now = self.inner.clock.now_ms();
        let mut streams = self.lock();
        let (_, group) = group_mut(&mut streams, stream, group)?;
        Ok(group
            .pending
            .iter()
            .filter(|(_, nack)| nack.consumer == consumer)
            .take(count)
            .map(|(id, nack)| pending(*id, nack, now))
            .collect())
    }

    fn xack(&self, stream: &str, group: &str, ids: &[EntryId]) -> Result<u64> {
        let mut streams = self.lock();
        let Some(group) = streams.get_mut(stream).and_then(|stream| stream.groups.get_mut(group)) else {
            return Ok(0);
        };
        Ok(ids.iter().filter(|id| group.pending.remove(id).is_some()).count() as u64)
    }

    fn xdel(&self, stream: &str, ids: &[EntryId]) -> Result<u64> {
        let mut streams = self.lock();
        let Some(stream) = streams.get_mut(stream) else {
            return Ok(0);
        };
        Ok(ids.iter().filter(|id| stream.entries.remove(id).is_some()).count() as u64)
    }

    fn xgroup_delconsumer(&self, stream: &str, group: &str, consumer: &str) -> Result<u64> {
        let mut streams = self.lock();
        let (_, group) = group_mut(&mut streams, stream, group)?;
        if !group.consumers.remove(consumer) {
            return Ok(0);
        }
        let before = group.pending.len();
        group.pending.retain(|_, nack| nack.consumer != consumer);
        Ok((before - group.pending.len()) as u64)
    }

    fn renew_lease(&self, stream: &str, group: &str, consumer: &str, id: EntryId) -> Result<Renewal> {
        let now = self.inner.clock.now_ms();
        self.claim_if_owned(stream, group, consumer, id, now)
    }

    fn release_lease(&self, stream: &str, group: &str, consumer: &str, id: EntryId, idle: Duration) -> Result<bool> {
        let idle = u64::try_from(idle.as_millis()).unwrap_or(u64::MAX);
        let delivered_ms = self.inner.clock.now_ms().saturating_sub(idle);
        Ok(self
            .claim_if_owned(stream, group, consumer, id, delivered_ms)?
            .is_renewed())
    }

    fn xread(&self, stream: &str, after: EntryId, count: usize, block: Option<Duration>) -> Result<Vec<Entry>> {
        let clock = &self.inner.clock;
        let deadline = block.map(|block| clock.monotonic().saturating_add(block.max(Duration::from_millis(1))));
        loop {
            let seen = self.inner.added.seen();
            let entries = self.try_read_after(stream, after, count);
            let Some(deadline) = deadline else { return Ok(entries) };
            if !entries.is_empty() || clock.monotonic() >= deadline {
                return Ok(entries);
            }
            clock.wait(Some((&self.inner.added, seen)), Some(deadline));
        }
    }

    fn expire(&self, key: &str, ttl: Duration) -> Result<bool> {
        let seconds = expire_seconds(ttl);
        let now = self.inner.clock.now_ms();
        let mut streams = self.lock();
        if seconds == 0 {
            return Ok(streams.remove(key).is_some());
        }
        let Some(stream) = streams.get_mut(key) else {
            return Ok(false);
        };
        stream.expires_at = Some(now.saturating_add(seconds.saturating_mul(1_000)));
        Ok(true)
    }

    fn del(&self, keys: &[&str]) -> Result<u64> {
        let mut streams = self.lock();
        Ok(keys.iter().filter(|key| streams.remove(**key).is_some()).count() as u64)
    }

    /// Exact, where a server may not be: the lag is always known, as the number of entries after
    /// the group's last-delivered id, and the length is always set too, so a caller sees the shape
    /// a server gives when it reports no lag. Redis 7 and newer give the same lag until an `XDEL`
    /// leaves their count of entries read unknown, and then answer nil.
    fn group_backlog(&self, stream: &str, group: &str) -> Result<Option<GroupBacklog>> {
        let mut streams = self.lock();
        let (entries, group) = group_mut(&mut streams, stream, group)?;
        let lag = entries
            .range((Bound::Excluded(group.last_delivered), Bound::Unbounded))
            .count() as u64;
        let length = entries.len() as u64;
        Ok(Some(
            GroupBacklog::new(group.pending.len() as u64, Some(lag)).with_length(length),
        ))
    }
}

fn group_mut<'a>(
    streams: &'a mut HashMap<String, Stream>,
    stream: &str,
    group: &str,
) -> Result<(&'a BTreeMap<EntryId, RawFields>, &'a mut Group)> {
    let no_group = || Error::NoGroup {
        stream: stream.to_owned(),
        group: group.to_owned(),
    };
    let found = streams.get_mut(stream).ok_or_else(no_group)?;
    let group = found.groups.get_mut(group).ok_or_else(no_group)?;
    Ok((&found.entries, group))
}

fn pending(id: EntryId, nack: &Nack, now: u64) -> Pending {
    Pending {
        id,
        consumer: nack.consumer.clone(),
        idle: Duration::from_millis(now.saturating_sub(nack.delivered_ms)),
        deliveries: nack.deliveries,
    }
}

/// The smallest id after `id`, as Redis gives the next entry of a stream whose clock hasn't moved;
/// `None` after `18446744073709551615-18446744073709551615`, the largest.
const fn next_after(id: EntryId) -> Option<EntryId> {
    if id.seq() < u64::MAX {
        Some(EntryId::new(id.ms(), id.seq() + 1))
    } else if id.ms() < u64::MAX {
        Some(EntryId::new(id.ms() + 1, 0))
    } else {
        None
    }
}
