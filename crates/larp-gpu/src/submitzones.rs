//! The submit path's zones in the profiler (builds that are its client,
//! `larp_tracy::ON`; nothing otherwise): the title's queue calls and
//! present, the frame event wait, the layer's places around a submission
//! ([`enter`]), the stages of a submission one after another inside it
//! ([`submission`], [`to`]), and the waits and host calls inside those
//! ([`within`], [`host`]).
//!
//! A place entered is a zone until its guard goes; a stage is a zone from
//! its [`to`] until the next one or the end of the place it is in. A place
//! entered inside a stage is a zone inside the stage's, its own stages end
//! with it, and the stage goes on after it: zones end in the order they
//! began.
//! A reader of the trace finds the frames by "the title's present".

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;
use larp_tracy::Zone;

/// A place or stage that has a zone.
#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum Place {
    // `Host::submit`, stage by stage.
    /// Waiting for the submission lock.
    Lock = 0,
    /// `plan_card_order`.
    Plan = 1,
    /// `late_blocked` and the settle or wait it asks for.
    Blocked = 2,
    /// The sweep, with the settle made for it.
    Sweep = 3,
    /// `make_waiting`, `shadow::preparing`.
    Begin = 4,
    /// The one write-watch asking, its rechecks and the settles they ask for.
    AskOnce = 5,
    /// `run_deferred` of each list (with its planned fills' wait).
    Steps = 6,
    /// `prelude` of each list.
    Preludes = 7,
    /// `Batch::flush`.
    Flush = 8,
    /// `ask_once_end`, `take_snapshots`, the settle for card results.
    Snapshots = 9,
    PiecesSend = 10,
    TextureSend = 11,
    SmallSend = 12,
    CardBefore = 13,
    /// The host's `ExecuteCommandLists` of the lists, its `Signal`, the
    /// card clock's signal.
    Execute = 14,
    /// After the send: the ranges the flight declares, until the return.
    After = 15,
    /// A submission that is waited for: from its execute to the return.
    Sync = 16,
    // Outside `Host::submit`.
    /// The title's `ExecuteCommandLists`, outside what is below.
    Queue = 17,
    /// `execute_late` around its submission: joining the line of flights.
    Join = 18,
    /// `execute_late` after the join: the settle or wait it asks for
    /// (fewer than 256 lists in the air; bottom-of-pipe writes).
    Most = 19,
    /// `land`: landed flights' lists reset and kept.
    Land = 20,
    /// `queue::release_held`, outside the submissions it makes.
    Release = 21,
    /// The title's present, outside the above.
    Present = 22,
    /// The title's queue `Signal`.
    Signal = 23,
    /// The title's queue `Wait`.
    Wait = 24,
    /// The frame event wait (`frame::wait`, sleeping to the tick).
    FrameWait = 25,
    /// Sub-stages inside `small_and_heap_send` / `copy_send_refs` (under `LARP_CARD_TIMES`).
    SmallPlan = 26,
    SmallRecord = 27,
    SmallExec = 28,
    SmallLie = 29,
}

const PLACES: usize = 30;
const PLACE_NAMES: [&str; PLACES] = [
    "lock", "plan", "blocked", "sweep", "begin", "ask_once", "steps", "preludes",
    "flush", "snapshots", "pieces_send", "texture_send", "small_send", "card_before",
    "execute", "after", "sync", "queue", "join", "most", "land", "release", "present",
    "signal", "wait", "frame_wait",
    "small_plan", "small_record", "small_exec", "small_lie",
];

static PLACE_NS: [AtomicU64; PLACES] = [const { AtomicU64::new(0) }; PLACES];
static PLACE_CALLS: [AtomicU64; PLACES] = [const { AtomicU64::new(0) }; PLACES];

/// A wait or host call inside a place ([`within`]).
#[derive(Clone, Copy)]
pub(crate) enum Kind {
    /// Waiting for flights to land, or for the card.
    Landings,
    /// Waiting for the submission lock outside a submission.
    Lock,
    /// A host call of the layer's own: list resets and closes,
    /// `ExecuteCommandLists`, `UpdateTileMappings`, signals.
    Host,
}

thread_local! {
    /// The zone of the stage this thread is in.
    static STAGE: RefCell<Option<Zone>> = const { RefCell::new(None) };
    /// Under `LARP_CARD_TIMES`: single active `(Place, started)` timer on this thread.
    static TIMING: RefCell<Option<(Place, Instant)>> = const { RefCell::new(None) };
}

fn record_elapsed(place: Place, started: Instant, count_call: bool) {
    let idx = place as usize;
    PLACE_NS[idx].fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
    if count_call {
        PLACE_CALLS[idx].fetch_add(1, Relaxed);
    }
}

/// Switches the thread's single active timer to `next`, charging any elapsed time
/// on the previous timer before replacing it. Returns the interrupted `Place` (if any).
fn switch_timing(next: Option<Place>, count_prev_call: bool) -> Option<Place> {
    let now = Instant::now();
    let prev = TIMING.with(|t| t.replace(next.map(|p| (p, now))));
    if let Some((place, started)) = prev {
        record_elapsed(place, started, count_prev_call);
        Some(place)
    } else {
        None
    }
}

/// Logs per-stage CPU times when `LARP_CARD_TIMES` is active.
pub(crate) fn report(frames: f64) {
    let mut parts: Vec<(f64, String)> = Vec::new();
    for i in 0..PLACES {
        let ns = PLACE_NS[i].swap(0, Relaxed);
        let calls = PLACE_CALLS[i].swap(0, Relaxed);
        if calls > 0 {
            let ms = ns as f64 / 1e6 / frames;
            if ms >= 0.01 {
                parts.push((ms, format!("{} {:.2}ms ({:.1})", PLACE_NAMES[i], ms, calls as f64 / frames)));
            }
        }
    }
    if parts.is_empty() {
        return;
    }
    parts.sort_by(|a, b| b.0.total_cmp(&a.0));
    let text: Vec<String> = parts.into_iter().map(|(_, s)| s).collect();
    tracing::info!(
        "submit stages on CPU (LARP_CARD_TIMES), per frame over {frames:.0} frames: {}",
        text.join("; ")
    );
    crate::heapfeed::report_contention(frames);
    crate::descriptor::report_record_waits(frames);
    crate::shadow::report_barrier_scans(frames);
}

fn of(place: Place) -> Zone {
    use larp_tracy::location as at;
    if !larp_tracy::connected() {
        return Zone::off();
    }
    Zone::at(match place {
        Place::Lock => at!("submit: the submission lock"),
        Place::Plan => at!("submit: plan_card_order"),
        Place::Blocked => at!("submit: late_blocked"),
        Place::Sweep => at!("submit: sweep"),
        Place::Begin => at!("submit: make_waiting"),
        Place::AskOnce => at!("submit: the write-watch asking"),
        Place::Steps => at!("submit: steps (copies, refreshes, fills)"),
        Place::Preludes => at!("submit: preludes"),
        Place::Flush => at!("submit: flushes"),
        Place::Snapshots => at!("submit: snapshots"),
        Place::PiecesSend => at!("submit: pieces_send"),
        Place::TextureSend => at!("submit: texture_send"),
        Place::SmallSend => at!("submit: small_send"),
        Place::CardBefore => at!("submit: card_before"),
        Place::Execute => at!("submit: execute and signal"),
        Place::After => at!("submit: after the send"),
        Place::Sync => at!("submit: waited-for submission"),
        Place::Queue => at!("the title's ExecuteCommandLists"),
        Place::Join => at!("execute_late: join the line"),
        Place::Most => at!("execute_late: the wait under 256 lists"),
        Place::Land => at!("land: lists reset"),
        Place::Release => at!("release_held"),
        Place::Present => at!("the title's present"),
        Place::Signal => at!("the title's queue Signal"),
        Place::Wait => at!("the title's queue Wait"),
        Place::FrameWait => at!("frame event wait"),
        Place::SmallPlan => at!("small_send: copy_runs"),
        Place::SmallRecord => at!("small_send: CopyBufferRegion"),
        Place::SmallExec => at!("small_send: Close+Execute"),
        Place::SmallLie => at!("small_send: card_times lie()"),
    })
}

/// A place's zone and the stage it interrupts, until the guard goes.
#[must_use]
pub(crate) struct Opened {
    zone: Option<Zone>,
    outer: Option<Zone>,
    /// Outer place paused when this scope was entered (resumed on drop).
    outer_place: Option<Place>,
    timing_active: bool,
}

/// In `place` until the guard goes.
pub(crate) fn enter(place: Place) -> Opened {
    let timing_active = crate::cardzones::times();
    let outer_place = if timing_active { switch_timing(Some(place), false) } else { None };
    if !larp_tracy::ON {
        return Opened { zone: None, outer: None, outer_place, timing_active };
    }
    let zone = of(place);
    let outer = STAGE.with(|s| s.take());
    Opened { zone: Some(zone), outer, outer_place, timing_active }
}

/// `Host::submit` until the guard goes: its first stage is the lock.
pub(crate) fn submission() -> Opened {
    let timing_active = crate::cardzones::times();
    let outer_place = if timing_active { switch_timing(Some(Place::Lock), false) } else { None };
    if !larp_tracy::ON {
        return Opened { zone: None, outer: None, outer_place, timing_active };
    }
    let zone = larp_tracy::zone!("submission");
    let outer = STAGE.with(|s| s.replace(Some(of(Place::Lock))));
    Opened { zone: Some(zone), outer, outer_place, timing_active }
}

impl Drop for Opened {
    fn drop(&mut self) {
        if self.timing_active {
            // Finish the active inner stage (counting its call) and resume any paused outer stage.
            switch_timing(self.outer_place.take(), true);
        }
        if !larp_tracy::ON {
            return;
        }
        // Its last stage, then itself, then the stage it interrupted
        // goes on: zones end in the order they began.
        drop(STAGE.with(|s| s.take()));
        drop(self.zone.take());
        let outer = self.outer.take();
        STAGE.with(|s| *s.borrow_mut() = outer);
    }
}

/// The next stage of a submission (or the next part of a place).
pub(crate) fn to(place: Place) {
    if crate::cardzones::times() {
        switch_timing(Some(place), true);
    }
    if !larp_tracy::ON {
        return;
    }
    drop(STAGE.with(|s| s.take()));
    let next = of(place);
    STAGE.with(|s| *s.borrow_mut() = Some(next));
}

/// A wait or host call, a zone until it goes.
pub(crate) fn within(kind: Kind) -> Zone {
    use larp_tracy::location as at;
    if !larp_tracy::connected() {
        return Zone::off();
    }
    Zone::at(match kind {
        Kind::Landings => at!("wait: landings or the card"),
        Kind::Lock => at!("wait: the submission lock"),
        Kind::Host => at!("host call"),
    })
}

/// `f`, a host call of the layer's own ([`Kind::Host`]).
pub(crate) fn host<R>(f: impl FnOnce() -> R) -> R {
    let _host = within(Kind::Host);
    f()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_switch_timing_is_exclusive_and_preserves_prefix() {
        for i in 0..PLACES {
            PLACE_NS[i].store(0, Relaxed);
            PLACE_CALLS[i].store(0, Relaxed);
        }
        TIMING.with(|t| *t.borrow_mut() = None);

        // Simulate Queue -> Join -> Lock -> Plan -> return (all exclusive, no double-count).
        let outer_q = switch_timing(Some(Place::Queue), false);
        assert!(outer_q.is_none());
        let outer_j = switch_timing(Some(Place::Join), false);
        assert!(matches!(outer_j, Some(Place::Queue)));
        let outer_l = switch_timing(Some(Place::Lock), false);
        assert!(matches!(outer_l, Some(Place::Join)));
        switch_timing(Some(Place::Plan), true);
        // Drop submission (Plan finishes, resumes Join).
        switch_timing(outer_l, true);
        // Drop Join (Join finishes, resumes Queue).
        switch_timing(outer_j, true);
        // Drop Queue (Queue finishes, active becomes None).
        switch_timing(outer_q, true);

        assert!(TIMING.with(|t| t.borrow().is_none()));
        assert_eq!(PLACE_CALLS[Place::Lock as usize].load(Relaxed), 1);
        assert_eq!(PLACE_CALLS[Place::Plan as usize].load(Relaxed), 1);
        assert_eq!(PLACE_CALLS[Place::Join as usize].load(Relaxed), 1);
        assert_eq!(PLACE_CALLS[Place::Queue as usize].load(Relaxed), 1);
    }
}
