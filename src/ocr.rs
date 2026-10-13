//! Runs Vision's text recognizer over a captured strip and figures out
//! which word/phrase sits at-or-right-of a given point within it.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::AnyThread;
use objc2_core_foundation::{CFRetained, CGRect};
use objc2_core_graphics::CGImage;
use objc2_foundation::{NSArray, NSDictionary, NSRange, NSString};
use objc2_vision::{
    VNImageRequestHandler, VNRecognizeTextRequest, VNRecognizedTextObservation,
    VNRequestTextRecognitionLevel,
};

static FAST: AtomicBool = AtomicBool::new(false);

/// Switches Vision to its Fast recognition level (~10 ms instead of ~70 ms
/// per capture, at some cost in accuracy on small or unusual fonts).
pub fn set_fast(fast: bool) {
    FAST.store(fast, Ordering::Relaxed);
}

// Accurate recognition needs its model compiled for the Neural Engine
// first, once per build, by a system daemon - and that has been seen to take
// close to ten minutes, or to fail outright with
// `CRImageReaderErrorDomain` 1, after which every Accurate request in the
// process keeps failing. So recognition runs at the Fast level (ready in a
// few seconds) until a background thread has had Accurate succeed once on
// real text, and drops back to Fast - and starts that thread again - if
// Accurate ever fails later on.

/// Whether Accurate has been seen to work in this process.
static ACCURATE_READY: AtomicBool = AtomicBool::new(false);
/// Whether the background thread preparing Accurate is running.
static PREPARING: AtomicBool = AtomicBool::new(false);
/// When preparation started, how many attempts have failed, and the last
/// error - for the debug popup.
static PREP_SINCE: Mutex<Option<Instant>> = Mutex::new(None);
static PREP_FAILURES: AtomicU64 = AtomicU64::new(0);
static PREP_ERROR: Mutex<Option<String>> = Mutex::new(None);
/// The most recent capture Fast found text in. Preparation has to run on
/// one: on a blank image Vision can finish without ever loading the
/// recognizer, which would make Accurate look ready when it isn't.
static SAMPLE: Mutex<Option<SendImage>> = Mutex::new(None);
/// How long to wait before trying Accurate again after it failed.
const PREP_RETRY: Duration = Duration::from_secs(20);

struct SendImage(CFRetained<CGImage>);
// SAFETY: CGImage is immutable and documented as safe to use from any
// thread.
unsafe impl Send for SendImage {}

/// Starts preparing Accurate in the background, unless that's already
/// happening or Fast was asked for outright.
pub fn prepare_accurate() {
    if FAST.load(Ordering::Relaxed) || PREPARING.swap(true, Ordering::Relaxed) {
        return;
    }
    *PREP_SINCE.lock().unwrap() = Some(Instant::now());
    std::thread::Builder::new()
        .name("ocr-accurate-prepare".into())
        .spawn(|| {
            loop {
                let sample = SAMPLE.lock().unwrap().as_ref().map(|s| s.0.clone());
                let Some(image) = sample else {
                    std::thread::sleep(Duration::from_secs(1));
                    continue;
                };
                let outcome = objc2::rc::autoreleasepool(|_| {
                    recognize_text(&image, true).map(|found| found.count() > 0)
                });
                match outcome {
                    Ok(true) => break,
                    // Nothing read from it: wait for a capture that has text.
                    Ok(false) => {
                        SAMPLE.lock().unwrap().take();
                    }
                    Err(error) => {
                        PREP_FAILURES.fetch_add(1, Ordering::Relaxed);
                        *PREP_ERROR.lock().unwrap() = Some(error);
                        std::thread::sleep(PREP_RETRY);
                    }
                }
            }
            ACCURATE_READY.store(true, Ordering::Relaxed);
            PREPARING.store(false, Ordering::Relaxed);
        })
        .expect("failed to start OCR preparation thread");
}

/// Which recognition level is in use, for the debug popup.
pub fn accuracy_status() -> String {
    if FAST.load(Ordering::Relaxed) {
        return "高速（--fast-ocr 指定）".to_string();
    }
    if ACCURATE_READY.load(Ordering::Relaxed) {
        return "高精度".to_string();
    }
    let since = PREP_SINCE
        .lock()
        .unwrap()
        .map_or(0.0, |t| t.elapsed().as_secs_f64());
    let mut status = format!("高速（高精度モデルを準備中 {since:.0} 秒");
    let failures = PREP_FAILURES.load(Ordering::Relaxed);
    if failures > 0 {
        let error = PREP_ERROR.lock().unwrap().clone().unwrap_or_default();
        status.push_str(&format!("、失敗 {failures} 回: {error}"));
    }
    status.push('）');
    status
}

/// A word/token recognized on the line, with its bounding box in
/// normalized (0..1, origin bottom-left) image coordinates.
struct Token {
    /// UTF-16 offset of the word within the line's text.
    start: usize,
    rect: CGRect,
}

/// Result of [`word_and_phrase_at`]: the phrase text to search for, plus the
/// region of the captured image OCR resolved it from (normalized 0..1,
/// origin bottom-left) - handy for a debug overlay.
pub struct OcrHit {
    pub phrase: String,
    pub region: CGRect,
}

/// Debug helper: dumps every recognized line's text and bounding box.
pub fn debug_dump(image: &CFRetained<CGImage>) {
    match recognize_text(image, !FAST.load(Ordering::Relaxed)) {
        Err(error) => println!("(no OCR results: {error})"),
        Ok(observations) => {
            for obs in observations.iter() {
                let bbox: CGRect = unsafe { obs.boundingBox() };
                let candidates = obs.topCandidates(1);
                let text = candidates
                    .iter()
                    .next()
                    .map(|c| c.string().to_string())
                    .unwrap_or_default();
                println!("  line {text:?} bbox={bbox:?}");
            }
        }
    }
}

/// Text lines Vision recognized in one captured image. Kept around so a
/// cursor that moves within the same, unchanged capture can be hit-tested
/// again without re-running OCR.
pub struct Recognized(Retained<NSArray<VNRecognizedTextObservation>>);

pub fn recognize(image: &CFRetained<CGImage>) -> Option<Recognized> {
    recognize_checked(image).ok()
}

/// [`recognize`], but saying why Vision came back with nothing. Uses
/// Accurate once it's known to work, Fast until then (see `ACCURATE_READY`).
pub fn recognize_checked(image: &CFRetained<CGImage>) -> Result<Recognized, String> {
    let accurate = !FAST.load(Ordering::Relaxed) && ACCURATE_READY.load(Ordering::Relaxed);
    let result = match recognize_text(image, accurate) {
        Err(_) if accurate => {
            ACCURATE_READY.store(false, Ordering::Relaxed);
            prepare_accurate();
            recognize_text(image, false)
        }
        result => result,
    };
    if !accurate && result.as_ref().is_ok_and(|found| found.count() > 0) {
        *SAMPLE.lock().unwrap() = Some(SendImage(image.clone()));
    }
    result.map(Recognized)
}

/// Runs OCR on `image` and returns the phrase-search string: the run of
/// words starting at the word under/right-of `(cursor_nx, cursor_ny)`
/// (normalized image coordinates, Vision convention: origin bottom-left)
/// through the end of that text line.
pub fn word_and_phrase_at(
    image: &CFRetained<CGImage>,
    cursor_nx: f64,
    cursor_ny: f64,
) -> Option<OcrHit> {
    hit_at(&recognize(image)?, cursor_nx, cursor_ny)
}

/// The phrase at `(cursor_nx, cursor_ny)` within already-recognized text
/// (see [`word_and_phrase_at`]).
pub fn hit_at(recognized: &Recognized, cursor_nx: f64, cursor_ny: f64) -> Option<OcrHit> {
    let line = pick_line(&recognized.0, cursor_nx, cursor_ny)?;
    let (line_text, tokens) = tokenize_with_boxes(&line)?;

    let idx = tokens
        .iter()
        .position(|t| cursor_nx <= t.rect.origin.x + t.rect.size.width)
        .unwrap_or(tokens.len());
    if idx >= tokens.len() {
        return None;
    }

    // The phrase runs from the word under the cursor to the end of the
    // line, with every symbol turned into a space. DCS resolves nothing for
    // a word with a symbol attached ("murmured," or "called—and" fail where
    // "murmured" / "called and" find "murmur" / "call"), and the
    // space-separated form of a compound still hits ("well known" finds the
    // well-known entries). Apostrophes stay since they're part of words
    // like "don't"; quotes around a word are trimmed.
    let rest = String::from_utf16_lossy(&line_text[tokens[idx].start..]);
    let is_apostrophe = |c: char| c == '\'' || c == '’';
    let spaced: String = rest
        .chars()
        .map(|c| if c.is_alphanumeric() || is_apostrophe(c) { c } else { ' ' })
        .collect();
    let phrase = spaced
        .split_whitespace()
        .map(|w| w.trim_matches(is_apostrophe))
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if phrase.trim().is_empty() {
        return None;
    }

    let x0 = tokens[idx].rect.origin.x;
    let x1 = tokens
        .last()
        .map(|t| t.rect.origin.x + t.rect.size.width)
        .unwrap_or(x0);
    let y0 = tokens[idx..]
        .iter()
        .map(|t| t.rect.origin.y)
        .fold(f64::INFINITY, f64::min);
    let y1 = tokens[idx..]
        .iter()
        .map(|t| t.rect.origin.y + t.rect.size.height)
        .fold(f64::NEG_INFINITY, f64::max);
    let region = CGRect {
        origin: objc2_core_foundation::CGPoint { x: x0, y: y0 },
        size: objc2_core_foundation::CGSize {
            width: x1 - x0,
            height: y1 - y0,
        },
    };

    Some(OcrHit { phrase, region })
}

fn recognize_text(
    image: &CFRetained<CGImage>,
    accurate: bool,
) -> Result<Retained<NSArray<VNRecognizedTextObservation>>, String> {
    unsafe {
        let options: Retained<NSDictionary<NSString, objc2::runtime::AnyObject>> =
            NSDictionary::dictionary();
        let image_ref: &CGImage = image;
        let handler = VNImageRequestHandler::initWithCGImage_options(
            VNImageRequestHandler::alloc(),
            image_ref,
            &options,
        );

        let request = VNRecognizeTextRequest::new();
        if accurate {
            request.setRecognitionLevel(VNRequestTextRecognitionLevel::Accurate);
            request.setUsesLanguageCorrection(true);
        } else {
            request.setRecognitionLevel(VNRequestTextRecognitionLevel::Fast);
            request.setUsesLanguageCorrection(false);
        }
        // English only: the lookup dictionary is English-to-Japanese, and
        // each extra language makes Accurate recognition slower.
        let langs = NSArray::from_slice(&[&*NSString::from_str("en-US")]);
        request.setRecognitionLanguages(&langs);

        let request_as_base = request.clone().into_super().into_super();
        let requests = NSArray::from_slice(&[&*request_as_base]);
        handler
            .performRequests_error(&requests)
            .map_err(|e| e.localizedDescription().to_string())?;

        request.results().ok_or_else(|| "Vision returned no results".to_string())
    }
}

/// Picks the observation closest to `(cursor_nx, cursor_ny)` (normalized,
/// origin bottom-left, matching Vision's `boundingBox`), measuring
/// distance to the *rectangle* rather than just comparing row Y - a
/// multi-column layout can easily put an unrelated column's line at a
/// closer Y than the actual line under the cursor, so horizontal position
/// has to count too, not just which row looks vertically aligned.
fn pick_line(
    observations: &NSArray<VNRecognizedTextObservation>,
    cursor_nx: f64,
    cursor_ny: f64,
) -> Option<Retained<VNRecognizedTextObservation>> {
    let mut best: Option<(f64, Retained<VNRecognizedTextObservation>)> = None;
    for obs in observations.iter() {
        let bbox: CGRect = unsafe { obs.boundingBox() };
        let dist = distance_to_rect(&bbox, cursor_nx, cursor_ny);
        if best.as_ref().map(|(d, _)| dist < *d).unwrap_or(true) {
            best = Some((dist, obs));
        }
    }
    best.map(|(_, obs)| obs)
}

/// Squared distance from `(px, py)` to the nearest point on `rect`,
/// 0 if the point is inside it.
fn distance_to_rect(rect: &CGRect, px: f64, py: f64) -> f64 {
    let dx = (rect.origin.x - px).max(0.0).max(px - (rect.origin.x + rect.size.width));
    let dy = (rect.origin.y - py).max(0.0).max(py - (rect.origin.y + rect.size.height));
    dx * dx + dy * dy
}

/// Splits a recognized line into words for cursor hit-testing. Words are
/// separated not only by whitespace but by any symbol - dashes, hyphens,
/// slashes, quotes, commas - so in "again—devouring" the cursor over
/// "devouring" picks "devouring" rather than the whole joined chunk.
/// Returns the line text alongside so the phrase can be cut from the
/// original (see `word_and_phrase_at`), keeping e.g. "well-known" intact
/// when the cursor is on "well".
fn tokenize_with_boxes(line: &VNRecognizedTextObservation) -> Option<(Vec<u16>, Vec<Token>)> {
    let candidates = line.topCandidates(1);
    let candidate = candidates.iter().next()?;
    let full = candidate.string().to_string();
    let utf16: Vec<u16> = full.encode_utf16().collect();

    let box_for = |start: usize, len: usize| -> Option<CGRect> {
        let range = NSRange {
            location: start,
            length: len,
        };
        let obs = unsafe { candidate.boundingBoxForRange_error(range) }.ok()?;
        Some(unsafe { obs.boundingBox() })
    };

    let mut tokens = Vec::new();
    let mut i = 0usize;
    while i < utf16.len() {
        while i < utf16.len() && is_ws(utf16[i]) {
            i += 1;
        }
        if i >= utf16.len() {
            break;
        }
        let chunk_start = i;
        while i < utf16.len() && !is_ws(utf16[i]) {
            i += 1;
        }
        let chunk_len = i - chunk_start;
        let Some(chunk_box) = box_for(chunk_start, chunk_len) else {
            continue;
        };

        let chunk = &utf16[chunk_start..i];
        let words = word_spans(chunk);
        for &(s, e) in &words {
            // Vision returns the whole joined chunk's box for a sub-range
            // of it ("devouring" inside "again-devouring" gets the same box
            // as "again"), so when it does, apportion the chunk's width by
            // character offset instead.
            let rect = match box_for(chunk_start + s, e - s) {
                Some(b) if words.len() == 1 || b.size.width < chunk_box.size.width * 0.9 => b,
                _ => CGRect {
                    origin: objc2_core_foundation::CGPoint {
                        x: chunk_box.origin.x + chunk_box.size.width * s as f64 / chunk_len as f64,
                        y: chunk_box.origin.y,
                    },
                    size: objc2_core_foundation::CGSize {
                        width: chunk_box.size.width * (e - s) as f64 / chunk_len as f64,
                        height: chunk_box.size.height,
                    },
                },
            };
            tokens.push(Token {
                start: chunk_start + s,
                rect,
            });
        }
    }
    if tokens.is_empty() {
        None
    } else {
        Some((utf16, tokens))
    }
}

/// `[start, end)` UTF-16 offsets of each run of word characters (letters,
/// digits, apostrophes) within a whitespace-free chunk.
fn word_spans(chunk: &[u16]) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut start: Option<usize> = None;
    let mut offset = 0usize;
    for c in char::decode_utf16(chunk.iter().copied()) {
        let c = c.unwrap_or(char::REPLACEMENT_CHARACTER);
        let is_word = c.is_alphanumeric() || c == '\'' || c == '’';
        match (is_word, start) {
            (true, None) => start = Some(offset),
            (false, Some(s)) => {
                spans.push((s, offset));
                start = None;
            }
            _ => {}
        }
        offset += c.len_utf16();
    }
    if let Some(s) = start {
        spans.push((s, offset));
    }
    spans
}

fn is_ws(u: u16) -> bool {
    u == b' ' as u16 || u == b'\t' as u16 || u == 0x3000 /* U+3000 ideographic space */
}
