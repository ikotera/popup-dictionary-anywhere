//! Background thread that runs capture -> OCR -> dictionary lookup, so the
//! event tap (and with it the main thread) never waits on them.
//!
//! Only the newest cursor position matters: requests overwrite each other,
//! and a finished frame overwrites any frame the main thread hasn't picked
//! up yet, so a slow step never builds a backlog of stale positions.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use objc2_core_foundation::{CFRetained, CGRect};
use objc2_core_graphics::{CGImage, CGRequestScreenCaptureAccess};

use crate::dcs::{self, DictionaryServices};
use crate::{capture, format, ocr};

pub enum Content {
    /// Rendered definition HTML for the phrase under the cursor.
    Definition(String),
    /// OCR found a phrase but the dictionary has nothing for it.
    NoEntry(String),
    NoWord,
}

pub struct Frame {
    /// Which Command-key hold this frame belongs to.
    pub epoch: u64,
    /// When the cursor position this frame was built for was requested.
    pub requested_at: Instant,
    pub x: f64,
    pub y: f64,
    pub image: CFRetained<CGImage>,
    pub rect: CGRect,
    /// Cursor x within the capture, normalized.
    pub nx: f64,
    pub region: Option<CGRect>,
    pub content: Content,
}

/// Which step of the pipeline a worker thread is in.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Idle,
    Capture,
    Ocr,
    Lookup,
}

impl Stage {
    pub fn label(self) -> &'static str {
        match self {
            Stage::Idle => "待機",
            Stage::Capture => "キャプチャ",
            Stage::Ocr => "文字認識",
            Stage::Lookup => "辞書検索",
        }
    }
}

/// How long one step may run before the thread doing it is given up on
/// and replaced. Each normally takes tens of milliseconds; warm-up, which
/// can legitimately take minutes, isn't watched.
const STALL: Duration = Duration::from_secs(8);
/// How many given-up threads may still be stuck at once before no more
/// replacements are started - each one is a thread blocked inside a system
/// call that will never be joined, so they shouldn't pile up without bound
/// if whatever they're blocked on wedges every new thread too.
const MAX_STUCK: u64 = 4;

/// One worker thread's progress, so the main thread can tell a thread
/// that's blocked inside a call apart from one that's just idle.
struct Lane {
    busy: Mutex<(Stage, Instant)>,
}

impl Lane {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            busy: Mutex::new((Stage::Idle, Instant::now())),
        })
    }

    fn set(&self, stage: Stage) {
        *self.busy.lock().unwrap() = (stage, Instant::now());
    }
}

#[derive(Default)]
struct Job {
    /// Latest cursor position to process; `None` while Command isn't held.
    pos: Option<(f64, f64)>,
    requested_at: Option<Instant>,
    epoch: u64,
    /// Bumped on every request so the worker can tell a new one apart from
    /// the one it already handled.
    seq: u64,
}

struct Shared {
    job: Mutex<Job>,
    wake: Condvar,
    /// Finished frame waiting for the main thread.
    frame: Mutex<Option<Frame>>,
    /// Set once Vision (at its Fast level) and the dictionary have loaded.
    /// Accurate's model, which can take many minutes to compile after a new
    /// build, is prepared afterwards without holding this up.
    ready: AtomicBool,
    /// How many capture attempts in a row have come back empty - the
    /// deprecated `CGWindowListCreateImage` (see `capture.rs`) has been
    /// observed to start returning `nil` for every call after the app's
    /// been running a long while, with Screen Recording still showing as
    /// granted and nothing else obviously wrong; there's no per-capture
    /// error to explain why. Exposed for the debug popup so a report of
    /// this can at least say how long it took and whether the recovery
    /// attempt below ever runs.
    capture_failures: AtomicU64,
    /// How many times this loop iteration has panicked - a word whose OCR,
    /// dictionary lookup, or HTML rendering trips some not-yet-understood
    /// edge case (the DCS-related native frameworks this project already
    /// has a documented history of undocumented crashes with, or a bug of
    /// this codebase's own) would otherwise silently end the whole thread:
    /// Rust doesn't abort the process on an unwinding panic in a spawned
    /// thread by default, it just ends that thread, and nothing was ever
    /// rejoining or restarting it - so capture would stop forever with no
    /// crash report and no obvious cause, indistinguishable from the
    /// `capture_failures` case above except that the counter above stops
    /// updating too (frozen at its last value) instead of climbing.
    /// Wrapping each iteration in `catch_unwind` (see `run`'s loop body)
    /// turns that into a recoverable, visible event instead.
    panics: AtomicU64,
    /// The most recent panic's message, if any - see `panics`.
    last_panic: Mutex<Option<String>>,
    /// How many OCR attempts in a row Vision has failed, and its most
    /// recent error. A failure here ends the iteration without a frame,
    /// and without this nothing anywhere would say so.
    ocr_failures: AtomicU64,
    last_ocr_error: Mutex<Option<String>>,
    /// The thread currently doing the work. Capture has been seen to stop
    /// after the app's been up for hours with every counter above still
    /// reading clean and the OS's screen-capture indicator still lit - the
    /// signature of the thread being blocked inside one of the system calls
    /// (`CGWindowListCreateImage`, Vision, DCS) rather than failing out of
    /// it. `Worker::watchdog` replaces a thread stuck like that with a
    /// fresh one; the old one exits when (if) its call ever returns,
    /// seeing it's no longer this lane.
    lane: Mutex<Arc<Lane>>,
    /// How many threads have been replaced that way, and where the most
    /// recent one was stuck.
    restarts: AtomicU64,
    last_stall: Mutex<Option<String>>,
    /// Replaced threads that haven't returned yet - see `MAX_STUCK`.
    stuck: AtomicU64,
}

pub struct Worker {
    shared: Arc<Shared>,
    size: CaptureSize,
    on_frame: fn(Frame),
}

#[derive(Clone, Copy)]
pub struct CaptureSize {
    pub left_margin: f64,
    pub width: f64,
    pub height: f64,
}

impl Worker {
    /// Starts the worker thread. `on_frame` runs on the main thread with
    /// each frame the main thread gets to.
    pub fn spawn(size: CaptureSize, on_frame: fn(Frame)) -> Self {
        let shared = Arc::new(Shared {
            job: Mutex::new(Job::default()),
            wake: Condvar::new(),
            frame: Mutex::new(None),
            ready: AtomicBool::new(false),
            capture_failures: AtomicU64::new(0),
            panics: AtomicU64::new(0),
            last_panic: Mutex::new(None),
            ocr_failures: AtomicU64::new(0),
            last_ocr_error: Mutex::new(None),
            lane: Mutex::new(Lane::new()),
            restarts: AtomicU64::new(0),
            last_stall: Mutex::new(None),
            stuck: AtomicU64::new(0),
        });
        let worker = Self {
            shared,
            size,
            on_frame,
        };
        let lane = worker.shared.lane.lock().unwrap().clone();
        worker.start_thread(lane, true);
        worker
    }

    fn start_thread(&self, lane: Arc<Lane>, warm_up: bool) {
        let shared = self.shared.clone();
        let (size, on_frame) = (self.size, self.on_frame);
        std::thread::Builder::new()
            .name("capture-ocr-lookup".into())
            .spawn(move || run(shared, lane, size, on_frame, warm_up))
            .expect("failed to start worker thread");
    }

    /// Replaces the worker thread if it's been stuck in one step for longer
    /// than `STALL` (see `Shared::lane`). Cheap enough to call on every
    /// mouse move.
    pub fn watchdog(&self) {
        if !self.ready() {
            return;
        }
        let (stage, elapsed) = self.stage();
        if stage == Stage::Idle
            || elapsed < STALL
            || self.shared.stuck.load(Ordering::Relaxed) >= MAX_STUCK
        {
            return;
        }
        self.shared.stuck.fetch_add(1, Ordering::Relaxed);
        self.shared.restarts.fetch_add(1, Ordering::Relaxed);
        *self.shared.last_stall.lock().unwrap() = Some(format!(
            "{}で {:.0} 秒停止",
            stage.label(),
            elapsed.as_secs_f64()
        ));
        let lane = Lane::new();
        *self.shared.lane.lock().unwrap() = lane.clone();
        self.start_thread(lane, false);
    }

    /// The step the current worker thread is in, and for how long.
    pub fn stage(&self) -> (Stage, Duration) {
        let lane = self.shared.lane.lock().unwrap().clone();
        let (stage, since) = *lane.busy.lock().unwrap();
        (stage, since.elapsed())
    }

    /// How many stuck threads have been replaced, and where the most recent
    /// one was stuck - see `Shared::lane`.
    pub fn restarts(&self) -> (u64, Option<String>) {
        (
            self.shared.restarts.load(Ordering::Relaxed),
            self.shared.last_stall.lock().unwrap().clone(),
        )
    }

    /// How many OCR attempts in a row have failed, and the latest error.
    pub fn ocr_failures(&self) -> (u64, Option<String>) {
        (
            self.shared.ocr_failures.load(Ordering::Relaxed),
            self.shared.last_ocr_error.lock().unwrap().clone(),
        )
    }

    /// Asks for the pipeline to run at `(x, y)`, replacing any position
    /// that hasn't been started yet.
    pub fn request(&self, x: f64, y: f64, epoch: u64) {
        let mut job = self.shared.job.lock().unwrap();
        job.pos = Some((x, y));
        job.requested_at = Some(Instant::now());
        job.epoch = epoch;
        job.seq += 1;
        self.shared.wake.notify_all();
    }

    /// Re-runs the pipeline at the last requested position, for when a
    /// setting changes while the popup is up.
    pub fn request_repeat(&self) {
        let mut job = self.shared.job.lock().unwrap();
        if job.pos.is_some() {
            job.requested_at = Some(Instant::now());
            job.seq += 1;
            self.shared.wake.notify_all();
        }
    }

    /// Whether warm-up has finished and frames can be produced.
    pub fn ready(&self) -> bool {
        self.shared.ready.load(Ordering::Relaxed)
    }

    /// How many capture attempts in a row have come back empty - see
    /// `Shared::capture_failures`.
    pub fn capture_failures(&self) -> u64 {
        self.shared.capture_failures.load(Ordering::Relaxed)
    }

    /// How many times the loop has recovered from a panic, and the most
    /// recent message - see `Shared::panics`.
    pub fn panics(&self) -> (u64, Option<String>) {
        (
            self.shared.panics.load(Ordering::Relaxed),
            self.shared.last_panic.lock().unwrap().clone(),
        )
    }

    /// Drops any pending position (the popup was switched off).
    pub fn cancel(&self) {
        self.shared.job.lock().unwrap().pos = None;
        self.shared.frame.lock().unwrap().take();
    }
}

/// Whether a capture of `rect` (taken with the cursor `left_margin` from its
/// left edge) still gives the cursor at `(x, y)` enough surrounding text to
/// be hit-tested without capturing anew: some context to the left, most of
/// the original right-hand run still ahead, and vertically near the middle.
fn cursor_within(rect: CGRect, x: f64, y: f64, left_margin: f64) -> bool {
    const MIN_LEFT: f64 = 40.0;
    const MAX_SLIDE_RIGHT: f64 = 200.0;
    let mid_y = rect.origin.y + rect.size.height / 2.0;
    x >= rect.origin.x + MIN_LEFT
        && x <= rect.origin.x + left_margin + MAX_SLIDE_RIGHT
        && (y - mid_y).abs() <= rect.size.height / 4.0
}

fn run(
    shared: Arc<Shared>,
    lane: Arc<Lane>,
    size: CaptureSize,
    on_frame: fn(Frame),
    warm_up: bool,
) {
    // DictionaryServices refs aren't shared across threads; this thread
    // owns its own.
    let dict_services = DictionaryServices::load();
    let mut dict_name = crate::config::get().dictionary;
    let mut dict = dict_services.find(&dict_name);

    // Vision loads its model and DCS its index on first use, which would
    // otherwise stall the first Command press by most of a second. A
    // replacement thread skips this: the models are already loaded, and
    // the call it was replaced over might be the one that would block.
    if warm_up {
        objc2::rc::autoreleasepool(|_| {
            if let Some((image, _)) = capture::capture_region(0.0, 0.0, 0.0, 200.0, size.height)
            {
                ocr::recognize(&image);
            }
            if let Some(d) = dict {
                dcs::lookup_all(d, "warm up");
            }
        });
        shared.ready.store(true, Ordering::Relaxed);
        // Ready means Fast is: Accurate gets compiled behind it (see
        // `ocr::prepare_accurate`).
        ocr::prepare_accurate();
    }

    // The last full OCR: capture rect, its image, and what Vision found.
    let mut last_ocr: Option<(CGRect, CFRetained<CGImage>, ocr::Recognized)> = None;
    let mut done_seq = 0;
    let mut current_epoch = 0;
    // Phrase from the previous frame and the HTML built for it, so the
    // dictionary is only queried when the phrase under the cursor changes.
    let mut last_lookup: Option<(String, Option<String>)> = None;

    loop {
        let (x, y, epoch, requested_at) = {
            let mut job = shared.job.lock().unwrap();
            loop {
                if let Some((x, y)) = job.pos {
                    if job.seq != done_seq {
                        done_seq = job.seq;
                        break (x, y, job.epoch, job.requested_at.unwrap_or_else(Instant::now));
                    }
                }
                job = shared.wake.wait(job).unwrap();
            }
        };
        if epoch != current_epoch {
            current_epoch = epoch;
            last_lookup = None;
        }
        // Picking a different dictionary invalidates the cached lookup.
        let configured = crate::config::get().dictionary;
        if configured != dict_name {
            dict_name = configured;
            dict = dict_services.find(&dict_name);
            last_lookup = None;
        }

        // Catches a panic anywhere in this iteration (OCR, dictionary
        // lookup, HTML rendering) instead of letting it silently end this
        // thread - see `Shared::panics`'s own doc comment for why that
        // failure mode is worth guarding against specifically here, not
        // just relying on Rust's default per-thread unwind behavior.
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        objc2::rc::autoreleasepool(|_| {
            lane.set(Stage::Capture);
            // OCR is the slow step (~70 ms). While the cursor slides along
            // the line it last recognized, re-capture that same rect instead
            // (~20 ms): if the pixels haven't changed, the old recognition
            // still describes the screen and only the hit-test is redone.
            let reusable = last_ocr.take().filter(|(rect, ..)| {
                cursor_within(*rect, x, y, size.left_margin)
            });
            // If they have changed, that fresh capture of the old rect still
            // has enough context around the cursor to OCR directly.
            let captured = match reusable {
                Some((rect, old_image, recognized)) => {
                    capture::capture_rect(rect).map(|now| (now, rect, Some((old_image, recognized))))
                }
                None => capture::capture_region(x, y, size.left_margin, size.width, size.height)
                    .map(|(image, rect)| (image, rect, None)),
            };
            let Some((now, rect, prior)) = captured else {
                // The deprecated CGWindowListCreateImage returning nil here
                // with no error to explain why is the failure mode
                // Screen-Recording-still-granted, capture-just-stops-
                // producing-anything reports keep coming back as (see
                // Shared::capture_failures's own doc comment). Nothing
                // documented recovers it; re-requesting the permission -
                // even though it's already granted - is the one thing that
                // seemed to matter in ad hoc testing, so it's retried every
                // time the streak crosses a new multiple of 20 rather than
                // only once, in case the first attempt doesn't take either.
                let failures = shared.capture_failures.fetch_add(1, Ordering::Relaxed) + 1;
                if failures % 20 == 0 {
                    CGRequestScreenCaptureAccess();
                }
                return None;
            };
            shared.capture_failures.store(0, Ordering::Relaxed);
            let (image, rect, recognized) = match prior {
                Some((old_image, recognized)) if capture::same_pixels(&now, &old_image) => {
                    (old_image, rect, recognized)
                }
                _ => {
                    lane.set(Stage::Ocr);
                    match ocr::recognize_checked(&now) {
                        Ok(recognized) => {
                            shared.ocr_failures.store(0, Ordering::Relaxed);
                            (now, rect, recognized)
                        }
                        Err(error) => {
                            shared.ocr_failures.fetch_add(1, Ordering::Relaxed);
                            *shared.last_ocr_error.lock().unwrap() = Some(error);
                            return None;
                        }
                    }
                }
            };
            // Vision's normalized, bottom-left-origin convention; the capture
            // rect is in Quartz top-left/y-down coordinates.
            let nx = (x - rect.origin.x) / rect.size.width;
            let ny = 1.0 - (y - rect.origin.y) / rect.size.height;
            let hit = ocr::hit_at(&recognized, nx, ny);
            last_ocr = Some((rect, image.clone(), recognized));

            let (region, content) = match hit {
                None => (None, Content::NoWord),
                Some(hit) => {
                    let stale = last_lookup.as_ref().is_none_or(|(p, _)| p != &hit.phrase);
                    if stale {
                        lane.set(Stage::Lookup);
                        let html = dict
                            .map(|d| dcs::lookup_all(d, &hit.phrase))
                            .filter(|entries| !entries.is_empty())
                            .map(|entries| format::to_badged_html(&entries));
                        last_lookup = Some((hit.phrase.clone(), html));
                    }
                    let content = match last_lookup.as_ref().and_then(|(_, h)| h.clone()) {
                        Some(html) => Content::Definition(html),
                        None => Content::NoEntry(hit.phrase),
                    };
                    (Some(hit.region), content)
                }
            };
            Some(Frame {
                epoch,
                requested_at,
                x,
                y,
                image,
                rect,
                nx,
                region,
                content,
            })
        })
        }));
        lane.set(Stage::Idle);
        // Replaced by `Worker::watchdog` while this iteration was stuck:
        // a newer thread owns the pipeline now.
        if !Arc::ptr_eq(&shared.lane.lock().unwrap(), &lane) {
            shared.stuck.fetch_sub(1, Ordering::Relaxed);
            return;
        }
        let frame = match outcome {
            Ok(frame) => frame,
            Err(payload) => {
                let message = payload
                    .downcast_ref::<&str>()
                    .map(|s| s.to_string())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "(no message)".to_string());
                shared.panics.fetch_add(1, Ordering::Relaxed);
                *shared.last_panic.lock().unwrap() = Some(message);
                None
            }
        };
        let Some(frame) = frame else { continue };

        // Only schedule a main-thread hop when none is already pending; a
        // pending one will pick up this newer frame instead.
        let replaced = shared.frame.lock().unwrap().replace(frame);
        if replaced.is_none() {
            let shared = shared.clone();
            dispatch2::DispatchQueue::main().exec_async(move || {
                let frame = shared.frame.lock().unwrap().take();
                if let Some(frame) = frame {
                    on_frame(frame);
                }
            });
        }
    }
}
