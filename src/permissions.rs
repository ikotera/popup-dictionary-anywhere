//! Accessibility permission: asking for it, and explaining when it's
//! missing.
//!
//! Screen Recording prompts on its own the first time a capture is
//! attempted (`CGRequestScreenCaptureAccess`), but nothing prompts for
//! Accessibility - creating the event tap just fails - so the app has to
//! ask, and say what happened when it still isn't granted.

use std::ffi::c_void;

use objc2::MainThreadMarker;
use objc2_app_kit::{NSAlert, NSAlertStyle, NSApplication, NSApplicationActivationPolicy};
use objc2_core_foundation::{CFBoolean, CFDictionary, CFRetained, CFString};
use objc2_foundation::{NSString, NSURL};

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> bool;
}

const ACCESSIBILITY_URL: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";
const SCREEN_RECORDING_URL: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture";

/// Whether the app may watch the keyboard, without prompting.
pub fn accessibility_granted() -> bool {
    unsafe { AXIsProcessTrustedWithOptions(std::ptr::null()) }
}

/// Opens the Settings pane for whichever permission is missing.
pub fn open_settings(accessibility: bool) {
    let url = if accessibility { ACCESSIBILITY_URL } else { SCREEN_RECORDING_URL };
    if let Some(url) = NSURL::URLWithString(&NSString::from_str(url)) {
        objc2_app_kit::NSWorkspace::sharedWorkspace().openURL(&url);
    }
}

/// Whether the app may watch the keyboard, showing macOS's own "grant
/// access" prompt the first time it may not.
pub fn accessibility_trusted() -> bool {
    let key = CFString::from_static_str("AXTrustedCheckOptionPrompt");
    let value = CFBoolean::new(true);
    let options: CFRetained<CFDictionary<CFString, CFBoolean>> =
        CFDictionary::from_slices(&[&*key], &[&*value]);
    unsafe { AXIsProcessTrustedWithOptions(CFRetained::as_ptr(&options).as_ptr().cast()) }
}

/// Explains which permissions are still missing and offers to open the
/// right Settings pane. There's no terminal to print to when the app is
/// launched from Finder, so this has to be a window.
pub fn show_missing_permissions_alert(mtm: MainThreadMarker, accessibility: bool, screen: bool) {
    if accessibility && screen {
        return;
    }
    let app = NSApplication::sharedApplication(mtm);
    // Bring the alert to the front even though this is a menu-bar app.
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    app.activate();

    let mut missing = Vec::new();
    if !accessibility {
        missing.push("・アクセシビリティ（起動キーの検知に必要）");
    }
    if !screen {
        missing.push("・画面収録（カーソル周辺の文字の読み取りに必要）");
    }
    let alert = NSAlert::new(mtm);
    alert.setAlertStyle(NSAlertStyle::Warning);
    alert.setMessageText(&NSString::from_str("許可が必要です"));
    alert.setInformativeText(&NSString::from_str(&format!(
        "次の許可がないため、辞書ポップアップを表示できません。\n\n{}\n\n         システム設定 > プライバシーとセキュリティ で\n         「どこでもポップアップ辞書」を追加して有効にし、\n         メニューバーのアイコンから終了して開き直してください。",
        missing.join("\n")
    )));
    alert.addButtonWithTitle(&NSString::from_str("システム設定を開く"));
    alert.addButtonWithTitle(&NSString::from_str("閉じる"));
    // NSAlertFirstButtonReturn
    if alert.runModal() == 1000 {
        let target = if !accessibility {
            ACCESSIBILITY_URL
        } else {
            SCREEN_RECORDING_URL
        };
        if let Some(url) = NSURL::URLWithString(&NSString::from_str(target)) {
            objc2_app_kit::NSWorkspace::sharedWorkspace().openURL(&url);
        }
    }
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
}
