//! The menu-bar presence: a status item whose icon opens a settings window.

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{define_class, msg_send, sel, AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSButton, NSColor, NSControl, NSFont, NSFontManager, NSImage,
    NSPopUpButton, NSStatusBar, NSStatusItem, NSTextField, NSView, NSWindow, NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSData, NSObject, NSObjectProtocol, NSString};

use crate::config::{self, Config, Trigger};
use crate::dcs::DictionaryServices;

/// The menu-bar icon, drawn white so macOS can tint it for the current
/// appearance (see `packaging/icon.swift`).
const MENU_BAR_ICON: &[u8] = include_bytes!("../assets/menubar@2x.png");

const FONT_SIZES: &[f64] = &[11.0, 12.0, 13.0, 14.0, 15.0, 16.0, 18.0, 20.0];

/// Which control sent an action, so one method can handle them all.
mod tag {
    pub const TRIGGER: isize = 1;
    pub const DICTIONARY: isize = 2;
    pub const FONT: isize = 3;
    pub const FONT_SIZE: isize = 4;
    pub const LAUNCH_AT_LOGIN: isize = 5;
    pub const DEBUG: isize = 6;
    pub const OPEN_ACCESSIBILITY: isize = 7;
    pub const OPEN_SCREEN_RECORDING: isize = 8;
}

#[derive(Default)]
pub struct Ivars {
    window: RefCell<Option<Retained<NSWindow>>>,
    /// Font families offered in the settings, in menu order.
    fonts: RefCell<Vec<String>>,
    dictionaries: RefCell<Vec<String>>,
    /// Shows which permissions are granted; refreshed when the window opens.
    permission_label: RefCell<Option<Retained<NSTextField>>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and this type has no
    // Drop implementation.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PDAMenuBarController"]
    #[ivars = Ivars]
    pub struct MenuBarController;

    impl MenuBarController {
        #[unsafe(method(statusItemClicked:))]
        fn status_item_clicked(&self, _sender: Option<&AnyObject>) {
            self.toggle_settings_window();
        }

        #[unsafe(method(settingChanged:))]
        fn setting_changed(&self, sender: &NSControl) {
            self.apply_setting(sender);
        }

        #[unsafe(method(openPermissionSettings:))]
        fn open_permission_settings(&self, sender: &NSControl) {
            crate::permissions::open_settings(sender.tag() == tag::OPEN_ACCESSIBILITY);
        }

        #[unsafe(method(quitClicked:))]
        fn quit_clicked(&self, _sender: Option<&AnyObject>) {
            NSApplication::sharedApplication(self.mtm()).terminate(None);
        }
    }

    unsafe impl NSObjectProtocol for MenuBarController {}
);

/// Creates the status item. The returned controller and status item must be
/// kept alive for the lifetime of the app.
pub fn install(mtm: MainThreadMarker) -> (Retained<MenuBarController>, Retained<NSStatusItem>) {
    let controller = MenuBarController::alloc(mtm).set_ivars(Ivars::default());
    let controller: Retained<MenuBarController> = unsafe { msg_send![super(controller), init] };

    let status_bar = NSStatusBar::systemStatusBar();
    // NSVariableStatusItemLength
    let item = status_bar.statusItemWithLength(-1.0);
    if let Some(button) = item.button(mtm) {
        let data = NSData::with_bytes(MENU_BAR_ICON);
        if let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) {
            image.setSize(CGSize {
                width: 18.0,
                height: 18.0,
            });
            image.setTemplate(true);
            button.setImage(Some(&image));
        } else {
            button.setTitle(&NSString::from_str("辞"));
        }
        unsafe {
            button.setTarget(Some(&controller));
            button.setAction(Some(sel!(statusItemClicked:)));
        }
        button.setToolTip(Some(&NSString::from_str("どこでもポップアップ辞書")));
    }
    (controller, item)
}

impl MenuBarController {
    /// Opens the settings window (also used by `--show-settings`).
    pub fn open_settings(&self) {
        let window = self.settings_window();
        self.refresh_permissions();
        window.center();
        NSApplication::sharedApplication(self.mtm()).activate();
        window.makeKeyAndOrderFront(None);
    }

    /// Permissions can be granted while the app runs, so the line is
    /// refreshed every time the window opens.
    fn refresh_permissions(&self) {
        let label = self.ivars().permission_label.borrow().clone();
        if let Some(label) = label {
            let mark = |ok: bool| if ok { "✓ 許可済み" } else { "✕ 未許可" };
            let text = format!(
                "アクセシビリティ {}   画面収録 {}",
                mark(crate::permissions::accessibility_granted()),
                mark(objc2_core_graphics::CGPreflightScreenCaptureAccess()),
            );
            label.setStringValue(&NSString::from_str(&text));
        }
    }

    fn settings_window(&self) -> Retained<NSWindow> {
        let existing = self.ivars().window.borrow().clone();
        match existing {
            Some(window) => window,
            None => {
                let window = self.build_settings_window();
                *self.ivars().window.borrow_mut() = Some(window.clone());
                window
            }
        }
    }

    fn toggle_settings_window(&self) {
        let window = self.settings_window();
        if window.isVisible() {
            window.orderOut(None);
        } else {
            self.open_settings();
        }
    }

    fn build_settings_window(&self) -> Retained<NSWindow> {
        let mtm = self.mtm();
        let config = config::get();
        let width = 380.0;
        let row_height = 30.0;
        let rows = 9.0;
        let height = rows * row_height + 86.0;

        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                CGRect {
                    origin: CGPoint { x: 0.0, y: 0.0 },
                    size: CGSize { width, height },
                },
                NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        window.setTitle(&NSString::from_str("どこでもポップアップ辞書 の設定"));
        unsafe { window.setReleasedWhenClosed(false) };
        let Some(view) = window.contentView() else {
            return window;
        };

        // Laid out from the top down.
        let mut y = height - 46.0;
        let label_w = 120.0;
        let field_x = 24.0 + label_w;
        let field_w = width - field_x - 24.0;

        let version = self.label(
            &format!("どこでもポップアップ辞書  バージョン {}", config::VERSION),
            CGRect {
                origin: CGPoint { x: 24.0, y },
                size: CGSize {
                    width: width - 48.0,
                    height: 20.0,
                },
            },
        );
        view.addSubview(&version);
        y -= row_height + 6.0;

        let row = |label: &str, control: &NSView, y: f64| {
            let text = self.label(
                label,
                CGRect {
                    origin: CGPoint { x: 24.0, y: y + 3.0 },
                    size: CGSize {
                        width: label_w,
                        height: 20.0,
                    },
                },
            );
            view.addSubview(&text);
            view.addSubview(control);
        };

        let trigger_frame = CGRect {
            origin: CGPoint { x: field_x, y },
            size: CGSize {
                width: field_w,
                height: 25.0,
            },
        };
        let triggers: Vec<String> = Trigger::ALL.iter().map(|t| t.label().to_string()).collect();
        let selected = Trigger::ALL
            .iter()
            .position(|t| *t == config.trigger)
            .unwrap_or(0);
        let trigger_popup = self.popup(trigger_frame, &triggers, selected, tag::TRIGGER);
        row("起動キー", &trigger_popup, y);
        y -= row_height;

        let dictionaries = installed_dictionaries();
        let selected = dictionaries
            .iter()
            .position(|d| *d == config.dictionary)
            .unwrap_or(0);
        let dict_popup = self.popup(
            CGRect {
                origin: CGPoint { x: field_x, y },
                size: CGSize {
                    width: field_w,
                    height: 25.0,
                },
            },
            &dictionaries,
            selected,
            tag::DICTIONARY,
        );
        *self.ivars().dictionaries.borrow_mut() = dictionaries;
        row("辞書", &dict_popup, y);
        y -= row_height;

        let fonts = font_families(mtm);
        let selected = fonts
            .iter()
            .position(|f| *f == config.font_family)
            .unwrap_or(0);
        let font_popup = self.popup(
            CGRect {
                origin: CGPoint { x: field_x, y },
                size: CGSize {
                    width: field_w,
                    height: 25.0,
                },
            },
            &fonts,
            selected,
            tag::FONT,
        );
        *self.ivars().fonts.borrow_mut() = fonts;
        row("フォント", &font_popup, y);
        y -= row_height;

        let sizes: Vec<String> = FONT_SIZES.iter().map(|s| format!("{s:.0} pt")).collect();
        let selected = FONT_SIZES
            .iter()
            .position(|s| (*s - config.font_size).abs() < 0.5)
            .unwrap_or(2);
        let size_popup = self.popup(
            CGRect {
                origin: CGPoint { x: field_x, y },
                size: CGSize {
                    width: 100.0,
                    height: 25.0,
                },
            },
            &sizes,
            selected,
            tag::FONT_SIZE,
        );
        row("フォントサイズ", &size_popup, y);
        y -= row_height + 4.0;

        let login = self.checkbox(
            "OS起動時に自動起動",
            CGRect {
                origin: CGPoint { x: field_x, y },
                size: CGSize {
                    width: field_w,
                    height: 22.0,
                },
            },
            config.launch_at_login,
            tag::LAUNCH_AT_LOGIN,
        );
        view.addSubview(&login);
        y -= row_height;

        let debug = self.checkbox(
            "デバッグモード",
            CGRect {
                origin: CGPoint { x: field_x, y },
                size: CGSize {
                    width: field_w,
                    height: 22.0,
                },
            },
            config.debug,
            tag::DEBUG,
        );
        view.addSubview(&debug);
        y -= row_height + 6.0;

        let status = self.label(
            "",
            CGRect {
                origin: CGPoint { x: 24.0, y: y + 4.0 },
                size: CGSize { width: width - 48.0, height: 18.0 },
            },
        );
        view.addSubview(&status);
        *self.ivars().permission_label.borrow_mut() = Some(status);
        y -= 26.0;

        for (title, tag, x) in [
            ("アクセシビリティを開く", tag::OPEN_ACCESSIBILITY, 24.0),
            ("画面収録を開く", tag::OPEN_SCREEN_RECORDING, 190.0),
        ] {
            let button = unsafe {
                NSButton::buttonWithTitle_target_action(
                    &NSString::from_str(title),
                    Some(&*self),
                    Some(sel!(openPermissionSettings:)),
                    mtm,
                )
            };
            button.setFrame(CGRect {
                origin: CGPoint { x, y },
                size: CGSize { width: 160.0, height: 24.0 },
            });
            button.setTag(tag);
            view.addSubview(&button);
        }
        y -= 34.0;

        let quit = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str("終了"),
                Some(&*self),
                Some(sel!(quitClicked:)),
                mtm,
            )
        };
        quit.setFrame(CGRect {
            origin: CGPoint { x: width - 110.0, y },
            size: CGSize {
                width: 86.0,
                height: 24.0,
            },
        });
        view.addSubview(&quit);

        window
    }

    fn label(&self, text: &str, frame: CGRect) -> Retained<NSTextField> {
        let field = NSTextField::labelWithString(&NSString::from_str(text), self.mtm());
        field.setFrame(frame);
        field.setTextColor(Some(&NSColor::labelColor()));
        field
    }

    fn popup(
        &self,
        frame: CGRect,
        items: &[String],
        selected: usize,
        tag: isize,
    ) -> Retained<NSPopUpButton> {
        let popup =
            NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(self.mtm()), frame, false);
        for item in items {
            popup.addItemWithTitle(&NSString::from_str(item));
        }
        if selected < items.len() {
            popup.selectItemAtIndex(selected as isize);
        }
        popup.setTag(tag);
        unsafe {
            popup.setTarget(Some(&*self));
            popup.setAction(Some(sel!(settingChanged:)));
        }
        popup
    }

    fn checkbox(&self, title: &str, frame: CGRect, on: bool, tag: isize) -> Retained<NSButton> {
        let button = unsafe {
            NSButton::checkboxWithTitle_target_action(
                &NSString::from_str(title),
                Some(&*self),
                Some(sel!(settingChanged:)),
                self.mtm(),
            )
        };
        button.setFrame(frame);
        button.setTag(tag);
        button.setState(if on { 1 } else { 0 });
        button
    }

    fn apply_setting(&self, sender: &NSControl) {
        let mut config = config::get();
        let tag = sender.tag();
        let index = || -> isize {
            let popup: &NSPopUpButton = unsafe { &*(sender as *const NSControl as *const _) };
            popup.indexOfSelectedItem()
        };
        match tag {
            tag::TRIGGER => {
                config.trigger = *Trigger::ALL.get(index() as usize).unwrap_or(&Trigger::Command);
            }
            tag::DICTIONARY => {
                if let Some(name) = self.ivars().dictionaries.borrow().get(index() as usize) {
                    config.dictionary = name.clone();
                }
            }
            tag::FONT => {
                if let Some(family) = self.ivars().fonts.borrow().get(index() as usize) {
                    config.font_family = family.clone();
                }
            }
            tag::FONT_SIZE => {
                config.font_size = *FONT_SIZES.get(index() as usize).unwrap_or(&13.0);
            }
            tag::LAUNCH_AT_LOGIN => {
                let on = sender.integerValue() != 0;
                config.launch_at_login = on;
                if let Err(message) = crate::login_item::set_enabled(on) {
                    eprintln!("mouse-dict-ocr: login item: {message}");
                }
            }
            tag::DEBUG => config.debug = sender.integerValue() != 0,
            _ => {}
        }
        config::set(config);
        crate::settings_changed();
    }
}

fn installed_dictionaries() -> Vec<String> {
    let services = DictionaryServices::load();
    let mut names: Vec<String> = services
        .dictionaries
        .iter()
        .map(|d| d.short_name.clone())
        .collect();
    names.sort();
    names
}

fn font_families(mtm: MainThreadMarker) -> Vec<String> {
    let manager = NSFontManager::sharedFontManager(mtm);
    let families = manager.availableFontFamilies();
    let mut names: Vec<String> = families.iter().map(|f| f.to_string()).collect();
    names.sort();
    // Make sure whatever is configured can be selected even if it's gone.
    let configured = config::get().font_family;
    if !names.contains(&configured) {
        names.insert(0, configured);
    }
    names
}

/// Resolves the configured font, falling back to the system font.
pub fn display_font(size: f64) -> Retained<NSFont> {
    let config: Config = config::get();
    NSFont::fontWithName_size(&NSString::from_str(&config.font_family), size)
        .unwrap_or_else(|| NSFont::systemFontOfSize(size))
}

/// Silences the unused-import warning for `Sel` on some toolchains.
#[allow(dead_code)]
fn _sel_type(_: Sel) {}
