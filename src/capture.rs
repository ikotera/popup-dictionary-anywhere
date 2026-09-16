//! Grabs a small screen region around the cursor as a `CGImage`.
//!
//! Uses the classic `CGWindowListCreateImage` (deprecated in favor of
//! ScreenCaptureKit, but still functional and far simpler for a synchronous,
//! one-shot capture like this). Requires the process to be granted Screen
//! Recording access in System Settings > Privacy & Security.

use objc2_core_foundation::{CFRetained, CGPoint, CGRect, CGSize};
// CGWindowListCreateImage is deprecated in favour of ScreenCaptureKit but
// still works, and is the only one-shot synchronous capture API; see the
// module docs.
#[allow(deprecated)]
use objc2_core_graphics::{
    kCGNullWindowID, CGDataProvider, CGImage, CGWindowImageOption, CGWindowListCreateImage,
    CGWindowListOption,
};

/// Captures a rect anchored around `(cursor_x, cursor_y)` (global Quartz
/// screen coordinates, origin top-left, same space as `CGEvent::location()`).
///
/// `left_margin` pixels of context are kept to the left of the cursor (a
/// partially-hovered word usually still has its start there); the rest of
/// `width` extends to the right so OCR has enough following text to find a
/// multi-word phrase.
#[allow(deprecated)] // CGWindowListCreateImage: simplest synchronous, one-shot
                      // capture API; ScreenCaptureKit's async stream setup
                      // isn't worth the complexity here.
pub fn capture_region(
    cursor_x: f64,
    cursor_y: f64,
    left_margin: f64,
    width: f64,
    height: f64,
) -> Option<(CFRetained<CGImage>, CGRect)> {
    let rect = CGRect {
        origin: CGPoint {
            x: cursor_x - left_margin,
            y: cursor_y - height / 2.0,
        },
        size: CGSize { width, height },
    };
    Some((capture_rect(rect)?, rect))
}

/// Captures exactly `rect` (global Quartz screen coordinates).
#[allow(deprecated)]
pub fn capture_rect(rect: CGRect) -> Option<CFRetained<CGImage>> {
    CGWindowListCreateImage(
        rect,
        CGWindowListOption::OptionOnScreenOnly,
        kCGNullWindowID,
        CGWindowImageOption::Default,
    )
}

/// Whether two captures have identical pixels.
pub fn same_pixels(a: &CGImage, b: &CGImage) -> bool {
    if CGImage::width(Some(a)) != CGImage::width(Some(b))
        || CGImage::height(Some(a)) != CGImage::height(Some(b))
    {
        return false;
    }
    let bytes = |image: &CGImage| {
        CGImage::data_provider(Some(image)).and_then(|p| CGDataProvider::data(Some(&p)))
    };
    match (bytes(a), bytes(b)) {
        // SAFETY: CGDataProviderCopyData returns immutable copies nothing
        // else holds, so the bytes can't change while they're borrowed.
        (Some(a), Some(b)) => unsafe { a.as_bytes_unchecked() == b.as_bytes_unchecked() },
        _ => false,
    }
}
