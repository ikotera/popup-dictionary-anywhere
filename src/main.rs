//! mouse-dict-ocr: hold the Command key over any on-screen text (not just
//! browser text, unlike Mouse Dictionary) to OCR the word/phrase under and
//! to the right of the cursor and show its definition from any
//! Dictionary.app dictionary, updating live as the cursor moves.

mod capture;
mod config;
mod dcs;
mod format;
mod lemma;
mod login_item;
mod menubar;
mod ocr;
mod permissions;
mod popup;
mod worker;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use core_foundation::base::TCFType;
use core_foundation::runloop::{CFRunLoop, kCFRunLoopCommonModes};
use core_graphics::event::{
    CGEventFlags, CGEventTap, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventType, CallbackResult, EventField,
};
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
use objc2_core_graphics::CGPreflightScreenCaptureAccess;

use crate::config::ModifierCombo;
use crate::dcs::DictionaryServices;
use crate::popup::Popup;
use crate::worker::{Content, Frame, Worker};

const CAPTURE_LEFT_MARGIN: f64 = 120.0;
// Right of the cursor stays 580pt; only the left margin grew.
const CAPTURE_WIDTH: f64 = CAPTURE_LEFT_MARGIN + 580.0;
const CAPTURE_HEIGHT: f64 = 60.0;

struct AppState {
    popup: Popup,
    worker: Worker,
    /// Whether the popup is currently switched on (the trigger toggles it).
    active: Cell<bool>,
    /// Incremented each time the popup is switched on, so frames the worker
    /// finishes for an earlier session are ignored.
    epoch: Cell<u64>,
    /// Whether the trigger combination is held right now.
    trigger_held: Cell<bool>,
    /// Whether the trigger has been held on its own since it went down - a
    /// key press or click while holding it means the user is typing a
    /// shortcut, not tapping the trigger.
    tap_pending: Cell<bool>,
    /// Same tracking as `trigger_held`/`tap_pending`, for the capture key -
    /// tapped to copy the popup's current content to the clipboard.
    capture_key_held: Cell<bool>,
    capture_tap_pending: Cell<bool>,
    captures: Cell<u64>,
    /// Counters and timestamps the debug popup reports. The event ones are
    /// what tell a dead event tap (nothing arrives at all) apart from a
    /// trigger that is seen but never completes a tap.
    flags_events: Cell<u64>,
    mouse_events: Cell<u64>,
    last_event_at: Cell<Option<Instant>>,
    frames: Cell<u64>,
    last_frame_at: Cell<Option<Instant>>,
    /// Whether the event tap was installed, and whether the configured
    /// dictionary was found.
    tap_ok: Cell<bool>,
    dict_ok: Cell<bool>,
    /// Whether Screen Recording is granted. Without it the capture quietly
    /// succeeds and returns the desktop picture with every other app's
    /// windows missing, so this has to be checked rather than inferred
    /// from a failed capture.
    screen_ok: Cell<bool>,
    /// How many times macOS has switched the tap off behind our back.
    tap_disabled: Cell<u64>,
    /// Whether the debug refresh timer is already scheduled.
    tick_scheduled: Cell<bool>,
}

impl AppState {
    fn new(popup: Popup, worker: Worker) -> Self {
        Self {
            popup,
            worker,
            active: Cell::new(false),
            epoch: Cell::new(0),
            trigger_held: Cell::new(false),
            tap_pending: Cell::new(false),
            capture_key_held: Cell::new(false),
            capture_tap_pending: Cell::new(false),
            captures: Cell::new(0),
            flags_events: Cell::new(0),
            mouse_events: Cell::new(0),
            last_event_at: Cell::new(None),
            frames: Cell::new(0),
            last_frame_at: Cell::new(None),
            tap_ok: Cell::new(false),
            dict_ok: Cell::new(dictionary_available()),
            screen_ok: Cell::new(CGPreflightScreenCaptureAccess()),
            tap_disabled: Cell::new(0),
            tick_scheduled: Cell::new(false),
        }
    }
}

/// Whether the configured dictionary is one of the installed ones.
fn dictionary_available() -> bool {
    let name = config::get().dictionary;
    DictionaryServices::load()
        .dictionaries
        .iter()
        .any(|d| d.short_name == name)
}

thread_local! {
    /// The app state, reachable from worker results delivered to the main
    /// thread and from the settings window.
    static APP: RefCell<Option<Rc<AppState>>> = const { RefCell::new(None) };
    /// The installed tap's mach port, so the callback can switch the tap
    /// back on after macOS disables it.
    static TAP_PORT: Cell<*mut std::ffi::c_void> =
        const { Cell::new(std::ptr::null_mut()) };
    /// Same, for the tap that watches the extra mouse buttons.
    static MOUSE_TAP_PORT: Cell<*mut std::ffi::c_void> =
        const { Cell::new(std::ptr::null_mut()) };
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    /// `CGEventTapEnable`, taking the tap's `CFMachPortRef`. The
    /// `core-graphics` crate declares this privately and only exposes it
    /// through `CGEventTap::enable`, which the callback can't reach.
    fn CGEventTapEnable(tap: *mut std::ffi::c_void, enable: bool);
}

#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {
    /// The only feedback the capture key gets: there's no toast that
    /// wouldn't itself end up in the screenshot it's confirming.
    fn NSBeep();
}

/// Called by the settings panel after the settings are saved.
pub fn settings_changed() {
    if let Some(app) = APP.with(|a| a.borrow().clone()) {
        let debug = config::get().debug;
        app.popup.reload_settings(debug);
        // The colors may have changed even if light/dark didn't.
        app.sync_theme(true);
        app.dict_ok.set(dictionary_available());
        if !debug && !app.active.get() {
            app.popup.hide();
        }
        app.start_debug_tick();
        if app.active.get() {
            app.worker.request_repeat();
        }
        menubar::set_running(app.active.get() || debug);
    }
}

/// How often the debug popup refreshes itself. It runs off a timer rather
/// than off cursor movement so it shows up - and keeps updating - even when
/// no events are arriving, which is the failure it exists to diagnose.
const DEBUG_TICK: Duration = Duration::from_millis(400);
/// How long without a frame before the debug popup falls back to showing
/// the status on its own.
const FRAME_TIMEOUT: Duration = Duration::from_millis(1200);

/// Left/right Command, Shift, Control and Option keycodes.
const MODIFIER_KEYCODES: [i64; 8] = [54, 55, 56, 60, 59, 62, 58, 61];

/// Whether `flags` is exactly `combo` - no other modifier held alongside it.
fn combo_held(combo: impl config::ModifierCombo, flags: CGEventFlags) -> bool {
    let (cmd, shift, ctrl, alt) = combo.modifiers();
    cmd == flags.contains(CGEventFlags::CGEventFlagCommand)
        && shift == flags.contains(CGEventFlags::CGEventFlagShift)
        && ctrl == flags.contains(CGEventFlags::CGEventFlagControl)
        && alt == flags.contains(CGEventFlags::CGEventFlagAlternate)
}

impl AppState {
    fn debug(&self) -> bool {
        config::get().debug
    }

    /// Whether the pipeline should be running: the user switched the popup
    /// on, or debug mode is keeping it up regardless.
    fn running(&self) -> bool {
        self.active.get() || self.debug()
    }

    /// Puts the popup on the light or dark scheme the settings call for -
    /// following the system's own setting in `Appearance::Auto`, which is
    /// checked here on every refresh rather than observed, since a refresh
    /// is the only time the difference would show. `force` re-applies it
    /// unchanged, for when the scheme's colors themselves were edited.
    fn sync_theme(&self, force: bool) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let dark = match config::get().appearance {
            config::Appearance::Auto => popup::system_dark(mtm),
            config::Appearance::Light => false,
            config::Appearance::Dark => true,
        };
        if force || dark != self.popup.is_dark() {
            self.popup.apply_theme(dark);
        }
    }

    /// Switches the popup on or off. On, it follows the cursor until it's
    /// switched off again. In debug mode the popup itself stays up either
    /// way, and this only changes what the status block reports.
    fn toggle(&self, x: f64, y: f64) {
        let active = !self.active.get();
        self.active.set(active);
        menubar::set_running(self.running());
        if active {
            self.sync_theme(false);
            self.screen_ok.set(CGPreflightScreenCaptureAccess());
            self.epoch.set(self.epoch.get() + 1);
            self.worker.request(x, y, self.epoch.get());
            // Nothing can come back until warm-up is done, which can take
            // minutes on the first launch of a new build; without this the
            // trigger would look dead. The first frame replaces it.
            if !self.worker.ready() && !self.debug() {
                self.popup.show_text(&warming_up_html());
            }
        } else {
            self.worker.cancel();
            if !self.debug() {
                self.popup.hide();
            }
        }
    }

    /// Starts the debug refresh timer if debug mode is on and it isn't
    /// already running.
    fn start_debug_tick(&self) {
        if self.debug() && !self.tick_scheduled.replace(true) {
            schedule_debug_tick();
        }
    }

    /// One debug refresh: ask for a frame at wherever the cursor is, and if
    /// none has arrived recently, put the status up on its own.
    fn debug_tick(&self, mtm: MainThreadMarker) {
        self.sync_theme(false);
        self.screen_ok.set(CGPreflightScreenCaptureAccess());
        let (x, y) = popup::cursor_position(mtm);
        self.worker.watchdog();
        self.worker.request(x, y, self.epoch.get());
        let stale = self
            .last_frame_at
            .get()
            .is_none_or(|t| t.elapsed() > FRAME_TIMEOUT);
        if stale {
            let rows = self.debug_status(None, x, y, None);
            let body = if !self.worker.ready() {
                warming_up_html()
            } else if self.screen_ok.get() {
                let (stage, elapsed) = self.worker.stage();
                let (ocr_failures, _) = self.worker.ocr_failures();
                if stage != worker::Stage::Idle && elapsed > FRAME_TIMEOUT {
                    format::warning_html(
                        "処理が止まっています",
                        &[&format!(
                            "{}が {:.0} 秒返ってきません。しばらくすると自動で再起動します。",
                            stage.label(),
                            elapsed.as_secs_f64()
                        )],
                    )
                } else if ocr_failures > 0 {
                    format::warning_html(
                        "文字認識に失敗しています",
                        &["キャプチャはできていますが、文字認識がエラーを返しています。"],
                    )
                } else {
                    format::warning_html(
                        "画面を読み取れていません",
                        &["カーソル周辺のキャプチャが返ってきません。"],
                    )
                }
            } else {
                self.screen_permission_html()
            };
            self.popup
                .show_text(&format::with_debug_status(&rows, &body));
        }
    }

    /// The `label: value` lines the debug popup shows above the definition.
    fn debug_status(
        &self,
        content: Option<&Content>,
        x: f64,
        y: f64,
        latency_ms: Option<f64>,
    ) -> Vec<(&'static str, String, bool)> {
        let config = config::get();
        let yes_no = |b: bool| if b { "はい" } else { "いいえ" };
        let mark = |b: bool| if b { "許可済み" } else { "未許可" };
        let permissions::Status {
            accessibility,
            input_monitoring: listen,
            ..
        } = permissions::Status::current();
        let screen = self.screen_ok.get();
        let app_active = MainThreadMarker::new()
            .map(|mtm| NSApplication::sharedApplication(mtm).isActive())
            .unwrap_or(false);
        let last_event = match self.last_event_at.get() {
            Some(t) => format!("{:.1}秒前", t.elapsed().as_secs_f64()),
            None => "一度も受信していません".to_string(),
        };
        let recognized = match content {
            None => "フレームなし".to_string(),
            Some(Content::Definition(_)) => "定義を表示中".to_string(),
            Some(Content::NoEntry(phrase)) => format!("{phrase:?} は辞書に該当なし"),
            Some(Content::NoWord) => "カーソル位置に文字を検出できず".to_string(),
        };
        let no_events = self.tap_ok.get() && self.last_event_at.get().is_none();
        vec![
            (
                "表示",
                format!(
                    "{}（デバッグモードのため常時表示）",
                    if self.active.get() { "ON" } else { "OFF" }
                ),
                false,
            ),
            (
                "起動キー",
                format!(
                    "{}／押下中 {}／タップ判定中 {}",
                    config.trigger.label(),
                    yes_no(self.trigger_held.get()),
                    yes_no(self.tap_pending.get()),
                ),
                false,
            ),
            (
                "起動マウスボタン",
                match config.mouse_trigger {
                    Some(button) => format!("ボタン {button}"),
                    None => "なし".to_string(),
                },
                false,
            ),
            (
                "キャプチャキー",
                format!(
                    "{}／押下中 {}／タップ判定中 {}／実行回数 {}",
                    config.capture_key.label(),
                    yes_no(self.capture_key_held.get()),
                    yes_no(self.capture_tap_pending.get()),
                    self.captures.get(),
                ),
                false,
            ),
            (
                "イベントタップ",
                format!(
                    "{}／修飾キー {} 件、マウス {} 件、最終受信 {}／OSによる無効化 {} 回",
                    if self.tap_ok.get() {
                        "登録済み"
                    } else {
                        "未登録"
                    },
                    self.flags_events.get(),
                    self.mouse_events.get(),
                    last_event,
                    self.tap_disabled.get(),
                ),
                !self.tap_ok.get() || no_events,
            ),
            (
                "許可",
                format!(
                    "アクセシビリティ {}／入力監視 {}／画面収録 {}",
                    mark(accessibility),
                    mark(listen),
                    mark(screen),
                ),
                !accessibility || !listen || !screen,
            ),
            (
                "アプリ",
                if app_active { "アクティブ" } else { "非アクティブ" }.to_string(),
                false,
            ),
            (
                "辞書",
                format!(
                    "{}{}",
                    config.dictionary,
                    if self.dict_ok.get() {
                        ""
                    } else {
                        "（インストールされていません）"
                    }
                ),
                !self.dict_ok.get(),
            ),
            ("カーソル", format!("{x:.0}, {y:.0}"), false),
            ("認識", recognized, false),
            (
                "更新",
                match latency_ms {
                    Some(ms) => format!("{} 回／直近の遅延 {ms:.0} ms", self.frames.get()),
                    None => format!("{} 回", self.frames.get()),
                },
                false,
            ),
            {
                let failures = self.worker.capture_failures();
                (
                    "キャプチャ",
                    if failures == 0 {
                        "正常".to_string()
                    } else {
                        format!("連続 {failures} 回失敗中")
                    },
                    failures > 0,
                )
            },
            {
                // If this ever climbs, "キャプチャ" above can look 正常
                // even though nothing is being processed at all: a panic
                // recovered here means the loop is back up for the *next*
                // word, but it also means one specific word just broke
                // something - see `worker::Shared::panics`'s own comment.
                let (count, last) = self.worker.panics();
                (
                    "パニック回復",
                    match (count, last) {
                        (0, _) => "0回".to_string(),
                        (n, Some(msg)) => format!("{n}回／直近: {msg}"),
                        (n, None) => format!("{n}回"),
                    },
                    count > 0,
                )
            },
            {
                let (stage, elapsed) = self.worker.stage();
                let (count, last) = self.worker.restarts();
                let now = match stage {
                    worker::Stage::Idle => "待機中".to_string(),
                    _ => format!("{} 実行中 {:.1} 秒", stage.label(), elapsed.as_secs_f64()),
                };
                (
                    "ワーカー",
                    match (count, last) {
                        (0, _) => now,
                        (n, Some(msg)) => format!("{now}／再起動 {n} 回（直近: {msg}）"),
                        (n, None) => format!("{now}／再起動 {n} 回"),
                    },
                    stage != worker::Stage::Idle && elapsed > FRAME_TIMEOUT,
                )
            },
            {
                let (failures, last) = self.worker.ocr_failures();
                let level = ocr::accuracy_status();
                (
                    "文字認識",
                    match (failures, last) {
                        (0, _) => format!("{level}／正常"),
                        (n, Some(msg)) => format!("{level}／連続 {n} 回失敗中／直近: {msg}"),
                        (n, None) => format!("{level}／連続 {n} 回失敗中"),
                    },
                    failures > 0,
                )
            },
            (
                "表示設定",
                format!("{} {:.0} pt", config.font_family, config.font_size),
                false,
            ),
        ]
    }

    /// The message shown instead of a definition when Screen Recording is
    /// missing. The capture still "works" without it - it just comes back
    /// as the desktop picture with every other window absent - so nothing
    /// else would tell the user why only blank wallpaper gets read.
    fn screen_permission_html(&self) -> String {
        format::warning_html(
            "画面収録が許可されていません",
            &[
                "他のウィンドウの文字を読み取れず、デスクトップの背景だけが取り込まれています。",
                "システム設定 > プライバシーとセキュリティ > 画面収録 で",
                "「どこでもポップアップ辞書」を追加して有効にしてください。",
                "その後、メニューバーのアイコンを右クリックして終了し、開き直す必要があります。",
            ],
        )
    }

    /// Tracks the trigger across `FlagsChanged` events, toggling on a tap -
    /// the trigger pressed and released with nothing else in between - so
    /// ordinary shortcuts like ⌘C don't switch the popup on and off.
    fn flags_changed(&self, flags: CGEventFlags, x: f64, y: f64) {
        self.flags_events.set(self.flags_events.get() + 1);
        self.last_event_at.set(Some(Instant::now()));
        let held = combo_held(config::get().trigger, flags);
        if held && !self.trigger_held.get() {
            self.trigger_held.set(true);
            self.tap_pending.set(true);
        } else if !held && self.trigger_held.get() {
            self.trigger_held.set(false);
            if self.tap_pending.replace(false) {
                self.toggle(x, y);
            }
        }

        let capture_held = combo_held(config::get().capture_key, flags);
        if capture_held && !self.capture_key_held.get() {
            self.capture_key_held.set(true);
            self.capture_tap_pending.set(true);
        } else if !capture_held && self.capture_key_held.get() {
            self.capture_key_held.set(false);
            if self.capture_tap_pending.replace(false) {
                self.capture();
            }
        }
    }

    /// Any key or click while the trigger or capture key is down means it
    /// wasn't a tap.
    fn other_input(&self) {
        self.tap_pending.set(false);
        self.capture_tap_pending.set(false);
    }

    /// Copies the popup's current content to the clipboard, for reporting
    /// bugs - a screenshot of exactly what it showed, cursor box and all in
    /// debug mode, without a separate screen-capture tool. A no-op (with an
    /// error beep) when there's nothing on screen to capture.
    fn capture(&self) {
        if !self.popup.is_visible() {
            unsafe { NSBeep() };
            return;
        }
        self.popup.copy_to_clipboard();
        self.captures.set(self.captures.get() + 1);
        // The popup itself can't show a "copied" toast without the copy
        // ending up in it, so a beep is the only in-band confirmation.
        unsafe { NSBeep() };
    }

    /// An extra mouse button (CG numbering, 0 = left) went down or up.
    /// Returns whether it's the configured trigger button, in which case it
    /// toggles the popup on the press and both events are swallowed - left
    /// to through, button 4 or 5 would also go back/forward in a browser.
    fn other_mouse(&self, cg_button: i64, down: bool, x: f64, y: f64) -> bool {
        self.last_event_at.set(Some(Instant::now()));
        let is_trigger = config::get()
            .mouse_trigger
            .is_some_and(|button| i64::from(button) == cg_button + 1);
        if is_trigger {
            if down {
                self.toggle(x, y);
            }
        } else if down {
            self.other_input();
        }
        is_trigger
    }

    /// Switches an event tap back on after macOS disabled it.
    fn reenable_tap(&self, mouse_tap: bool) {
        self.tap_disabled.set(self.tap_disabled.get() + 1);
        let port = if mouse_tap {
            MOUSE_TAP_PORT.with(|port| port.get())
        } else {
            TAP_PORT.with(|port| port.get())
        };
        if !port.is_null() {
            unsafe { CGEventTapEnable(port, true) };
        }
    }

    fn mouse_moved(&self, x: f64, y: f64) {
        self.mouse_events.set(self.mouse_events.get() + 1);
        self.last_event_at.set(Some(Instant::now()));
        if self.running() {
            self.worker.watchdog();
            self.worker.request(x, y, self.epoch.get());
        }
    }

    /// Shows a frame the worker finished (main thread).
    fn show_frame(&self, frame: Frame) {
        let debug = self.debug();
        if !self.running() || frame.epoch != self.epoch.get() {
            return;
        }
        self.sync_theme(false);
        self.frames.set(self.frames.get() + 1);
        self.last_frame_at.set(Some(Instant::now()));
        let latency = frame.requested_at.elapsed().as_secs_f64() * 1000.0;
        let size = frame.rect.size;
        let body = if !self.screen_ok.get() {
            Some(self.screen_permission_html())
        } else {
            match &frame.content {
                Content::Definition(html) => Some(html.clone()),
                Content::NoEntry(phrase) if debug => Some(format::plain_html(&format!(
                    "（辞書に {phrase:?} の項目がありません）"
                ))),
                Content::NoWord if debug => {
                    Some(format::plain_html("（カーソル位置に文字が見つかりません）"))
                }
                _ => None,
            }
        };
        let Some(body) = body else {
            return self.popup.hide();
        };
        let html = if debug {
            let rows = self.debug_status(Some(&frame.content), frame.x, frame.y, Some(latency));
            format::with_debug_status(&rows, &body)
        } else {
            body
        };
        self.popup.show(
            frame.x,
            frame.y,
            &html,
            &frame.image,
            size,
            frame.nx,
            frame.region,
        );
    }
}

/// Shown while the worker is still loading Vision and the dictionary.
fn warming_up_html() -> String {
    format::warning_html(
        "準備中です",
        &[
            "文字認識と辞書を読み込んでいます。",
            "通常は数秒で終わります。高精度の文字認識はその後、裏で準備されます。",
        ],
    )
}

/// Re-arms the debug refresh timer for as long as debug mode is on.
fn schedule_debug_tick() {
    let when = dispatch2::DispatchTime::try_from(DEBUG_TICK).unwrap();
    let _ = dispatch2::DispatchQueue::main().after(when, move || {
        let Some(app) = APP.with(|a| a.borrow().clone()) else {
            return;
        };
        if !app.debug() {
            app.tick_scheduled.set(false);
            return;
        }
        if let Some(mtm) = MainThreadMarker::new() {
            app.debug_tick(mtm);
        }
        schedule_debug_tick();
    });
}

/// One-shot pipeline test: capture+OCR+lookup at a fixed screen point and
/// print the result, without installing the key hook or showing the popup
/// UI. Useful for validating capture/OCR/dictionary lookup in isolation,
/// since modifier-only key holds can't easily be synthesized for an
/// end-to-end UI test. Usage: `mouse-dict-ocr --test-point X Y [dict-name]`.
fn run_test_point(x: f64, y: f64, dict_name_arg: Option<String>) {
    println!(
        "screen recording access: {}",
        CGPreflightScreenCaptureAccess()
    );
    let dict_services = DictionaryServices::load();
    let available: Vec<&str> = dict_services
        .dictionaries
        .iter()
        .map(|d| d.short_name.as_str())
        .collect();
    println!("available dictionaries: {available:?}");
    let dict_name = dict_name_arg.unwrap_or_else(|| config::get().dictionary);
    println!("using dictionary: {dict_name:?}");

    let Some((image, rect)) =
        capture::capture_region(x, y, CAPTURE_LEFT_MARGIN, CAPTURE_WIDTH, CAPTURE_HEIGHT)
    else {
        println!("capture_region returned None (check Screen Recording permission)");
        return;
    };
    println!("captured rect: {rect:?}");
    ocr::debug_dump(&image);

    let nx = (x - rect.origin.x) / rect.size.width;
    let ny = 1.0 - (y - rect.origin.y) / rect.size.height;
    match ocr::word_and_phrase_at(&image, nx, ny) {
        Some(hit) => {
            println!(
                "OCR phrase candidate: {:?} region={:?}",
                hit.phrase, hit.region
            );
            match dict_services.find(&dict_name) {
                Some(dict) => {
                    let entries = dcs::lookup_all(dict, &hit.phrase);
                    if entries.is_empty() {
                        println!("no dictionary entry found for {:?}", hit.phrase);
                    }
                    for (headword, definition, markup) in &entries {
                        println!("matched headword: {headword:?}");
                        println!("definition:\n{definition}\n");
                        println!("markup: {}", if markup.is_some() { "yes" } else { "no" });
                    }
                }
                None => println!("dictionary {dict_name:?} not found"),
            }
        }
        None => println!("OCR found no word at/right of the cursor point"),
    }
}

/// Loads a PNG as a `CGImage`, for the debug modes that work on a file
/// instead of the screen.
fn load_png(path: &str) -> objc2_core_foundation::CFRetained<objc2_core_graphics::CGImage> {
    let path = std::ffi::CString::new(path).expect("path");
    unsafe {
        let provider =
            objc2_core_graphics::CGDataProvider::with_filename(path.as_ptr()).expect("open PNG");
        objc2_core_graphics::CGImage::with_png_data_provider(
            Some(&provider),
            std::ptr::null(),
            false,
            objc2_core_graphics::CGColorRenderingIntent::RenderingIntentDefault,
        )
        .expect("decode PNG")
    }
}

fn main() {
    let mtm = MainThreadMarker::new().expect("must run on the main thread");

    let raw_args: Vec<String> = std::env::args().collect();
    let debug_flag = raw_args.iter().any(|a| a == "--debug");
    let fast_ocr_flag = raw_args.iter().any(|a| a == "--fast-ocr");
    let args: Vec<String> = raw_args
        .iter()
        .filter(|a| *a != "--debug" && *a != "--fast-ocr")
        .cloned()
        .collect();
    let mode = args.get(1).map(String::as_str);

    if mode == Some("--test-screens") {
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        for screen in objc2_app_kit::NSScreen::screens(mtm).iter() {
            println!("screen frame={:?}", screen.frame());
        }
        println!(
            "mainScreen frame={:?}",
            objc2_app_kit::NSScreen::mainScreen(mtm).map(|s| s.frame())
        );
        return;
    }
    if mode == Some("--scan-markers") {
        // --scan-markers WORDLIST_FILE [dict]: development tool. Looks up
        // every word in WORDLIST_FILE (one per line) and reports any
        // "<1-2 Han chars>-<digits>" run format::match_sense_marker
        // doesn't already recognize - a candidate for a part-of-speech
        // category this module hasn't been taught about yet, the same
        // shape of bug fixed for "定"/"不"/"連結". See
        // format::scan_unknown_markers's own doc comment for why this
        // stays a manual-review tool rather than an automatic fallback:
        // ordinary text can coincidentally have the same shape (a
        // negative-Celsius melting point reads as "融点-27").
        let usage = "usage: --scan-markers WORDLIST_FILE [dict]";
        let path = args.get(2).expect(usage);
        let dict_name = args.get(3).cloned().unwrap_or_else(|| config::get().dictionary);
        let dict_services = DictionaryServices::load();
        let Some(dict) = dict_services.find(&dict_name) else {
            println!("dictionary {dict_name:?} not found");
            return;
        };
        let words = std::fs::read_to_string(path).expect("read wordlist");
        let mut scanned = 0u32;
        let mut hits: std::collections::BTreeMap<String, String> = Default::default();
        for word in words.lines().map(str::trim).filter(|w| !w.is_empty()) {
            scanned += 1;
            for (headword, definition, _markup) in dcs::lookup_all(dict, word) {
                for candidate in format::scan_unknown_markers(&definition) {
                    hits.entry(candidate).or_insert_with(|| headword.clone());
                }
            }
            if scanned % 500 == 0 {
                eprintln!("...{scanned} words scanned, {} candidates so far", hits.len());
            }
        }
        println!("scanned {scanned} words, {} unique candidates:", hits.len());
        for (hit, headword) in &hits {
            println!("  [{headword}] {hit}");
        }
        return;
    }
    if mode == Some("--test-lemma") {
        let word = args.get(2).expect("usage: --test-lemma WORD");
        println!("lemma: {:?}", lemma::base_form(word));
        return;
    }
    if mode == Some("--test-markup-parse") {
        // --test-markup-parse WORD MARKUP_FILE: exercises the markup
        // parser/renderer (format::render_markup) on an already-saved
        // DCSCopyDefinitionMarkup result, without calling
        // DCSCopyDefinitionMarkup itself - see dcs::lookup_markup's own
        // doc comment for why that call is currently disabled.
        let usage = "usage: --test-markup-parse WORD MARKUP_FILE";
        let word = args.get(2).expect(usage);
        let path = args.get(3).expect(usage);
        let markup = std::fs::read_to_string(path).expect("read markup file");
        match format::render_markup(word, &markup) {
            Some(html) => {
                let wrapped = format!(
                    "<html><head><meta charset=\"utf-8\"></head><body><div>{html}</div></body></html>"
                );
                let app = NSApplication::sharedApplication(mtm);
                app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
                match popup::html_to_attributed_string(&wrapped) {
                    Some(attr) => println!("round-tripped plain text:\n{}", attr.string()),
                    None => println!("NSAttributedString(html:) returned nil"),
                }
            }
            None => println!("render_markup returned None (no senses found)"),
        }
        return;
    }
    if mode == Some("--test-format") {
        // --test-format WORD [dict]: print the raw definition(s), the HTML
        // built from them, and the text that HTML renders back to.
        // NSApplication::sharedApplication must run before anything calls
        // DCSCopyDefinitionMarkup, or it segfaults - see dcs::lookup_markup.
        NSApplication::sharedApplication(mtm);
        let word = args.get(2).expect("usage: --test-format WORD [dict]");
        let dict_services = DictionaryServices::load();
        let dict_name = args
            .get(3)
            .cloned()
            .unwrap_or_else(|| config::get().dictionary);
        let Some(dict) = dict_services.find(&dict_name) else {
            println!("dictionary {dict_name:?} not found");
            return;
        };
        let entries = dcs::lookup_all(dict, word);
        if entries.is_empty() {
            println!("no entry for {word:?}");
            return;
        }
        for (headword, definition, markup) in &entries {
            println!("raw definition for {headword:?}:\n{definition}\n");
            match markup {
                Some(m) => println!("markup fetched ({} bytes)\n", m.len()),
                None => println!("markup: none (falls back to the plain-text parse)\n"),
            }
        }
        let html = format::to_badged_html(&entries);
        println!("badged html:\n{html}\n");
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        match popup::html_to_attributed_string(&html) {
            Some(attr) => println!("round-tripped plain text:\n{}", attr.string()),
            None => println!("NSAttributedString(html:) returned nil"),
        }
        return;
    }
    if mode == Some("--test-measure") {
        // --test-measure WORD: the size the popup measures for a definition.
        let word = args.get(2).expect("usage: --test-measure WORD");
        let dict_services = DictionaryServices::load();
        let dict_name = config::get().dictionary;
        let Some(dict) = dict_services.find(&dict_name) else {
            println!("dictionary {dict_name:?} not found");
            return;
        };
        let entries = dcs::lookup_all(dict, word);
        let html = format::to_badged_html(&entries);
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        let popup = Popup::new(mtm, debug_flag);
        let (w, h) = popup.measure(&html);
        println!(
            "entries={} html={} bytes -> label {w:.1} x {h:.1}",
            entries.len(),
            html.len()
        );
        return;
    }
    if mode == Some("--save-capture") {
        // --save-capture X Y W H PATH: save a screen rect as PNG, in the
        // same Quartz coordinates the pipeline uses.
        use objc2::AnyThread;
        use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep};
        use objc2_core_foundation::{CGPoint, CGRect, CGSize};
        let usage = "usage: --save-capture X Y W H PATH";
        let nums: Vec<f64> = (2..6)
            .map(|i| args.get(i).expect(usage).parse().unwrap())
            .collect();
        let path = args.get(6).expect(usage);
        let rect = CGRect {
            origin: CGPoint {
                x: nums[0],
                y: nums[1],
            },
            size: CGSize {
                width: nums[2],
                height: nums[3],
            },
        };
        let image = capture::capture_rect(rect).expect("capture failed");
        let rep = NSBitmapImageRep::initWithCGImage(NSBitmapImageRep::alloc(), &image);
        let data = unsafe {
            rep.representationUsingType_properties(
                NSBitmapImageFileType::PNG,
                &objc2_foundation::NSDictionary::new(),
            )
        }
        .expect("PNG encode failed");
        std::fs::write(path, data.to_vec()).expect("write failed");
        println!("saved {path}");
        return;
    }
    if mode == Some("--test-image") {
        // --test-image PNG NX NY: OCR a PNG and print the phrase picked at a
        // normalized point (0..1, origin top-left).
        let usage = "usage: --test-image PNG NX NY";
        let image = load_png(args.get(2).expect(usage));
        let nx: f64 = args.get(3).expect(usage).parse().unwrap();
        let ny: f64 = args.get(4).expect(usage).parse().unwrap();
        ocr::debug_dump(&image);
        match ocr::word_and_phrase_at(&image, nx, 1.0 - ny) {
            Some(hit) => println!("phrase: {:?}\nregion: {:?}", hit.phrase, hit.region),
            None => println!("no word at point"),
        }
        return;
    }
    if mode == Some("--bench") {
        // --bench PNG NX NY PHRASE: time each pipeline stage.
        let usage = "usage: --bench PNG NX NY PHRASE";
        let image = load_png(args.get(2).expect(usage));
        let nx: f64 = args.get(3).expect(usage).parse().unwrap();
        let ny: f64 = args.get(4).expect(usage).parse().unwrap();
        let phrase = args.get(5).expect(usage).clone();
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        let time = |label: &str, n: u32, f: &mut dyn FnMut()| {
            f();
            let t = Instant::now();
            for _ in 0..n {
                f();
            }
            println!(
                "{label:<28} {:>8.1} ms",
                t.elapsed().as_secs_f64() * 1000.0 / n as f64
            );
        };
        time("capture", 10, &mut || {
            capture::capture_region(
                400.0,
                300.0,
                CAPTURE_LEFT_MARGIN,
                CAPTURE_WIDTH,
                CAPTURE_HEIGHT,
            );
        });
        time("ocr", 5, &mut || {
            ocr::word_and_phrase_at(&image, nx, 1.0 - ny);
        });
        let dict_services = DictionaryServices::load();
        let dict_name = config::get().dictionary;
        let dict = dict_services.find(&dict_name).expect("dictionary");
        let mut entries = Vec::new();
        time("dcs::lookup_all", 5, &mut || {
            entries = dcs::lookup_all(dict, &phrase);
        });
        let mut html = String::new();
        time("format::to_badged_html", 20, &mut || {
            html = format::to_badged_html(&entries);
        });
        time("html -> NSAttributedString", 5, &mut || {
            popup::html_to_attributed_string(&html);
        });
        let popup = Popup::new(mtm, debug_flag);
        let size = objc2_core_foundation::CGSize {
            width: CAPTURE_WIDTH,
            height: CAPTURE_HEIGHT,
        };
        time("popup.show", 5, &mut || {
            popup.show(400.0, 300.0, &html, &image, size, nx, None);
        });
        return;
    }
    if mode == Some("--test-point") {
        let usage = "usage: --test-point X Y [dict]";
        let x: f64 = args.get(2).expect(usage).parse().unwrap();
        let y: f64 = args.get(3).expect(usage).parse().unwrap();
        run_test_point(x, y, args.get(4).cloned());
        return;
    }
    if mode == Some("--test-region") {
        let usage = "usage: --test-region X Y W H";
        let x: f64 = args.get(2).expect(usage).parse().unwrap();
        let y: f64 = args.get(3).expect(usage).parse().unwrap();
        let w: f64 = args.get(4).expect(usage).parse().unwrap();
        let h: f64 = args.get(5).expect(usage).parse().unwrap();
        match capture::capture_region(x + w / 2.0, y + h / 2.0, w / 2.0, w, h) {
            Some((image, rect)) => {
                println!("rect: {rect:?}");
                ocr::debug_dump(&image);
            }
            None => println!("capture failed"),
        }
        return;
    }
    if mode == Some("--test-popup") {
        // --test-popup X Y [dict]: show the popup for one screen point and
        // keep the app running for 10s so it can be looked at.
        let usage = "usage: --test-popup X Y [dict]";
        let x: f64 = args.get(2).expect(usage).parse().unwrap();
        let y: f64 = args.get(3).expect(usage).parse().unwrap();
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        let dict_services = DictionaryServices::load();
        let dict_name = args
            .get(4)
            .cloned()
            .unwrap_or_else(|| config::get().dictionary);
        let Some((image, rect)) =
            capture::capture_region(x, y, CAPTURE_LEFT_MARGIN, CAPTURE_WIDTH, CAPTURE_HEIGHT)
        else {
            println!("capture failed");
            return;
        };
        let nx = (x - rect.origin.x) / rect.size.width;
        let ny = 1.0 - (y - rect.origin.y) / rect.size.height;
        let hit = ocr::word_and_phrase_at(&image, nx, ny);
        let html = match (&hit, dict_services.find(&dict_name)) {
            (Some(hit), Some(dict)) => {
                let entries = dcs::lookup_all(dict, &hit.phrase);
                if entries.is_empty() {
                    format::plain_html(&format!("(no dictionary entry for {:?})", hit.phrase))
                } else {
                    format::to_badged_html(&entries)
                }
            }
            _ => format::plain_html("(no word here)"),
        };
        let popup = Popup::new(mtm, debug_flag);
        popup.show(x, y, &html, &image, rect.size, nx, hit.map(|h| h.region));
        if raw_args.iter().any(|a| a == "--copy") {
            popup.copy_to_clipboard();
            println!("popup copied to clipboard");
        }
        println!("popup shown; running the app loop for 10s for inspection");
        unsafe {
            libc::alarm(10);
        }
        app.run();
        return;
    }
    if mode == Some("--show-settings") {
        // Opens the settings window directly, without the event tap.
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        // Kept alive for the lifetime of the app.
        let _menu_bar = menubar::install(mtm);
        // The panel hangs off the status item, which only has a window once
        // the run loop has had a turn - the same as when it's clicked.
        let when = dispatch2::DispatchTime::try_from(Duration::from_millis(300)).unwrap();
        let _ = dispatch2::DispatchQueue::main().after(when, menubar::open_settings);
        app.run();
        return;
    }
    if mode == Some("--bench-live") {
        run_bench_live(mtm, &args, debug_flag, fast_ocr_flag);
        return;
    }

    // Ask before installing the tap. A tap created without Input
    // Monitoring still installs, but only ever sees events addressed to
    // this app, so the trigger would work only while the app is active.
    let permission_status = permissions::request_missing();

    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);

    // Settings win; the CLI flags stay as overrides for a terminal run.
    if debug_flag {
        let mut config = config::get();
        config.debug = true;
        config::set(config);
    }
    if let Some(name) = args
        .get(1)
        .cloned()
        .or_else(|| std::env::var("MOUSE_DICT_NAME").ok())
    {
        let mut config = config::get();
        config.dictionary = name;
        config::set(config);
    }
    let config = config::get();
    eprintln!(
        "どこでもポップアップ辞書 {}: 辞書『{}』、起動キー {}（タップで表示/非表示）",
        config::VERSION,
        config.dictionary,
        config.trigger.label()
    );

    ocr::set_fast(fast_ocr_flag);
    let worker = Worker::spawn(
        worker::CaptureSize {
            left_margin: CAPTURE_LEFT_MARGIN,
            width: CAPTURE_WIDTH,
            height: CAPTURE_HEIGHT,
        },
        |frame| {
            let app = APP.with(|a| a.borrow().clone());
            if let Some(app) = app {
                app.show_frame(frame);
            }
        },
    );
    let state = Rc::new(AppState::new(Popup::new(mtm, config.debug), worker));
    APP.with(|a| *a.borrow_mut() = Some(state.clone()));
    // Kept alive for the lifetime of the app.
    let _menu_bar = menubar::install(mtm);
    // Debug mode shows the popup from the start, without waiting for the
    // trigger, so the status is on screen even if the trigger never works.
    state.epoch.set(1);
    state.start_debug_tick();
    menubar::set_running(state.running());

    // SAFETY: the tap is only added to this thread's run loop and is never
    // handed to other code, so the callback - which captures a non-Send
    // `Rc<AppState>` - can only run on this thread, and the tap is dropped
    // at the end of `main`, before `state` goes away.
    let tap = unsafe {
        CGEventTap::new_unchecked(
            CGEventTapLocation::Session,
            CGEventTapPlacement::HeadInsertEventTap,
            CGEventTapOptions::ListenOnly,
            vec![
                CGEventType::FlagsChanged,
                CGEventType::MouseMoved,
                CGEventType::KeyDown,
                CGEventType::LeftMouseDown,
                CGEventType::RightMouseDown,
            ],
            |_proxy, etype, event| {
                let loc = event.location();
                match etype {
                    CGEventType::FlagsChanged => {
                        state.flags_changed(event.get_flags(), loc.x, loc.y)
                    }
                    CGEventType::MouseMoved => state.mouse_moved(loc.x, loc.y),
                    CGEventType::KeyDown => {
                        // Modifier keys arrive as FlagsChanged; a KeyDown for one
                        // is something synthetic, and shouldn't count as "the
                        // user typed a shortcut".
                        let keycode =
                            event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE);
                        if !MODIFIER_KEYCODES.contains(&keycode) {
                            state.other_input();
                        }
                    }
                    CGEventType::LeftMouseDown | CGEventType::RightMouseDown => state.other_input(),
                    // macOS switches a tap off if its callback ever takes too
                    // long (or after certain user input) and tells it so
                    // through these. Nothing else says the trigger has gone
                    // dead, so without switching it back on the app just
                    // silently stops responding until it's relaunched.
                    CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput => {
                        state.reenable_tap(false)
                    }
                    _ => {}
                }
                CallbackResult::Keep
            },
        )
    };
    let Ok(tap) = tap else {
        // Without the tap the trigger can't work, but the menu-bar item and
        // its settings still should - the user needs them to find out why.
        eprintln!(
            "イベントタップを登録できませんでした。システム設定 > プライバシーとセキュリティ > \
             入力監視 と アクセシビリティ で許可してから起動し直してください。"
        );
        permissions::show_missing_permissions_alert(mtm, permission_status);
        app.run();
        return;
    };
    let source = tap
        .mach_port()
        .create_runloop_source(0)
        .expect("run loop source");
    CFRunLoop::get_current().add_source(&source, unsafe { kCFRunLoopCommonModes });
    tap.enable();
    TAP_PORT.with(|port| port.set(tap.mach_port().as_concrete_TypeRef().cast()));
    state.tap_ok.set(true);

    // The extra mouse buttons get a tap of their own: swallowing the trigger
    // button's clicks needs an active (filtering) tap, and keeping it to
    // just these events leaves mouse moves and keystrokes on the passive
    // tap above, where a slow callback can't hold up the user's input.
    // SAFETY: as for the tap above.
    let mouse_tap = unsafe {
        CGEventTap::new_unchecked(
            CGEventTapLocation::Session,
            CGEventTapPlacement::HeadInsertEventTap,
            CGEventTapOptions::Default,
            vec![CGEventType::OtherMouseDown, CGEventType::OtherMouseUp],
            |_proxy, etype, event| {
                let loc = event.location();
                let button = event.get_integer_value_field(EventField::MOUSE_EVENT_BUTTON_NUMBER);
                let swallow = match etype {
                    CGEventType::OtherMouseDown => state.other_mouse(button, true, loc.x, loc.y),
                    CGEventType::OtherMouseUp => state.other_mouse(button, false, loc.x, loc.y),
                    CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput => {
                        state.reenable_tap(true);
                        false
                    }
                    _ => false,
                };
                if swallow {
                    CallbackResult::Drop
                } else {
                    CallbackResult::Keep
                }
            },
        )
    };
    // Without it only the mouse-button trigger is lost; the keyboard one
    // above still works, so this isn't worth an alert of its own.
    let _mouse_source = mouse_tap.as_ref().ok().map(|mouse_tap| {
        let source = mouse_tap
            .mach_port()
            .create_runloop_source(0)
            .expect("run loop source");
        CFRunLoop::get_current().add_source(&source, unsafe { kCFRunLoopCommonModes });
        mouse_tap.enable();
        MOUSE_TAP_PORT.with(|port| port.set(mouse_tap.mach_port().as_concrete_TypeRef().cast()));
        source
    });
    // The tap is in place, but may not see anything outside this app, and
    // may have nothing to read - and none of that changes until a relaunch.
    permissions::show_missing_permissions_alert(mtm, permission_status);
    app.run();
}

/// `--bench-live X Y [SECONDS] [PNG]`: drives the real worker and popup with
/// a synthetic 120 Hz cursor sweep from `(X, Y)`, optionally over a PNG shown
/// in a window there, and reports how often and how fresh the updates are. A
/// negative SECONDS holds the cursor still instead of sweeping, to leave one
/// popup up for inspection.
fn run_bench_live(mtm: MainThreadMarker, args: &[String], debug: bool, fast_ocr: bool) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static FRAMES: AtomicU64 = AtomicU64::new(0);
    static LATENCY_US: AtomicU64 = AtomicU64::new(0);
    static MAX_LATENCY_US: AtomicU64 = AtomicU64::new(0);

    let usage = "usage: --bench-live X Y [SECONDS] [PNG]";
    let x0: f64 = args.get(2).expect(usage).parse().unwrap();
    let y0: f64 = args.get(3).expect(usage).parse().unwrap();
    let secs: f64 = args.get(4).map(|s| s.parse().unwrap()).unwrap_or(3.0);
    ocr::set_fast(fast_ocr);

    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);

    // Optional PNG shown in a window whose left edge is 40pt left of X and
    // vertically centred on Y, so the sweep reads static text.
    let _text_window = args.get(5).map(|png| {
        use objc2::{AnyThread, MainThreadOnly};
        use objc2_app_kit::{
            NSBackingStoreType, NSImage, NSImageView, NSWindow, NSWindowStyleMask,
        };
        use objc2_core_foundation::{CGPoint, CGRect};
        let image = NSImage::initWithContentsOfFile(
            NSImage::alloc(),
            &objc2_foundation::NSString::from_str(png),
        )
        .expect("can't load PNG");
        let size = image.size();
        let primary_h = objc2_app_kit::NSScreen::screens(mtm)
            .iter()
            .find(|s| s.frame().origin.x == 0.0 && s.frame().origin.y == 0.0)
            .map(|s| s.frame().size.height)
            .unwrap();
        let frame = CGRect {
            origin: CGPoint {
                x: x0 - 40.0,
                y: primary_h - y0 - size.height / 2.0,
            },
            size,
        };
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                frame,
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        window.setLevel(objc2_app_kit::NSFloatingWindowLevel);
        let view = NSImageView::imageViewWithImage(&image, mtm);
        window.setContentView(Some(&view));
        window.orderFrontRegardless();
        window
    });

    let worker = Worker::spawn(
        worker::CaptureSize {
            left_margin: CAPTURE_LEFT_MARGIN,
            width: CAPTURE_WIDTH,
            height: CAPTURE_HEIGHT,
        },
        |frame| {
            let us = frame.requested_at.elapsed().as_micros() as u64;
            FRAMES.fetch_add(1, Ordering::Relaxed);
            LATENCY_US.fetch_add(us, Ordering::Relaxed);
            MAX_LATENCY_US.fetch_max(us, Ordering::Relaxed);
            let app = APP.with(|a| a.borrow().clone());
            if let Some(app) = app {
                app.show_frame(frame);
            }
        },
    );
    let state = Rc::new(AppState::new(Popup::new(mtm, debug), worker));
    state.active.set(true);
    state.epoch.set(1);
    APP.with(|a| *a.borrow_mut() = Some(state));

    // A dispatch-queue feed stands in for the event tap, delivering
    // positions on the main thread like real mouse-move events.
    fn feed(start: Instant, x0: f64, y0: f64, secs: f64) {
        use std::sync::atomic::Ordering;
        let t = start.elapsed().as_secs_f64();
        if t >= secs.abs() {
            let n = FRAMES.load(Ordering::Relaxed).max(1);
            println!(
                "{} popup updates in {:.1}s = {:.1}/s, latency avg {:.0} ms, max {:.0} ms",
                FRAMES.load(Ordering::Relaxed),
                secs.abs(),
                FRAMES.load(Ordering::Relaxed) as f64 / secs.abs(),
                LATENCY_US.load(Ordering::Relaxed) as f64 / n as f64 / 1000.0,
                MAX_LATENCY_US.load(Ordering::Relaxed) as f64 / 1000.0,
            );
            std::process::exit(0);
        }
        let app = APP.with(|a| a.borrow().clone()).unwrap();
        // Negative SECONDS holds the cursor still instead of sweeping.
        let x = if secs < 0.0 {
            x0
        } else {
            x0 + (t * 120.0) % 500.0
        };
        app.mouse_moved(x, y0);
        let when = dispatch2::DispatchTime::try_from(Duration::from_micros(8333)).unwrap();
        let _ = dispatch2::DispatchQueue::main().after(when, move || feed(start, x0, y0, secs));
    }
    // Start after the worker's warm-up, as a real trigger press would.
    let warm = dispatch2::DispatchTime::try_from(Duration::from_secs(2)).unwrap();
    let _ =
        dispatch2::DispatchQueue::main().after(warm, move || feed(Instant::now(), x0, y0, secs));
    app.run();
}
