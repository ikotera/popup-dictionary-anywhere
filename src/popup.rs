//! The floating, non-activating popup window that shows the looked-up
//! definition near the cursor, plus a debug view of the captured strip
//! with the region OCR/lookup used for it boxed in red and the cursor's
//! own position drawn as a vertical line.

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{AnyThread, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua,
    NSApplication, NSAttributedStringAppKitDocumentFormats, NSBox, NSBoxType, NSTitlePosition, NSBackingStoreType, NSBezierPath, NSColor, NSFont,
    NSFontAttributeName, NSGlassEffectView, NSGlassEffectViewStyle, NSImage, NSImageView,
    NSPasteboard, NSPasteboardWriting, NSScreen, NSTextField, NSWindow,
    NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_core_foundation::{CFRetained, CGPoint, CGRect, CGSize};
// Deprecated in favour of ScreenCaptureKit, but still the simplest way to
// grab one window's contents synchronously (see `copy_to_clipboard`).
#[allow(deprecated)]
use objc2_core_graphics::{
    CGImage, CGWindowImageOption, CGWindowListCreateImage, CGWindowListOption,
};
use objc2_foundation::{
    NSArray, NSAttributedString, NSData, NSMutableAttributedString, NSRange, NSString,
};

const MAX_WIDTH: f64 = 480.0;
const PADDING: f64 = 10.0;
const GAP: f64 = 8.0;
/// How far above the capture strip the popup sits. The window's drop
/// shadow reaches well past its own frame, and any of it falling inside the
/// strip changes those pixels every time the popup moves - which defeats
/// the "same pixels, reuse the OCR" shortcut and roughly halves the update
/// rate.
const SHADOW_CLEARANCE: f64 = 44.0;
/// Inset from the screen edge when pinned bottom-right in debug mode.
const DEBUG_MARGIN: f64 = 24.0;

pub struct Popup {
    window: Retained<NSWindow>,
    /// Liquid Glass backdrop (macOS 26+'s `NSGlassEffectView`) filling the
    /// window behind the label/image, resized to match on every `show()`.
    glass: Retained<NSGlassEffectView>,
    /// The scheme's background color, laid over the glass at an opacity
    /// set by `Scheme::glass` - opaque hides the glass entirely.
    backdrop: Retained<NSBox>,
    label: Retained<NSTextField>,
    image_view: Retained<NSImageView>,
    mtm: MainThreadMarker,
    /// Debug mode: stay visible (and show *something*) for the whole
    /// Command-key hold instead of hiding when OCR/lookup comes up empty,
    /// and pin to the bottom-right of the screen instead of following the
    /// cursor, so the popup never gets in the way of what you're pointing
    /// at while watching it update.
    debug: std::cell::Cell<bool>,
    /// The HTML currently in the label and the `(width, height)` measured
    /// for it.
    layout: RefCell<Option<(String, f64, f64)>>,
    /// Whether the dark scheme is the one applied (see `apply_theme`).
    dark: std::cell::Cell<bool>,
}

/// Whether the system is currently in dark mode.
pub fn system_dark(mtm: MainThreadMarker) -> bool {
    let names = unsafe { NSArray::from_slice(&[NSAppearanceNameAqua, NSAppearanceNameDarkAqua]) };
    NSApplication::sharedApplication(mtm)
        .effectiveAppearance()
        .bestMatchFromAppearancesWithNames(&names)
        .is_some_and(|name| unsafe { &*name == NSAppearanceNameDarkAqua })
}

/// `#RRGGBB` as an sRGB `NSColor` with the given alpha (black if the text
/// doesn't parse).
pub fn color_from_hex(hex: &str, alpha: f64) -> Retained<NSColor> {
    let (r, g, b) = crate::config::parse_hex(hex).unwrap_or((0.0, 0.0, 0.0));
    NSColor::colorWithSRGBRed_green_blue_alpha(r, g, b, alpha)
}

impl Popup {
    pub fn new(mtm: MainThreadMarker, debug: bool) -> Self {
        unsafe {
            let content_rect = CGRect {
                origin: CGPoint { x: 0.0, y: 0.0 },
                size: CGSize {
                    width: 10.0,
                    height: 10.0,
                },
            };
            let window = NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                content_rect,
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            );
            window.setLevel(objc2_app_kit::NSFloatingWindowLevel + 1);
            window.setOpaque(false);
            window.setHasShadow(true);
            window.setIgnoresMouseEvents(true);
            // The window itself is transparent; the glass backdrop below
            // supplies the actual panel background.
            window.setBackgroundColor(Some(&NSColor::clearColor()));
            window.setCollectionBehavior(
                NSWindowCollectionBehavior::CanJoinAllSpaces
                    | NSWindowCollectionBehavior::Stationary
                    | NSWindowCollectionBehavior::IgnoresCycle,
            );

            let glass = NSGlassEffectView::new(mtm);
            glass.setStyle(NSGlassEffectViewStyle::Regular);
            glass.setCornerRadius(16.0);

            // The scheme's background over the glass keeps its text
            // readable over arbitrary desktop content behind it; colored
            // and made translucent by `apply_theme`.
            let backdrop = NSBox::new(mtm);
            backdrop.setBoxType(NSBoxType::Custom);
            backdrop.setTitlePosition(NSTitlePosition::NoTitle);
            backdrop.setBorderWidth(0.0);
            backdrop.setCornerRadius(16.0);
            backdrop.setContentViewMargins(CGSize {
                width: 0.0,
                height: 0.0,
            });

            let label = NSTextField::wrappingLabelWithString(&NSString::from_str(""), mtm);
            label.setEditable(false);
            label.setSelectable(false);
            label.setBezeled(false);
            label.setDrawsBackground(false);
            label.setTextColor(Some(&NSColor::colorWithWhite_alpha(0.95, 1.0)));
            label.setFont(Some(&NSFont::systemFontOfSize(13.0)));

            let image_view = NSImageView::imageViewWithImage(&NSImage::new(), mtm);

            if let Some(content_view) = window.contentView() {
                // Glass first, so it sits behind the label/image in z-order.
                content_view.addSubview(&glass);
                content_view.addSubview(&backdrop);
                content_view.addSubview(&label);
                content_view.addSubview(&image_view);
            }

            let popup = Self {
                window,
                glass,
                backdrop,
                label,
                image_view,
                mtm,
                debug: std::cell::Cell::new(debug),
                layout: RefCell::new(None),
                dark: std::cell::Cell::new(true),
            };
            popup.apply_theme(system_dark(mtm));
            // AppKit's HTML importer and text layout load lazily and take a
            // few hundred ms the first time; pay that at launch rather than
            // on the first Command press.
            popup.set_text(&crate::format::plain_html("warm up"));
            popup
        }
    }

    /// Shows (or repositions/updates) the popup. In normal mode it's placed
    /// up-and-left of `(cursor_x, cursor_y)` (Quartz global screen
    /// coordinates, origin top-left, y-down - the same space
    /// `CGEvent::location()` reports) so it never covers the text to the
    /// cursor's right that it's capturing; in debug mode it's pinned to the
    /// bottom-right of the screen instead, since it's meant to stay put and
    /// be watched continuously. `image`/`region` are the captured strip and
    /// the normalized (Vision-convention, origin bottom-left) box OCR
    /// resolved the phrase from, drawn as a red debug overlay box;
    /// `cursor_nx` (also normalized) is drawn as a vertical line marking
    /// the cursor's own position in the capture. `capture_size` is the
    /// *point* size that was requested for the capture (as opposed to
    /// `image`'s raw pixel dimensions, which are larger by the screen's
    /// backing scale factor on Retina displays) so the debug view can be
    /// shown at true 1:1 size instead of appearing magnified.
    pub fn show(
        &self,
        cursor_x: f64,
        cursor_y: f64,
        html: &str,
        image: &CFRetained<CGImage>,
        capture_size: CGSize,
        cursor_nx: f64,
        region: Option<CGRect>,
    ) {
        // Parsing the HTML and laying the text out are by far the most
        // expensive part of a refresh for a long entry (tens of ms each), so
        // they only happen when the definition changes; moving over the same
        // word just repositions the window and redraws the capture.
        let (label_w, label_h) = self.layout_for(html);

        // The captured strip is a debugging view, shown only in debug mode.
        let (img_w, img_h) = if self.debug.get() {
            (capture_size.width, capture_size.height)
        } else {
            (0.0, 0.0)
        };
        self.image_view.setHidden(!self.debug.get());
        if self.debug.get() {
            self.image_view.setImage(Some(&annotated_image(
                image, region, cursor_nx, img_w, img_h,
            )));
            // Image below the text, both left-aligned, top-padded.
            self.image_view.setFrame(CGRect {
                origin: CGPoint {
                    x: PADDING,
                    y: PADDING,
                },
                size: CGSize {
                    width: img_w,
                    height: img_h,
                },
            });
        }

        let content_w = label_w.max(img_w);
        let win_w = content_w + PADDING * 2.0;
        let win_h = label_h + img_h + PADDING * if self.debug.get() { 3.0 } else { 2.0 };
        self.label.setFrame(CGRect {
            origin: CGPoint {
                x: PADDING,
                // Above the debug image when there is one, else just inset.
                y: if self.debug.get() {
                    PADDING * 2.0 + img_h
                } else {
                    PADDING
                },
            },
            size: CGSize {
                width: label_w,
                height: label_h,
            },
        });

        let primary_height = primary_screen_height(self.mtm);
        let cocoa_cursor_x = cursor_x;
        let cocoa_cursor_y = primary_height - cursor_y;
        let bounds = screen_containing(self.mtm, cocoa_cursor_x, cocoa_cursor_y);

        let (mut origin_x, mut origin_y) = if self.debug.get() {
            (
                bounds.origin.x + bounds.size.width - win_w - DEBUG_MARGIN,
                bounds.origin.y + DEBUG_MARGIN,
            )
        } else {
            // Up-and-left of the cursor, with its bottom edge above the
            // capture strip (which extends half its height above the
            // cursor) so the popup never ends up in the next capture's OCR.
            (
                cocoa_cursor_x - GAP - win_w,
                cocoa_cursor_y + capture_size.height / 2.0 + SHADOW_CLEARANCE,
            )
        };
        origin_x = origin_x
            .max(bounds.origin.x + 4.0)
            .min(bounds.origin.x + bounds.size.width - win_w - 4.0);
        origin_y = origin_y
            .max(bounds.origin.y + 4.0)
            .min(bounds.origin.y + bounds.size.height - win_h - 4.0);

        let frame = CGRect {
            origin: CGPoint {
                x: origin_x,
                y: origin_y,
            },
            size: CGSize {
                width: win_w,
                height: win_h,
            },
        };
        self.resize_glass(win_w, win_h);
        self.window.setFrame_display(frame, true);
        self.window.orderFrontRegardless();
    }

    /// Resizes the glass backdrop to fill the window's new content size -
    /// called right before every `setFrame_display`, since the window's
    /// own auto-resizing doesn't extend to manually-added subviews.
    fn resize_glass(&self, width: f64, height: f64) {
        let frame = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize { width, height },
        };
        self.glass.setFrame(frame);
        self.backdrop.setFrame(frame);
    }

    /// Switches to the light or dark scheme from the settings: the glass
    /// takes the matching system look, the backdrop the scheme's background
    /// and opacity, and the text is re-colored on its next render.
    pub fn apply_theme(&self, dark: bool) {
        self.dark.set(dark);
        let config = crate::config::get();
        let scheme = config.scheme(dark);
        let name = unsafe {
            if dark {
                NSAppearanceNameDarkAqua
            } else {
                NSAppearanceNameAqua
            }
        };
        if let Some(appearance) = NSAppearance::appearanceNamed(name) {
            self.window.setAppearance(Some(&appearance));
        }
        self.backdrop
            .setFillColor(&color_from_hex(&scheme.background, 1.0 - scheme.glass));
        self.label
            .setTextColor(Some(&color_from_hex(&scheme.text, 1.0)));
        self.layout.borrow_mut().take();
    }

    /// Whether the dark scheme is the one applied.
    pub fn is_dark(&self) -> bool {
        self.dark.get()
    }

    /// Shows the popup pinned to the bottom-right with text only and no
    /// capture view. Debug mode uses this to get its status on screen even
    /// when the pipeline produces no frames at all - which is exactly the
    /// case worth seeing, since it means capture or OCR is failing.
    pub fn show_text(&self, html: &str) {
        let (label_w, label_h) = self.layout_for(html);
        self.image_view.setHidden(true);
        let win_w = label_w + PADDING * 2.0;
        let win_h = label_h + PADDING * 2.0;
        self.label.setFrame(CGRect {
            origin: CGPoint {
                x: PADDING,
                y: PADDING,
            },
            size: CGSize {
                width: label_w,
                height: label_h,
            },
        });
        let bounds = main_screen_frame(self.mtm);
        self.resize_glass(win_w, win_h);
        self.window.setFrame_display(
            CGRect {
                origin: CGPoint {
                    x: bounds.origin.x + bounds.size.width - win_w - DEBUG_MARGIN,
                    y: bounds.origin.y + DEBUG_MARGIN,
                },
                size: CGSize {
                    width: win_w,
                    height: win_h,
                },
            },
            true,
        );
        self.window.orderFrontRegardless();
    }

    /// The measured `(width, height)` for `html`, reusing the last
    /// measurement when the text hasn't changed - parsing the HTML and
    /// laying it out are tens of milliseconds for a long entry.
    fn layout_for(&self, html: &str) -> (f64, f64) {
        let cached = self
            .layout
            .borrow()
            .as_ref()
            .filter(|(h, ..)| h == html)
            .map(|&(_, w, h)| (w, h));
        match cached {
            Some(size) => size,
            None => {
                let size = self.set_text(html);
                *self.layout.borrow_mut() = Some((html.to_string(), size.0, size.1));
                size
            }
        }
    }

    /// Applies changed settings: the debug view comes and goes, and a new
    /// font or size means the cached measurement no longer holds.
    pub fn reload_settings(&self, debug: bool) {
        self.debug.set(debug);
        self.layout.borrow_mut().take();
    }

    /// Debug helper: the size [`Self::set_text`] measures for `html`.
    pub fn measure(&self, html: &str) -> (f64, f64) {
        self.set_text(html)
    }

    /// Sets the label's text and returns the `(width, height)` it needs.
    ///
    /// Asks the label's own cell, since that's what does the drawing:
    /// `NSTextField.sizeToFit()` ignores wrapping (it reports a single
    /// line's width, which clipped long definitions), and
    /// `NSAttributedString.boundingRect` measures the string on its own
    /// terms and comes out roughly twice the height the cell actually uses,
    /// leaving the popup with a large empty area under the text.
    fn set_text(&self, html: &str) -> (f64, f64) {
        let dark = self.dark.get();
        let html = crate::format::themed(html, crate::config::get().scheme(dark), dark);
        match html_to_attributed_string(&html) {
            Some(attr) => self.label.setAttributedStringValue(&attr),
            None => self.label.setStringValue(&NSString::from_str(&html)),
        }
        let Some(cell) = self.label.cell() else {
            return (MAX_WIDTH, 18.0);
        };
        let size = cell.cellSizeForBounds(CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize {
                width: MAX_WIDTH,
                height: 100_000.0,
            },
        });
        // A point of slack each way: the cell reports the width of its
        // longest line, and rounding it down would re-wrap that line.
        let width = (size.width.ceil() + 1.0).clamp(60.0, MAX_WIDTH);
        let height = (size.height.ceil() + 1.0).max(18.0);
        (width, height)
    }

    pub fn hide(&self) {
        self.window.orderOut(None);
    }

    /// Whether the popup currently has anything on screen to capture.
    pub fn is_visible(&self) -> bool {
        self.window.isVisible()
    }

    /// Captures the popup window's own on-screen content (even if it's
    /// occluded by other windows) and copies it to the general pasteboard,
    /// for reporting OCR bugs.
    pub fn copy_to_clipboard(&self) {
        let cocoa_frame = self.window.frame();
        let primary_height = primary_screen_height(self.mtm);
        let quartz_rect = CGRect {
            origin: CGPoint {
                x: cocoa_frame.origin.x,
                y: primary_height - (cocoa_frame.origin.y + cocoa_frame.size.height),
            },
            size: cocoa_frame.size,
        };
        let window_id = self.window.windowNumber() as u32;
        #[allow(deprecated)]
        let Some(cg_image) = CGWindowListCreateImage(
            quartz_rect,
            CGWindowListOption::OptionIncludingWindow,
            window_id,
            CGWindowImageOption::BoundsIgnoreFraming,
        ) else {
            return;
        };
        let native_w = CGImage::width(Some(&cg_image)) as f64;
        let native_h = CGImage::height(Some(&cg_image)) as f64;
        let nsimage = NSImage::initWithCGImage_size(
            NSImage::alloc(),
            &cg_image,
            CGSize {
                width: native_w,
                height: native_h,
            },
        );

        let pasteboard = NSPasteboard::generalPasteboard();
        pasteboard.clearContents();
        let writer: &ProtocolObject<dyn NSPasteboardWriting> = ProtocolObject::from_ref(&*nsimage);
        pasteboard.writeObjects(&NSArray::from_slice(&[writer]));
    }
}

/// Parses an HTML fragment (as produced by [`crate::format`]) into an
/// `NSAttributedString` via AppKit's built-in HTML importer, so the badge
/// styling actually renders instead of showing raw tags.
pub fn html_to_attributed_string(html: &str) -> Option<Retained<NSAttributedString>> {
    let data = NSData::with_bytes(html.as_bytes());
    let attributed = unsafe {
        NSAttributedString::initWithHTML_documentAttributes(
            NSAttributedString::alloc(),
            &data,
            None,
        )
    }?;
    Some(with_display_font(&attributed))
}

/// Restyles an imported string in [`crate::format::DISPLAY_FONT`], keeping
/// each run's own size.
///
/// The font can't just be named in the HTML: AppKit's importer resolves
/// other families fine (Helvetica, Hiragino Sans) but falls back to
/// Times for this one, whereas `NSFont(name:)` finds it without trouble -
/// so it's applied here, after the import, instead.
fn with_display_font(attributed: &NSAttributedString) -> Retained<NSAttributedString> {
    let styled = NSMutableAttributedString::alloc();
    let styled = NSMutableAttributedString::initWithAttributedString(styled, attributed);
    let mut i = 0usize;
    while i < styled.length() {
        let mut range = NSRange::new(0, 0);
        let font =
            unsafe { styled.attribute_atIndex_effectiveRange(NSFontAttributeName, i, &mut range) };
        let size = font
            .and_then(|f| f.downcast::<NSFont>().ok())
            .map(|f| f.pointSize())
            .unwrap_or(13.0);
        let display = crate::menubar::display_font(size);
        unsafe {
            styled.addAttribute_value_range(NSFontAttributeName, &display, range);
        }
        i = range.location + range.length.max(1);
    }
    styled.into_super()
}

/// The Quartz (top-left origin, y-down) -> Cocoa (bottom-left origin,
/// y-up) conversion is anchored to the *primary* screen (the one whose
/// frame origin is (0, 0)) regardless of which monitor a point is
/// actually on - `NSScreen.mainScreen` instead tracks keyboard focus,
/// which is unrelated and, with separate Spaces per display, can point at
/// a different monitor entirely.
fn primary_screen_height(mtm: MainThreadMarker) -> f64 {
    NSScreen::screens(mtm)
        .iter()
        .find(|s| {
            let f = s.frame();
            f.origin.x == 0.0 && f.origin.y == 0.0
        })
        .or_else(|| NSScreen::screens(mtm).iter().next())
        .map(|s| s.frame().size.height)
        .unwrap_or(1080.0)
}

/// The frame of the screen with keyboard focus, for the debug popup when
/// there's no cursor position to place it against.
fn main_screen_frame(mtm: MainThreadMarker) -> CGRect {
    NSScreen::mainScreen(mtm)
        .or_else(|| NSScreen::screens(mtm).iter().next())
        .map(|s| s.frame())
        .unwrap_or(CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize {
                width: 1920.0,
                height: 1080.0,
            },
        })
}

/// The cursor's position in the Quartz global coordinates the pipeline
/// uses (origin top-left, y-down), for the debug mode's timer, which has no
/// event to read a position from.
pub fn cursor_position(mtm: MainThreadMarker) -> (f64, f64) {
    let point = objc2_app_kit::NSEvent::mouseLocation();
    (point.x, primary_screen_height(mtm) - point.y)
}

/// The screen frame (Cocoa coordinates) containing `(x, y)`, or a
/// reasonable fallback if none matches.
fn screen_containing(mtm: MainThreadMarker, x: f64, y: f64) -> CGRect {
    NSScreen::screens(mtm)
        .iter()
        .map(|s| s.frame())
        .find(|f| {
            x >= f.origin.x
                && x <= f.origin.x + f.size.width
                && y >= f.origin.y
                && y <= f.origin.y + f.size.height
        })
        .unwrap_or(CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize {
                width: 1920.0,
                height: 1080.0,
            },
        })
}

/// Draws `image` scaled to `(display_w, display_h)` with `region`
/// (normalized, origin bottom-left) boxed in red and `cursor_nx`
/// (normalized x) drawn as a vertical line, for the debug overlay.
//
// lockFocus/unlockFocus are deprecated in favour of the block-based
// `NSImage(size:flipped:drawingHandler:)`, which needs a `block2` closure;
// this draws a fixed-size debug overlay once per frame, where the older
// pair is equivalent and simpler.
#[allow(deprecated)]
fn annotated_image(
    image: &CFRetained<CGImage>,
    region: Option<CGRect>,
    cursor_nx: f64,
    display_w: f64,
    display_h: f64,
) -> Retained<NSImage> {
    let native_w = CGImage::width(Some(image)) as f64;
    let native_h = CGImage::height(Some(image)) as f64;
    let source = NSImage::initWithCGImage_size(
        NSImage::alloc(),
        image,
        CGSize {
            width: native_w,
            height: native_h,
        },
    );

    let canvas = NSImage::initWithSize(
        NSImage::alloc(),
        CGSize {
            width: display_w,
            height: display_h,
        },
    );
    canvas.lockFocus();
    source.drawInRect(CGRect {
        origin: CGPoint { x: 0.0, y: 0.0 },
        size: CGSize {
            width: display_w,
            height: display_h,
        },
    });
    if let Some(r) = region {
        NSColor::redColor().set();
        let rect = CGRect {
            origin: CGPoint {
                x: r.origin.x * display_w,
                y: r.origin.y * display_h,
            },
            size: CGSize {
                width: r.size.width * display_w,
                height: r.size.height * display_h,
            },
        };
        NSBezierPath::strokeRect(rect);
    }
    NSColor::colorWithSRGBRed_green_blue_alpha(0.1, 0.8, 1.0, 0.9).set();
    let line_x = (cursor_nx * display_w).clamp(0.0, display_w - 2.0);
    NSBezierPath::fillRect(CGRect {
        origin: CGPoint { x: line_x, y: 0.0 },
        size: CGSize {
            width: 2.0,
            height: display_h,
        },
    });
    canvas.unlockFocus();
    canvas
}
