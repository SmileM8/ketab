//! Tile scheduling: pages are cut into fixed 256 px tiles rendered on worker
//! threads at power-of-sqrt(2) zoom steps. Only the visible tiles are rendered,
//! so panning and zooming stay fast even on a slow machine.
//!
//! Concurrency design
//! ------------------
//! All shared scheduling state lives behind one mutex, paired with a
//! `Condvar`. A key is owned by at most one job at a time - either waiting in
//! the queue or being rendered by a worker - and `Sched::keys` records *which*
//! job (by a unique serial number) owns it.
//!
//!  * `reserve` checks for duplicates and claims the key under the same lock
//!    that later queues the job, so two requests for one key can never both be
//!    queued (the old code checked and inserted under two different locks).
//!  * A finishing worker releases the key only if the map still points at its
//!    own serial. A slow render of an older request therefore cannot erase the
//!    marker of a newer request for the same key, and after `clear()` old
//!    workers can never touch new markers.
//!  * `clear_pending` empties only the queue; jobs already picked up by workers
//!    keep running and still deliver their tiles, which the viewer uses as
//!    fallback while the new zoom level renders.

use crate::book::Document;
use crate::raster::{Canvas, Rect};
use crate::theme::RenderStyle;
use std::collections::{HashMap, VecDeque};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

pub const TILE_PX: u32 = 256;
/// Upper bound on queued (not yet started) jobs. When the queue is full the
/// oldest queued request is dropped; jobs already being rendered are never
/// cancelled by a new request.
const MAX_QUEUE: usize = 512;
/// Completions handed to the UI per `poll()` call, so a burst of finished
/// tiles does not stall one frame for too long.
const POLL_BATCH: usize = 64;
const MAX_WORKERS: usize = 8;
/// 2 MiB is plenty for the recursive path flatteners and keeps eight workers
/// affordable on machines with little RAM.
const WORKER_STACK: usize = 2 << 20;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct TileKey {
    /// Document generation. Opening another file bumps this, so tiles that
    /// were still rendering for the previous file can never be shown for the
    /// new one.
    pub epoch: u64,
    pub page: u32,
    /// Device pixels per page unit in Q16.16 fixed point. Tiles are rendered
    /// at effectively this exact scale so a texture maps 1:1 onto the screen;
    /// the high precision prevents later tiles drifting off the pixel grid.
    pub scale_q: u32,
    pub tx: u16,
    pub ty: u16,
}

/// Quantize a device scale for the tile key to Q16.16 (1/65536 steps). The
/// residual relative error is below 2e-5, so even the far edge of a column or
/// page stays within a few thousandths of a pixel of exact 1:1 sampling.
pub fn quantize(device: f32) -> u32 {
    let device = if device.is_finite() { device } else { 1.0 };
    (device * 65536.0).round().clamp(1.0, (u32::MAX - 1) as f32) as u32
}

#[inline]
pub fn scale_of(q: u32) -> f32 {
    q as f32 / 65536.0
}

/// Tile size in page units for a given device scale.
#[inline]
#[allow(dead_code)]
pub fn tile_units(q: u32) -> f32 {
    TILE_PX as f32 / scale_of(q)
}

pub struct Done {
    pub key: TileKey,
    pub canvas: Option<Canvas>,
}

/// Everything a worker needs to render one tile. Scheduling metadata (key and
/// serial) is kept next to it by `Sched`, which keeps the scheduling logic
/// independent of `Document` and directly unit-testable.
struct Job {
    doc: Arc<Document>,
    rect: Rect,
    scale: f32,
    dw: usize,
    dh: usize,
    style: RenderStyle,
}

impl Job {
    fn render(&self, page: u32) -> Canvas {
        self.doc.render_tile_styled(
            page as usize,
            self.rect,
            self.scale,
            self.dw,
            self.dh,
            self.style,
        )
    }
}

/// Unique id of a job within one pool; never 0.
type Serial = u64;

/// Pure, single-threaded scheduling state. `Pool` wraps it in a mutex; the
/// unit tests below drive it directly with a dummy payload.
struct Sched<J> {
    /// Queued jobs in the order workers pick them up (index 0 is next).
    queue: VecDeque<(Serial, TileKey, J)>,
    /// Keys owned by a job - queued or currently rendering - mapped to that
    /// job's serial. `keys.len() == queue.len() + active`.
    keys: HashMap<TileKey, Serial>,
    next_serial: Serial,
    /// Jobs popped by a worker and not finished yet.
    active: usize,
    max_queue: usize,
    /// Set by `Pool::drop` so idle workers exit instead of waiting forever.
    shutdown: bool,
}

impl<J> Sched<J> {
    fn new(max_queue: usize) -> Self {
        Self {
            queue: VecDeque::new(),
            keys: HashMap::new(),
            next_serial: 1,
            active: 0,
            max_queue: max_queue.max(1),
            shutdown: false,
        }
    }

    /// Claim `key` for a new job. Returns `None` when the key is already owned
    /// (queued or rendering), which deduplicates requests atomically.
    fn reserve(&mut self, key: TileKey) -> Option<Serial> {
        if self.keys.contains_key(&key) {
            return None;
        }
        let serial = self.next_serial;
        // Serial 0 is never handed out. Wrapping back onto a still-owned serial
        // would need 2^64 jobs in one pool, which cannot happen in practice.
        self.next_serial = serial.wrapping_add(1).max(1);
        self.keys.insert(key, serial);
        Some(serial)
    }

    /// Queue a job previously reserved with `reserve`. Front jobs jump ahead of
    /// everything queued; back jobs go to the tail. When the queue is full the
    /// oldest queued request (smallest serial) is dropped and returned so the
    /// caller can release it outside the lock.
    fn push(&mut self, serial: Serial, key: TileKey, job: J, front: bool) -> Option<(TileKey, J)> {
        debug_assert_eq!(self.keys.get(&key), Some(&serial));
        let mut dropped = None;
        if self.queue.len() >= self.max_queue {
            // Serials increase monotonically, so the smallest serial is the
            // oldest queued request, wherever it sits in the deque.
            let oldest = self
                .queue
                .iter()
                .enumerate()
                .min_by_key(|(_, entry)| entry.0)
                .map(|(i, _)| i);
            if let Some(idx) = oldest {
                if let Some((dserial, dkey, djob)) = self.queue.remove(idx) {
                    if self.keys.get(&dkey) == Some(&dserial) {
                        self.keys.remove(&dkey);
                    }
                    dropped = Some((dkey, djob));
                }
            }
        }
        if front {
            self.queue.push_front((serial, key, job));
        } else {
            self.queue.push_back((serial, key, job));
        }
        dropped
    }

    /// Take the next job for a worker and count it as active.
    fn pop(&mut self) -> Option<(Serial, TileKey, J)> {
        let job = self.queue.pop_front()?;
        self.active += 1;
        Some(job)
    }

    /// Finish (or abandon) a job: release its key only if it still owns it.
    fn finish(&mut self, key: TileKey, serial: Serial) {
        // `saturating_sub` keeps a mistaken duplicate finish from wrapping the
        // counter; well-behaved workers finish exactly once per pop.
        self.active = self.active.saturating_sub(1);
        if self.keys.get(&key) == Some(&serial) {
            self.keys.remove(&key);
        }
    }

    /// Drop every queued job, leaving active jobs and their key markers alone.
    fn clear_pending(&mut self) -> Vec<(TileKey, J)> {
        let mut dropped = Vec::with_capacity(self.queue.len());
        for (serial, key, job) in self.queue.drain(..) {
            if self.keys.get(&key) == Some(&serial) {
                self.keys.remove(&key);
            }
            dropped.push((key, job));
        }
        dropped
    }

    /// Drop queued jobs and forget all key markers. Active jobs still finish
    /// and deliver their tiles, but they no longer own a key: a newer job for
    /// the same key keeps its marker when the old worker finishes.
    fn clear(&mut self) -> Vec<(TileKey, J)> {
        let dropped: Vec<(TileKey, J)> = self
            .queue
            .drain(..)
            .map(|(_, key, job)| (key, job))
            .collect();
        self.keys.clear();
        dropped
    }

    /// Jobs the viewer still has to wait for: queued plus actually rendering.
    fn pending(&self) -> usize {
        self.queue.len().saturating_add(self.active)
    }

    #[cfg(test)]
    fn queued_keys(&self) -> Vec<TileKey> {
        self.queue.iter().map(|(_, key, _)| *key).collect()
    }

    #[cfg(test)]
    fn owns(&self, key: &TileKey) -> bool {
        self.keys.contains_key(key)
    }

    #[cfg(test)]
    fn active(&self) -> usize {
        self.active
    }
}

pub struct Pool {
    shared: Arc<(Mutex<Sched<Job>>, Condvar)>,
    rx: Receiver<Done>,
}

/// Lock helper: a panic elsewhere while holding the scheduling lock must not
/// disable the pool, and the critical sections here cannot leave `Sched`
/// inconsistent (they only move values around).
fn lock_state<'a>(mutex: &'a Mutex<Sched<Job>>) -> MutexGuard<'a, Sched<Job>> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Worker main loop: wait for a job, render it without holding the lock, then
/// release the job's ownership and send the tile back to the UI thread.
fn worker_loop(shared: Arc<(Mutex<Sched<Job>>, Condvar)>, tx: Sender<Done>) {
    let (lock, cv) = &*shared;
    loop {
        let (serial, key, job) = {
            let mut state = lock_state(lock);
            loop {
                if state.shutdown {
                    return;
                }
                if let Some(job) = state.pop() {
                    break job;
                }
                state = match cv.wait(state) {
                    Ok(guard) => guard,
                    Err(poisoned) => poisoned.into_inner(),
                };
            }
        };
        // A panic while rendering one tile becomes "no tile" for that key, so a
        // single broken page cannot leak the active count or permanently kill a
        // worker. (Release builds use `panic = "abort"`, so this mainly makes
        // debug/test builds resilient.)
        let canvas = match catch_unwind(AssertUnwindSafe(|| job.render(key.page))) {
            Ok(canvas) => Some(canvas),
            Err(_) => {
                eprintln!("ketab: tile render failed (page {})", key.page as usize + 1);
                None
            }
        };
        // Release the job BEFORE sending the completion: a poll() that sees the
        // tile can rely on `pending()` already accounting for it.
        lock_state(lock).finish(key, serial);
        if tx.send(Done { key, canvas }).is_err() {
            // The viewer (receiver) is gone; nothing left to render for.
            return;
        }
    }
}

impl Pool {
    pub fn new(workers: usize) -> Pool {
        let shared = Arc::new((Mutex::new(Sched::new(MAX_QUEUE)), Condvar::new()));
        let (tx, rx) = channel::<Done>();
        for i in 0..workers.clamp(1, MAX_WORKERS) {
            let shared = shared.clone();
            let tx = tx.clone();
            let spawned = std::thread::Builder::new()
                .name(format!("ketab-render-{i}"))
                .stack_size(WORKER_STACK)
                .spawn(move || worker_loop(shared, tx));
            if let Err(e) = spawned {
                // Fewer workers just means less parallelism; at least one spawn
                // normally succeeds.
                eprintln!("ketab: could not spawn render worker {i}: {e}");
            }
        }
        // Only the workers keep senders alive, so the channel disconnects when
        // every worker has exited.
        drop(tx);
        Pool { shared, rx }
    }

    /// Ask for a tile covering `rect` (page units) at the key's device scale,
    /// rendered with the given theme style. The rectangle is expected to sit on
    /// whole device pixels, so the returned canvas has exactly the size of the
    /// screen area it will be drawn into.
    ///
    /// Requests for a key that is already queued or rendering are ignored: the
    /// job that owns it produces (or is about to produce) exactly that tile.
    /// Call `clear_pending` first to replace stale queued work immediately.
    pub fn request(
        &self,
        doc: &Arc<Document>,
        key: TileKey,
        rect: Rect,
        front: bool,
        style: RenderStyle,
    ) {
        // Reject empty and NaN rectangles before reserving a key, so a bad
        // request can never leave an orphaned marker behind.
        if !(rect.width() > 0.0 && rect.height() > 0.0) {
            return;
        }
        let scale = scale_of(key.scale_q);
        let dw = (((rect.x1 - rect.x0) * scale).round() as usize).clamp(1, TILE_PX as usize);
        let dh = (((rect.y1 - rect.y0) * scale).round() as usize).clamp(1, TILE_PX as usize);
        let job = Job {
            doc: doc.clone(),
            rect,
            scale,
            dw,
            dh,
            style,
        };
        let (lock, cv) = &*self.shared;
        let dropped = {
            let mut state = lock_state(lock);
            let Some(serial) = state.reserve(key) else {
                return;
            };
            state.push(serial, key, job, front)
        };
        // Dropping an evicted job may release the last reference to a Document;
        // do that outside the critical section.
        drop(dropped);
        cv.notify_one();
    }

    /// Collect finished tiles (at most one batch per call).
    pub fn poll(&self) -> Vec<Done> {
        let mut out = Vec::new();
        for _ in 0..POLL_BATCH {
            match self.rx.try_recv() {
                Ok(done) => out.push(done),
                Err(_) => break,
            }
        }
        out
    }

    /// Number of tiles the viewer is still waiting for: queued plus rendering.
    pub fn pending(&self) -> usize {
        let (lock, _) = &*self.shared;
        lock_state(lock).pending()
    }

    /// Cancel every *queued* (not yet started) job, e.g. when the zoom target
    /// changes. Active renders keep running and still deliver their tiles via
    /// `poll()` so the viewer can use them as fallback. Their keys stay owned
    /// until they finish, so they are not rendered twice.
    pub fn clear_pending(&self) {
        let (lock, _) = &*self.shared;
        let dropped = lock_state(lock).clear_pending();
        drop(dropped);
    }

    /// Forget everything queued or already delivered: clears the queue and all
    /// key markers. Jobs already being rendered still finish and send their
    /// tile (the viewer filters stale results by epoch), but they no longer own
    /// anything and cannot remove markers of newer requests.
    pub fn clear(&self) {
        let (lock, _) = &*self.shared;
        let dropped = lock_state(lock).clear();
        drop(dropped);
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        let (lock, cv) = &*self.shared;
        let dropped = {
            let mut state = lock_state(lock);
            state.shutdown = true;
            state.clear()
        };
        drop(dropped);
        cv.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(page: u32, tx: u16) -> TileKey {
        TileKey {
            epoch: 1,
            page,
            scale_q: quantize(1.0),
            tx,
            ty: 0,
        }
    }

    /// Reserve and queue in one step, mirroring `Pool::request`.
    fn enqueue(
        s: &mut Sched<u32>,
        k: TileKey,
        payload: u32,
        front: bool,
    ) -> Option<(TileKey, u32)> {
        let serial = s.reserve(k)?;
        s.push(serial, k, payload, front)
    }

    #[test]
    fn dedupe_covers_queued_and_active_jobs() {
        let mut s = Sched::<u32>::new(8);
        let a = key(1, 0);
        assert_eq!(enqueue(&mut s, a, 10, false), None);
        assert_eq!(s.pending(), 1);
        // A second request while queued is ignored, even as a front request.
        assert_eq!(enqueue(&mut s, a, 11, true), None);
        assert_eq!(s.pending(), 1);
        assert_eq!(s.queued_keys(), vec![a]);

        let (serial, k, payload) = s.pop().unwrap();
        assert_eq!((k, payload), (a, 10));
        assert_eq!((s.active(), s.pending()), (1, 1));
        // An active job still owns its key: no duplicate render.
        assert_eq!(enqueue(&mut s, a, 12, false), None);
        assert_eq!((s.active(), s.pending()), (1, 1));

        s.finish(k, serial);
        assert!(!s.owns(&a));
        assert_eq!((s.active(), s.pending()), (0, 0));
        // Once finished, the key can be requested again.
        assert_eq!(enqueue(&mut s, a, 13, false), None);
        assert_eq!(s.pending(), 1);
        assert_eq!(s.pop().unwrap().2, 13);
    }

    #[test]
    fn clear_pending_drops_only_queued_jobs() {
        let mut s = Sched::<u32>::new(8);
        let a = key(1, 0);
        let b = key(1, 1);
        let c = key(1, 2);
        enqueue(&mut s, a, 1, false);
        enqueue(&mut s, b, 2, false);
        enqueue(&mut s, c, 3, false);
        let (sa, ka, pa) = s.pop().unwrap(); // a is being rendered
        assert_eq!((ka, pa), (a, 1));

        let dropped = s.clear_pending();
        assert_eq!(dropped, vec![(b, 2), (c, 3)]);
        assert_eq!(s.pending(), 1, "only the active job remains");
        assert_eq!(s.active(), 1);
        assert!(s.queued_keys().is_empty());
        assert!(s.owns(&a), "active job keeps its key");
        assert!(
            !s.owns(&b) && !s.owns(&c),
            "queued keys are released immediately"
        );
        // A repeated clear_pending is a no-op that leaves the active job alone.
        assert!(s.clear_pending().is_empty());
        assert_eq!(s.pending(), 1);

        // Stale keys can be requested again right away (new serial).
        let sb = s.reserve(b).unwrap();
        assert_ne!(sb, sa);
        s.push(sb, b, 4, false);
        // The still-active job is deduplicated until it finishes.
        assert!(s.reserve(a).is_none());
        assert_eq!(s.pending(), 2);
    }

    #[test]
    fn old_active_worker_cannot_erase_new_marker_after_clear_pending() {
        let mut s = Sched::<u32>::new(8);
        let a = key(5, 3);
        enqueue(&mut s, a, 1, false);
        let (old_serial, old_key, _) = s.pop().unwrap();
        assert!(s.clear_pending().is_empty());
        // Re-request the same key while the old job is still active: it is
        // owned by the active job, so it is deduplicated...
        assert!(s.reserve(a).is_none());
        s.finish(old_key, old_serial);
        assert!(!s.owns(&a));
        assert_eq!(s.pending(), 0);
        // ...and becomes requestable the moment the old job finishes.
        let new_serial = s.reserve(a).unwrap();
        assert_ne!(new_serial, old_serial);
        s.push(new_serial, a, 2, false);

        // A stale duplicate finish from the old job must neither underflow the
        // active count nor remove the marker of the new job.
        s.finish(old_key, old_serial);
        assert_eq!(s.active(), 0);
        assert!(s.owns(&a));
        assert_eq!(s.pending(), 1);
        assert!(s.reserve(a).is_none());
    }

    #[test]
    fn finish_of_old_job_keeps_marker_of_new_job_same_key() {
        let mut s = Sched::<u32>::new(8);
        let a = key(6, 0);
        enqueue(&mut s, a, 1, false);
        let (old_serial, old_key, _) = s.pop().unwrap();
        // `clear` forgets the old marker while the old worker is still active.
        assert!(s.clear().is_empty());
        assert_eq!(s.active(), 1);
        assert_eq!(s.pending(), 1, "active job is still awaited for fallback");
        assert!(!s.owns(&a));

        // New job for the same key, queued while the old one is rendering.
        let new_serial = s.reserve(a).unwrap();
        assert_ne!(new_serial, old_serial);
        s.push(new_serial, a, 2, true);

        // Old worker finishes: its serial no longer matches the marker.
        s.finish(old_key, old_serial);
        assert!(s.owns(&a), "old worker must not erase the new job's marker");
        assert_eq!(s.pending(), 1);
        assert_eq!(s.active(), 0);
        assert!(s.reserve(a).is_none(), "new job still owns the key");

        let (serial, k, payload) = s.pop().unwrap();
        assert_eq!((serial, k, payload), (new_serial, a, 2));
        s.finish(k, serial);
        assert!(!s.owns(&a));
        assert_eq!(s.pending(), 0);
    }

    #[test]
    fn clear_keeps_active_jobs_counted() {
        let mut s = Sched::<u32>::new(8);
        let a = key(7, 0);
        let b = key(7, 1);
        enqueue(&mut s, a, 1, false);
        enqueue(&mut s, b, 2, false);
        let (sa, ka, _) = s.pop().unwrap();
        let dropped = s.clear();
        assert_eq!(dropped, vec![(b, 2)]);
        assert_eq!((s.active(), s.pending()), (1, 1));
        assert!(!s.owns(&a) && !s.owns(&b));
        // Both keys are requestable again, even while the old `a` is active.
        let sa2 = s.reserve(a).unwrap();
        let sb2 = s.reserve(b).unwrap();
        assert_ne!(sa2, sa);
        s.push(sa2, a, 3, false);
        s.push(sb2, b, 4, false);
        s.finish(ka, sa);
        assert!(s.owns(&a) && s.owns(&b));
        assert_eq!(s.pending(), 2);
        assert_eq!(s.active(), 0);
        // Clearing twice is harmless.
        assert_eq!(s.clear(), vec![(a, 3), (b, 4)]);
        assert_eq!(s.pending(), 0);
    }

    #[test]
    fn front_jobs_jump_queue_and_back_jobs_keep_fifo() {
        let mut s = Sched::<u32>::new(16);
        enqueue(&mut s, key(1, 0), 0, false);
        enqueue(&mut s, key(1, 1), 1, false);
        enqueue(&mut s, key(1, 2), 2, true);
        enqueue(&mut s, key(1, 3), 3, true);
        enqueue(&mut s, key(1, 4), 4, false);
        assert_eq!(
            s.queued_keys(),
            vec![key(1, 3), key(1, 2), key(1, 0), key(1, 1), key(1, 4)]
        );
        let mut order = Vec::new();
        while let Some((serial, k, payload)) = s.pop() {
            order.push(payload);
            s.finish(k, serial);
        }
        assert_eq!(order, vec![3, 2, 0, 1, 4]);
        assert_eq!((s.active(), s.pending()), (0, 0));
    }

    #[test]
    fn queue_cap_drops_oldest_queued_and_releases_its_key() {
        let mut s = Sched::<u32>::new(3);
        let ks: Vec<TileKey> = (0..3).map(|i| key(1, i as u16)).collect();
        for (i, &k) in ks.iter().enumerate() {
            assert_eq!(enqueue(&mut s, k, i as u32, false), None);
        }
        // Front request on a full queue drops the oldest *queued* job (ks[0]),
        // not one of the newer front jobs.
        let n = key(1, 9);
        assert_eq!(enqueue(&mut s, n, 99, true), Some((ks[0], 0)));
        assert!(!s.owns(&ks[0]));
        assert_eq!(s.queued_keys(), vec![n, ks[1], ks[2]]);
        assert_eq!(s.pending(), 3);

        // The evicted key can be requested again; that evicts the next oldest.
        assert_eq!(enqueue(&mut s, ks[0], 100, false), Some((ks[1], 1)));
        assert_eq!(s.queued_keys(), vec![n, ks[2], ks[0]]);
        assert!(s.owns(&n) && s.owns(&ks[2]) && s.owns(&ks[0]));
        assert!(!s.owns(&ks[1]));

        // Back requests are evicted in request order as well.
        assert_eq!(enqueue(&mut s, ks[1], 101, false), Some((ks[2], 2)));
        assert_eq!(s.queued_keys(), vec![n, ks[0], ks[1]]);
    }

    #[test]
    fn queue_cap_never_evicts_active_jobs() {
        let mut s = Sched::<u32>::new(2);
        let a = key(3, 0);
        enqueue(&mut s, a, 7, false);
        let (sa, ka, _) = s.pop().unwrap();
        enqueue(&mut s, key(3, 1), 8, false);
        enqueue(&mut s, key(3, 2), 9, false);
        assert_eq!(s.pending(), 3, "1 active + 2 queued");
        // Queue is full, but the active job's key and count stay untouched.
        assert_eq!(enqueue(&mut s, key(3, 3), 10, false), Some((key(3, 1), 8)));
        assert!(s.owns(&a));
        assert_eq!(s.pending(), 3);
        s.finish(ka, sa);
        assert_eq!(s.pending(), 2);
        assert!(!s.owns(&a));
    }

    #[test]
    fn pending_count_stays_exact_through_mixed_operations() {
        let mut s = Sched::<u32>::new(4);
        assert_eq!(s.pending(), 0);
        // Nothing to pop from an empty queue.
        assert!(s.pop().is_none());
        assert_eq!((s.active(), s.pending()), (0, 0));

        let mut serials = Vec::new();
        for round in 0..20u32 {
            let k = key(9, round as u16);
            let serial = s.reserve(k).unwrap();
            assert!(!serials.contains(&serial), "serials must be unique");
            serials.push(serial);
            s.push(serial, k, round, round % 2 == 0);
            assert_eq!(s.pending(), s.queue.len() + s.active);
        }
        // Queue capacity is 4 while 20 distinct keys were requested.
        assert_eq!(s.pending(), 4);
        assert_eq!(s.keys_len(), 4);
        let mut seen = 0;
        while let Some((serial, k, _)) = s.pop() {
            seen += 1;
            assert_eq!(s.pending(), s.queue.len() + s.active);
            s.finish(k, serial);
        }
        assert_eq!(seen, 4);
        assert_eq!((s.active(), s.pending(), s.keys_len()), (0, 0, 0));
    }

    impl<J> Sched<J> {
        fn keys_len(&self) -> usize {
            self.keys.len()
        }
    }

    #[test]
    fn serials_stay_unique_across_clears() {
        let mut s = Sched::<u32>::new(4);
        let a = key(1, 0);
        let mut serials = Vec::new();
        for _ in 0..5 {
            serials.push(s.reserve(a).unwrap());
            s.clear();
        }
        serials.sort_unstable();
        serials.dedup();
        assert_eq!(serials.len(), 5);
        assert!(serials.iter().all(|&n| n != 0));
    }

    #[test]
    fn pool_without_jobs_starts_and_shuts_down_cleanly() {
        for workers in [0usize, 1, 4, 99] {
            let pool = Pool::new(workers);
            assert_eq!(pool.pending(), 0);
            assert!(pool.poll().is_empty());
            pool.clear();
            pool.clear_pending();
            assert_eq!(pool.pending(), 0);
            // Dropping the pool wakes idle workers; they must exit without
            // needing a job (exercised for real when the test binary exits).
            drop(pool);
        }
    }
}
