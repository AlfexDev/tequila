//! What Windows has moved out of the card's memory.
//!
//! When programs briefly want more of the card than it has, Windows puts some of it into ordinary memory, where the card reads it over the bus,
//! and may leave it there once there is room again. DXGI's usage figure counts that as if it still lay on the card; Task Manager's GPU Process
//! Memory counter knows better.
//!
//! Adapted from Darner (trustno1-coder, GPL-3.0-or-later), commits dadeba34 and 8217d0a5.
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, Once};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::LUID;
use windows_sys::Win32::System::Performance::*;

use super::card;

/// How often the counters are read.
const EVERY: Duration = Duration::from_secs(3);
/// A missed reading must not count toward the time spent waiting for steady headroom.
const FRESH_FOR: Duration = EVERY.saturating_mul(2);

/// Less than this is not spoken of: the two answers it is the difference of are not from the same moment.
pub(crate) const WORTH_A_WORD: u64 = 64 << 20;

#[derive(Clone, Copy)]
pub(super) struct Sample {
    pub(super) bytes: u64,
    pub(super) at: Instant,
    pub(super) valid_since: Instant,
}

impl Sample {
    pub(super) fn fresh(self, now: Instant) -> bool {
        now.checked_duration_since(self.at).is_some_and(|age| age <= FRESH_FOR)
    }
}

static LAST: Mutex<Option<Sample>> = Mutex::new(None);
/// What the last reading that came to anything said, however long ago that was.
static KNOWN: AtomicU64 = AtomicU64::new(0);

/// A fresh estimate, or no estimate yet (or any more).
pub(super) fn sample() -> Option<Sample> {
    let last = *LAST.lock().unwrap_or_else(|e| e.into_inner());
    last.filter(|s| s.fresh(Instant::now()))
}

/// To be shown: an unavailable estimate is not shown as a positive amount. What decides by it takes [`known`].
pub(crate) fn bytes() -> u64 {
    sample().map_or(0, |s| s.bytes)
}

/// To decide by where more of the card's memory is taken: a reading that failed or is overdue does not say that Windows brought anything back, so the
/// last one holds until there is another. (Before the first: nothing, as where nobody can tell.)
pub(super) fn known() -> u64 {
    KNOWN.load(Relaxed)
}

/// Takes a reading (`None`: it failed) for all who ask.
fn publish(last: &Mutex<Option<Sample>>, known: &AtomicU64, at: Instant, bytes: Option<u64>) {
    let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
    *last = updated(*last, at, bytes);
    if let Some(bytes) = bytes {
        known.store(bytes, Relaxed);
    }
}

fn updated(last: Option<Sample>, at: Instant, bytes: Option<u64>) -> Option<Sample> {
    Some(Sample {
        bytes: bytes?,
        at,
        valid_since: last.filter(|s| s.fresh(at)).map_or(at, |s| s.valid_since),
    })
}

/// Looks at it from now on, on a thread of its own: Windows takes its time with its counters. (Wine has none of them.)
pub(super) fn begin(card: LUID) {
    static BEGUN: Once = Once::new();
    BEGUN.call_once(|| {
        if !crate::panels::f1::base::rig::on_wine() {
            let _ = std::thread::Builder::new().name("pc-strayed".into()).spawn(move || watch(card));
        }
    });
}

fn watch(luid: LUID) {
    let (mut counter, mut usual) = (None, None);
    loop {
        std::thread::sleep(EVERY);
        if counter.is_none() {
            counter = Counter::of(luid);
        }
        let at = Instant::now();
        let shared = counter.as_ref().and_then(Counter::read);
        if shared.is_none() {
            // A failed query can no longer make progress: try opening a fresh one next time.
            counter = None;
        }
        let bytes = shared.zip(card::memory()).map(|(shared, [_, _, beside])| outside(shared, beside, &mut usual));
        publish(&LAST, &KNOWN, at, bytes);
    }
}

/// The counter has `shared`, DXGI `beside`. A little more is always there, for what is none of ours to place: the least there ever was.
fn outside(shared: u64, beside: u64, usual: &mut Option<u64>) -> u64 {
    let more = shared.saturating_sub(beside);
    let least = usual.map_or(more, |u| u.min(more));
    *usual = Some(least);
    more - least
}

/// `\GPU Process Memory(..)\Shared Usage` of this process. Its query is closed with it.
struct Counter {
    query: PDH_HQUERY,
    counter: PDH_HCOUNTER,
}

impl Counter {
    fn of(card: LUID) -> Option<Counter> {
        let path = format!(
            "\\GPU Process Memory(pid_{}_luid_0x{:08X}_0x{:08X}_phys_0)\\Shared Usage\0",
            std::process::id(),
            card.HighPart,
            card.LowPart
        );
        let path: Vec<u16> = path.encode_utf16().collect();
        let mut it = Counter { query: std::ptr::null_mut(), counter: std::ptr::null_mut() };
        // SAFETY: room for both handles, and a null-terminated UTF-16 string.
        unsafe {
            if PdhOpenQueryW(std::ptr::null(), 0, &mut it.query) != 0 {
                return None;
            }
            (PdhAddEnglishCounterW(it.query, path.as_ptr(), 0, &mut it.counter) == 0).then_some(())?;
        }
        it.read().map(|_| it)
    }

    fn read(&self) -> Option<u64> {
        let mut value = PDH_FMT_COUNTERVALUE::default();
        // SAFETY: the query's own counter, and room for the value, asked for as a large integer.
        unsafe {
            let good = PdhCollectQueryData(self.query) == 0
                && PdhGetFormattedCounterValue(self.counter, PDH_FMT_LARGE, std::ptr::null_mut(), &mut value) == 0
                && value.CStatus <= 1;
            good.then(|| counter_bytes(value.Anonymous.largeValue)).flatten()
        }
    }
}

fn counter_bytes(value: i64) -> Option<u64> {
    u64::try_from(value).ok()
}

impl Drop for Counter {
    fn drop(&mut self) {
        if !self.query.is_null() {
            // SAFETY: opened above, and nobody has it any more.
            unsafe { PdhCloseQuery(self.query) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testgpu::Gpu;
    use super::*;

    #[test]
    fn what_is_always_there_does_not_count() {
        let mut usual = None;
        let seen = [(1748, 1720), (1717, 1689), (2607, 1745), (1773, 1745)].map(|(shared, beside)| outside(shared, beside, &mut usual));
        assert_eq!(seen, [0, 0, 834, 0]);
    }

    #[test]
    fn a_reading_expires_after_two_periods_and_failure_breaks_continuity() {
        let start = Instant::now();
        let first = updated(None, start, Some(100)).unwrap();
        assert!(first.fresh(start + FRESH_FOR));
        assert!(!first.fresh(start + FRESH_FOR + Duration::from_millis(1)));
        let later = start + EVERY;
        let next = updated(Some(first), later, Some(120)).unwrap();
        assert_eq!(next.valid_since, start);
        assert_eq!(next.bytes, 120);
        assert!(updated(Some(next), later + EVERY, None).is_none());
        let retry = updated(None, later + EVERY * 2, Some(130)).unwrap();
        assert_eq!(retry.valid_since, later + EVERY * 2);
        let expired = later + FRESH_FOR + Duration::from_millis(1);
        let after_gap = updated(Some(next), expired, Some(140)).unwrap();
        assert_eq!(after_gap.valid_since, expired);
    }

    #[test]
    fn a_failed_reading_leaves_what_was_known() {
        let (last, known, start) = (Mutex::new(None), AtomicU64::new(0), Instant::now());
        let away = 2 * WORTH_A_WORD;
        publish(&last, &known, start, Some(away));
        assert_eq!(known.load(Relaxed), away);
        // No sample any more, but nobody said that it is back on the card.
        publish(&last, &known, start + EVERY, None);
        assert!(last.lock().unwrap().is_none());
        assert_eq!(known.load(Relaxed), away);
        // An overdue one likewise.
        publish(&last, &known, start + EVERY * 2, Some(away));
        assert!(!last.lock().unwrap().unwrap().fresh(start + EVERY * 9));
        assert_eq!(known.load(Relaxed), away);
        // Only a reading that says so ends it.
        publish(&last, &known, start + EVERY * 10, Some(0));
        assert_eq!(known.load(Relaxed), 0);
    }

    #[test]
    fn a_negative_counter_is_not_a_zero_reading() {
        assert_eq!(counter_bytes(-1), None);
        assert_eq!(counter_bytes(0), Some(0));
        assert_eq!(counter_bytes(123), Some(123));
    }

    #[test]
    fn windows_knows_what_this_process_has() {
        let Some(gpu) = Gpu::get() else { return };
        // SAFETY: a plain question.
        let luid = unsafe { gpu.device.GetAdapterLuid() };
        let counter = Counter::of(luid).expect("the counter of this process");
        println!("{} MiB of the PC's memory for the card", counter.read().expect("its value") >> 20);
    }
}
