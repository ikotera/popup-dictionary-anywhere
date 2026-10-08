//! Runs Vision's text recognizer over a captured strip and figures out
//! which word/phrase sits at-or-right-of a given point within it.

use std::sync::atomic::{AtomicBool, Ordering};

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
    match recognize_text(image) {
        Err(_) => println!("(no OCR results)"),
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

/// [`recognize`], but saying why Vision came back with nothing.
pub fn recognize_checked(image: &CFRetained<CGImage>) -> Result<Recognized, String> {
    recognize_text(image).map(Recognized)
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
        if FAST.load(Ordering::Relaxed) {
            request.setRecognitionLevel(VNRequestTextRecognitionLevel::Fast);
            request.setUsesLanguageCorrection(false);
        } else {
            request.setRecognitionLevel(VNRequestTextRecognitionLevel::Accurate);
            request.setUsesLanguageCorrection(true);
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
