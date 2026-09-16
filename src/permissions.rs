//! The three permissions the app needs: asking for them, and explaining
//! when they're missing.
//!
//! - **Input Monitoring** lets the listen-only event tap see the trigger key
//!   and the cursor system-wide. Without it the tap is still created, but
//!   only receives events addressed to this app - so the trigger works while
//!   the settings panel is open (the app is active then) and nowhere else.
//!   Accessibility does not stand in for it.
//! - **Accessibility** is checked as well, since macOS has accepted it for
//!   event taps in some versions and it's cheap to ask for.
//! - **Screen Recording** lets the capture include other apps' windows.
//!   Without it the capture still succeeds, but holds only the desktop
//!   picture.
//!
//! Screen Recording and Input Monitoring each have a request call that
//! shows macOS's own prompt the first time; Accessibility is asked for
//! through `AXIsProcessTrustedWithOptions`. All three only take effect for
//! a process started after they were granted.

use std::ffi::c_void;

use objc2::MainThreadMarker;
use objc2_app_kit::{NSAlert, NSAlertStyle, NSApplication, NSApplicationActivationPolicy};
use objc2_core_foundation::{CFBoolean, CFDictionary, CFRetained, CFString};
use objc2_foundation::{NSString, NSURL};

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> bool;
}

/// A Privacy & Security pane in System Settings.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Pane {
    Accessibility,
    InputMonitoring,
    ScreenRecording,
}

impl Pane {
    fn url(self) -> &'static str {
        match self {
            Pane::Accessibility => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
            }
            Pane::InputMonitoring => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent"
            }
            Pane::ScreenRecording => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
            }
        }
    }
}

/// Which permissions are granted right now, without prompting.
#[derive(Clone, Copy)]
pub struct Status {
    pub accessibility: bool,
    pub input_monitoring: bool,
    pub screen_recording: bool,
}

impl Status {
    pub fn current() -> Self {
        Self {
            accessibility: accessibility_granted(),
            input_monitoring: objc2_core_graphics::CGPreflightListenEventAccess(),
            screen_recording: objc2_core_graphics::CGPreflightScreenCaptureAccess(),
        }
    }

    pub fn all(self) -> bool {
        self.accessibility && self.input_monitoring && self.screen_recording
    }
}

/// Whether the app is trusted for Accessibility, without prompting.
pub fn accessibility_granted() -> bool {
    unsafe { AXIsProcessTrustedWithOptions(std::ptr::null()) }
}

/// Shows macOS's own prompt for each permission that's missing. Returns
/// what was granted before asking.
pub fn request_missing() -> Status {
    let status = Status::current();
    if !status.accessibility {
        let key = CFString::from_static_str("AXTrustedCheckOptionPrompt");
        let value = CFBoolean::new(true);
        let options: CFRetained<CFDictionary<CFString, CFBoolean>> =
            CFDictionary::from_slices(&[&*key], &[&*value]);
        unsafe { AXIsProcessTrustedWithOptions(CFRetained::as_ptr(&options).as_ptr().cast()) };
    }
    if !status.input_monitoring {
        objc2_core_graphics::CGRequestListenEventAccess();
    }
    if !status.screen_recording {
        objc2_core_graphics::CGRequestScreenCaptureAccess();
    }
    status
}

/// Opens a permission's pane in System Settings.
pub fn open_settings(pane: Pane) {
    if let Some(url) = NSURL::URLWithString(&NSString::from_str(pane.url())) {
        objc2_app_kit::NSWorkspace::sharedWorkspace().openURL(&url);
    }
}

/// Explains which permissions are still missing and offers to open the
/// first one's Settings pane. There's no terminal to print to when the app
/// is launched from Finder, so this has to be a window.
pub fn show_missing_permissions_alert(mtm: MainThreadMarker, status: Status) {
    if status.all() {
        return;
    }
    let app = NSApplication::sharedApplication(mtm);
    // Bring the alert to the front even though this is a menu-bar app.
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    app.activate();

    let mut missing = Vec::new();
    let mut first = None;
    if !status.input_monitoring {
        missing.push("・入力監視（起動キーとカーソルの動きの検知に必要）");
        first.get_or_insert(Pane::InputMonitoring);
    }
    if !status.accessibility {
        missing.push("・アクセシビリティ（起動キーの検知に必要）");
        first.get_or_insert(Pane::Accessibility);
    }
    if !status.screen_recording {
        missing.push("・画面収録（カーソル周辺の文字の読み取りに必要）");
        first.get_or_insert(Pane::ScreenRecording);
    }
    let alert = NSAlert::new(mtm);
    alert.setAlertStyle(NSAlertStyle::Warning);
    alert.setMessageText(&NSString::from_str("許可が必要です"));
    alert.setInformativeText(&NSString::from_str(&format!(
        "次の許可がないため、辞書ポップアップを表示できません。\n\n{}\n\n\
         システム設定 > プライバシーとセキュリティ で\n\
         「どこでもポップアップ辞書」を有効にし、\n\
         メニューバーのアイコンを右クリックして終了してから開き直してください。",
        missing.join("\n")
    )));
    alert.addButtonWithTitle(&NSString::from_str("システム設定を開く"));
    alert.addButtonWithTitle(&NSString::from_str("閉じる"));
    // NSAlertFirstButtonReturn
    if alert.runModal() == 1000 {
        if let Some(pane) = first {
            open_settings(pane);
        }
    }
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
}
