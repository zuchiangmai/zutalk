//! The device audio callback and lock-free stat/watermark updates must never allocate.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Mutex;
use std::sync::atomic::{
    AtomicBool,
    Ordering::{Relaxed, SeqCst},
};
use zutalk_core::capture::audio::{Feed, offer};
use zutalk_core::rt::stats::Stats;
use zutalk_core::rt::water::Gauge;

struct Counting;

static ACTIVE: AtomicBool = AtomicBool::new(false);
static ALLOC_LOCK: Mutex<()> = Mutex::new(());

thread_local! {
    static ALLOCS: Cell<usize> = const { Cell::new(0) };
}

fn note_alloc() {
    if ACTIVE.load(Relaxed) {
        match ALLOCS.try_with(|n| n.set(n.get() + 1)) {
            Ok(()) | Err(_) => {}
        }
    }
}

fn thread_allocs() -> usize {
    ALLOCS.with(Cell::get)
}

struct ActiveGuard;

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        ACTIVE.store(false, SeqCst);
    }
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note_alloc();
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        note_alloc();
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        note_alloc();
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

fn assert_zero_allocs(what: &str, f: impl FnOnce()) {
    let before = thread_allocs();
    f();
    let added = thread_allocs() - before;
    assert_eq!(added, 0, "{what} allocated {added} time(s)");
}

#[test]
fn the_device_callback_allocates_nothing() {
    let _serial = ALLOC_LOCK.lock().expect("alloc lock");
    thread_allocs();
    ACTIVE.store(true, SeqCst);
    let _active = ActiveGuard;
    let before = thread_allocs();
    let probe = std::hint::black_box(vec![1u8; 64]);
    assert!(thread_allocs() > before, "counting allocator must observe heap allocations");
    drop(probe);

    let stats = Stats::new();
    let lost = stats.counter("capture.ring.lost_samples");
    let peak = stats.peak("tree.tasks");
    let spread = stats.spread("hub.turn_us");
    let gauge = Gauge::new();

    // 16 kHz mono: ring holds 32,000 samples (RING_MS = 2_000).
    let (mut ring, _feed) = Feed::new(16_000, 1, lost.clone()).expect("feed opens");
    let burst = [0.25f32; 320];

    // Normal path: callback fits into the ring without allocating.
    assert_zero_allocs("offer (normal)", || {
        offer(&mut ring, burst.iter().copied());
    });

    // Fill the remaining ring capacity (32,000 - 320 = 31,680 samples = 99 bursts).
    for _ in 0..99 {
        offer(&mut ring, burst.iter().copied());
    }

    // Full-ring path: callback drops samples and counts them atomically without allocating.
    assert_zero_allocs("offer (ring full)", || {
        offer(&mut ring, burst.iter().copied());
    });
    let counted = stats
        .tally()
        .counts
        .into_iter()
        .find(|r| r.name == "capture.ring.lost_samples")
        .map(|r| r.n);
    assert_eq!(counted, Some(320));

    // Lock-free stat and watermark updates must allocate nothing.
    assert_zero_allocs("Counter::add", || lost.add(1));
    assert_zero_allocs("Peak::set", || peak.set(7));
    assert_zero_allocs("Spread::note", || spread.note(42));
    assert_zero_allocs("Gauge::set", || gauge.set(1_200));
}
