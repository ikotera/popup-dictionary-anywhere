//! The menu-bar presence: a status item whose icon drops a settings panel
//! down beneath it on a left click and offers "quit" on a right click, and
//! whose glyph is ringed while the popup is switched on.

use std::cell::{Cell, RefCell};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel,
};
use objc2_app_kit::{
    NSApplication, NSBezierPath, NSButton, NSColor, NSColorPanel, NSColorSpace, NSColorWell,
    NSColorWellStyle, NSControl, NSEvent, NSEventMask, NSSlider,
    NSEventModifierFlags, NSEventType, NSFont, NSFontManager, NSGlassEffectView,
    NSGlassEffectViewStyle, NSImage, NSMenu, NSMenuItem, NSPopUpButton, NSPopover,
    NSPopoverBehavior, NSStatusBar, NSStatusBarButton, NSStatusItem, NSTextField, NSView,
    NSViewController,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSData, NSObject, NSObjectProtocol, NSRectEdge, NSString};

use crate::config::{self, Appearance, CaptureKey, Config, ModifierCombo, Scheme, Trigger};
use crate::dcs::DictionaryServices;

/// The menu-bar icon, drawn white so macOS can tint it for the current
/// appearance (see `packaging/icon.swift`).
const MENU_BAR_ICON: &[u8] = include_bytes!("../assets/menubar@2x.png");

const FONT_SIZES: &[f64] = &[11.0, 12.0, 13.0, 14.0, 15.0, 16.0, 18.0, 20.0];

/// The status item's glyph box. The ringed variant draws the book smaller
/// so the ring fits in the same space.
const ICON_BOX: f64 = 18.0;
const RINGED_GLYPH: f64 = 10.0;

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
    pub const OPEN_INPUT_MONITORING: isize = 9;
    pub const CAPTURE_KEY: isize = 10;
    pub const MOUSE_TRIGGER: isize = 11;
    pub const APPEARANCE: isize = 12;
    /// Color wells: `COLOR + scheme * 4 + field`, scheme 0 = light, 1 =
    /// dark, field in `SCHEME_FIELDS` order.
    pub const COLOR: isize = 20;
    /// Glass sliders: `GLASS + scheme`.
    pub const GLASS: isize = 30;
}

/// The scheme colors the panel offers, in row order.
const SCHEME_FIELDS: [&str; 4] = ["見出し語・定義", "品詞・語義番号", "その他の文字", "背景"];

fn scheme_color(scheme: &mut Scheme, field: usize) -> &mut String {
    match field {
        0 => &mut scheme.headword,
        1 => &mut scheme.structure,
        2 => &mut scheme.text,
        _ => &mut scheme.background,
    }
}

/// `color` as `#RRGGBB`, converted to sRGB first (the color panel can
/// hand back colors in other spaces).
fn hex_from_color(color: &NSColor) -> Option<String> {
    let srgb = color.colorUsingColorSpace(&NSColorSpace::sRGBColorSpace())?;
    let channel = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    Some(format!(
        "#{:02X}{:02X}{:02X}",
        channel(srgb.redComponent()),
        channel(srgb.greenComponent()),
        channel(srgb.blueComponent()),
    ))
}

/// The mouse-trigger menu: "none", then each of `config::MOUSE_BUTTONS`.
fn mouse_trigger_items() -> Vec<(Option<u8>, String)> {
    let mut items = vec![(None, "なし".to_string())];
    for button in config::MOUSE_BUTTONS {
        let name = match button {
            3 => "ボタン 3（中ボタン）".to_string(),
            4 => "ボタン 4（戻る）".to_string(),
            5 => "ボタン 5（進む）".to_string(),
            n => format!("ボタン {n}"),
        };
        items.push((Some(button), name));
    }
    items
}

/// The settings controls, kept so they can be re-read from the saved
/// settings whenever the panel opens (a cancelled edit leaves them stale).
struct Controls {
    trigger: Retained<NSPopUpButton>,
    capture_key: Retained<NSPopUpButton>,
    dictionary: Retained<NSPopUpButton>,
    font: Retained<NSPopUpButton>,
    font_size: Retained<NSPopUpButton>,
    launch_at_login: Retained<NSButton>,
    debug: Retained<NSButton>,
    mouse_trigger: Retained<NSPopUpButton>,
    appearance: Retained<NSPopUpButton>,
    /// Light scheme's wells in `SCHEME_FIELDS` order, then dark's.
    colors: Vec<Retained<NSColorWell>>,
    /// Light, dark.
    glass: Vec<Retained<NSSlider>>,
    glass_labels: Vec<Retained<NSTextField>>,
}

#[derive(Default)]
pub struct Ivars {
    popover: RefCell<Option<Retained<NSPopover>>>,
    button: RefCell<Option<Retained<NSStatusBarButton>>>,
    /// Font families offered in the settings, in menu order.
    fonts: RefCell<Vec<String>>,
    dictionaries: RefCell<Vec<String>>,
    /// Shows which permissions are granted; refreshed when the panel opens.
    permission_label: RefCell<Option<Retained<NSTextField>>>,
    controls: RefCell<Option<Controls>>,
    /// Edits made in the panel, applied only by "設定を保存".
    draft: RefCell<Config>,
    icon_idle: RefCell<Option<Retained<NSImage>>>,
    icon_running: RefCell<Option<Retained<NSImage>>>,
    running: Cell<bool>,
}

thread_local! {
    /// The installed controller, so the rest of the app can tell the menu
    /// bar that the popup went on or off.
    static CONTROLLER: RefCell<Option<Retained<MenuBarController>>> =
        const { RefCell::new(None) };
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
            if right_click(self.mtm()) {
                self.show_context_menu();
            } else {
                self.toggle_settings();
            }
        }

        #[unsafe(method(settingChanged:))]
        fn setting_changed(&self, sender: &NSControl) {
            self.record_setting(sender);
        }

        #[unsafe(method(openPermissionSettings:))]
        fn open_permission_settings(&self, sender: &NSControl) {
            use crate::permissions::Pane;
            crate::permissions::open_settings(match sender.tag() {
                tag::OPEN_ACCESSIBILITY => Pane::Accessibility,
                tag::OPEN_INPUT_MONITORING => Pane::InputMonitoring,
                _ => Pane::ScreenRecording,
            });
        }

        #[unsafe(method(saveClicked:))]
        fn save_clicked(&self, _sender: Option<&AnyObject>) {
            self.save_settings();
        }

        #[unsafe(method(resetColorsClicked:))]
        fn reset_colors_clicked(&self, _sender: Option<&AnyObject>) {
            {
                let mut draft = self.ivars().draft.borrow_mut();
                draft.light = Scheme::default_light();
                draft.dark = Scheme::default_dark();
            }
            self.refresh_controls();
        }

        #[unsafe(method(cancelClicked:))]
        fn cancel_clicked(&self, _sender: Option<&AnyObject>) {
            self.close_settings();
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
        *controller.ivars().icon_idle.borrow_mut() = icon_image(false);
        *controller.ivars().icon_running.borrow_mut() = icon_image(true);
        match controller.ivars().icon_idle.borrow().clone() {
            Some(image) => button.setImage(Some(&image)),
            None => button.setTitle(&NSString::from_str("辞")),
        }
        unsafe {
            button.setTarget(Some(&controller));
            button.setAction(Some(sel!(statusItemClicked:)));
            // Status-item buttons only report left clicks unless asked;
            // the right click is what opens the quit menu.
            button.sendActionOn(NSEventMask::LeftMouseUp | NSEventMask::RightMouseUp);
        }
        button.setToolTip(Some(&NSString::from_str("どこでもポップアップ辞書")));
        *controller.ivars().button.borrow_mut() = Some(button);
    }
    CONTROLLER.with(|c| *c.borrow_mut() = Some(controller.clone()));
    (controller, item)
}

/// Opens the settings panel from the main thread, without holding on to
/// the controller (which can't cross threads, so it can't be captured by a
/// dispatch block).
pub fn open_settings() {
    CONTROLLER.with(|c| {
        if let Some(controller) = c.borrow().as_ref() {
            controller.open_settings();
        }
    });
}

/// Rings (or un-rings) the menu-bar glyph to show whether the popup is
/// switched on and the capture/OCR pipeline is running.
pub fn set_running(running: bool) {
    CONTROLLER.with(|c| {
        if let Some(controller) = c.borrow().as_ref() {
            controller.set_running(running);
        }
    });
}

/// Whether the click being handled right now was a right (or control-)
/// click rather than a plain left click.
fn right_click(mtm: MainThreadMarker) -> bool {
    let Some(event) = NSApplication::sharedApplication(mtm).currentEvent() else {
        return false;
    };
    matches!(
        event.r#type(),
        NSEventType::RightMouseUp | NSEventType::RightMouseDown
    ) || event
        .modifierFlags()
        .contains(NSEventModifierFlags::Control)
}

impl MenuBarController {
    fn set_running(&self, running: bool) {
        self.ivars().running.set(running);
        let image = if running {
            self.ivars().icon_running.borrow().clone()
        } else {
            self.ivars().icon_idle.borrow().clone()
        };
        if let (Some(button), Some(image)) = (self.ivars().button.borrow().as_ref(), image) {
            button.setImage(Some(&image));
            button.setToolTip(Some(&NSString::from_str(if running {
                "どこでもポップアップ辞書（動作中）"
            } else {
                "どこでもポップアップ辞書"
            })));
        }
    }

    /// Opens the settings panel (also used by `--show-settings`).
    pub fn open_settings(&self) {
        let popover = self.popover();
        // The draft starts from what's saved, so cancelling really does
        // discard the edits made since the panel was opened.
        *self.ivars().draft.borrow_mut() = config::get();
        self.refresh_controls();
        self.refresh_permissions();
        let button = self.ivars().button.borrow().clone();
        let Some(button) = button else { return };
        NSApplication::sharedApplication(self.mtm()).activate();
        popover.showRelativeToRect_ofView_preferredEdge(button.bounds(), &button, NSRectEdge::MinY);
    }

    fn close_settings(&self) {
        if let Some(controls) = self.ivars().controls.borrow().as_ref() {
            for well in &controls.colors {
                well.deactivate();
            }
        }
        if NSColorPanel::sharedColorPanelExists(self.mtm()) {
            NSColorPanel::sharedColorPanel(self.mtm()).close();
        }
        if let Some(popover) = self.ivars().popover.borrow().as_ref() {
            unsafe { popover.performClose(None) };
        }
    }

    fn toggle_settings(&self) {
        let open = self
            .ivars()
            .popover
            .borrow()
            .as_ref()
            .is_some_and(|p| p.isShown());
        if open {
            self.close_settings();
        } else {
            self.open_settings();
        }
    }

    fn show_context_menu(&self) {
        let mtm = self.mtm();
        let menu = NSMenu::new(mtm);
        let quit = NSMenuItem::new(mtm);
        quit.setTitle(&NSString::from_str("どこでもポップアップ辞書を終了"));
        unsafe {
            quit.setTarget(Some(&*self));
            quit.setAction(Some(sel!(quitClicked:)));
        }
        menu.addItem(&quit);
        let button = self.ivars().button.borrow().clone();
        let event = NSApplication::sharedApplication(mtm).currentEvent();
        if let (Some(button), Some(event)) = (button, event) {
            NSMenu::popUpContextMenu_withEvent_forView(&menu, &event, &button);
        }
    }

    /// Permissions can be granted while the app runs, so the line is
    /// refreshed every time the panel opens.
    fn refresh_permissions(&self) {
        let label = self.ivars().permission_label.borrow().clone();
        if let Some(label) = label {
            let mark = |ok: bool| if ok { "✓" } else { "✕" };
            let status = crate::permissions::Status::current();
            let text = format!(
                "許可：アクセシビリティ {}　入力監視 {}　画面収録 {}",
                mark(status.accessibility),
                mark(status.input_monitoring),
                mark(status.screen_recording),
            );
            label.setStringValue(&NSString::from_str(&text));
        }
    }

    /// Puts the saved settings back into the controls, undoing any edits a
    /// previous "キャンセル" left behind.
    fn refresh_controls(&self) {
        let config = self.ivars().draft.borrow().clone();
        let controls = self.ivars().controls.borrow();
        let Some(controls) = controls.as_ref() else {
            return;
        };
        let select = |popup: &NSPopUpButton, index: Option<usize>| {
            if let Some(index) = index {
                popup.selectItemAtIndex(index as isize);
            }
        };
        select(
            &controls.trigger,
            Trigger::ALL.iter().position(|t| *t == config.trigger),
        );
        select(
            &controls.capture_key,
            CaptureKey::ALL.iter().position(|t| *t == config.capture_key),
        );
        select(
            &controls.dictionary,
            self.ivars()
                .dictionaries
                .borrow()
                .iter()
                .position(|d| *d == config.dictionary),
        );
        select(
            &controls.font,
            self.ivars()
                .fonts
                .borrow()
                .iter()
                .position(|f| *f == config.font_family),
        );
        select(
            &controls.font_size,
            FONT_SIZES
                .iter()
                .position(|s| (*s - config.font_size).abs() < 0.5),
        );
        controls
            .launch_at_login
            .setState(if config.launch_at_login { 1 } else { 0 });
        controls.debug.setState(if config.debug { 1 } else { 0 });
        select(
            &controls.mouse_trigger,
            mouse_trigger_items()
                .iter()
                .position(|(b, _)| *b == config.mouse_trigger),
        );
        select(
            &controls.appearance,
            Appearance::ALL.iter().position(|a| *a == config.appearance),
        );
        for (index, scheme) in [config.light.clone(), config.dark.clone()]
            .into_iter()
            .enumerate()
        {
            let mut scheme = scheme;
            for field in 0..SCHEME_FIELDS.len() {
                let hex = scheme_color(&mut scheme, field).clone();
                controls.colors[index * SCHEME_FIELDS.len() + field]
                    .setColor(&crate::popup::color_from_hex(&hex, 1.0));
            }
            controls.glass[index].setDoubleValue(scheme.glass * 100.0);
            controls.glass_labels[index]
                .setStringValue(&NSString::from_str(&format!("{:.0}%", scheme.glass * 100.0)));
        }
    }

    fn save_settings(&self) {
        let draft = self.ivars().draft.borrow().clone();
        // Registering the login item can fail (it needs a real app bundle),
        // so only touch it when the checkbox actually changed.
        if draft.launch_at_login != config::get().launch_at_login {
            if let Err(message) = crate::login_item::set_enabled(draft.launch_at_login) {
                eprintln!("mouse-dict-ocr: login item: {message}");
            }
        }
        config::set(draft);
        crate::settings_changed();
        self.close_settings();
    }

    fn popover(&self) -> Retained<NSPopover> {
        let existing = self.ivars().popover.borrow().clone();
        match existing {
            Some(popover) => popover,
            None => {
                let popover = self.build_popover();
                *self.ivars().popover.borrow_mut() = Some(popover.clone());
                popover
            }
        }
    }

    fn build_popover(&self) -> Retained<NSPopover> {
        let mtm = self.mtm();
        let (view, size) = self.build_settings_view();

        let controller =
            NSViewController::initWithNibName_bundle(NSViewController::alloc(mtm), None, None);
        controller.setView(&view);

        let popover = NSPopover::new(mtm);
        popover.setContentViewController(Some(&controller));
        popover.setContentSize(size);
        // Semi-transient: clicking outside the app closes it, like the
        // menu-bar sound and Wi-Fi panels, but the color panel the color
        // wells open (a window of this app) doesn't.
        popover.setBehavior(NSPopoverBehavior::Semitransient);
        popover.setAnimates(true);
        popover
    }

    /// Builds the settings panel's view, returning it and its size.
    fn build_settings_view(&self) -> (Retained<NSView>, CGSize) {
        let mtm = self.mtm();
        let config = config::get();
        *self.ivars().draft.borrow_mut() = config.clone();
        let width = 380.0;
        let row_height = 30.0;
        let rows = 17.0;
        let height = rows * row_height + 136.0;

        let view = NSView::initWithFrame(
            NSView::alloc(mtm),
            CGRect {
                origin: CGPoint { x: 0.0, y: 0.0 },
                size: CGSize { width, height },
            },
        );

        // Liquid Glass backdrop, filling the panel behind every control
        // added below (added first, so it stays at the back in z-order).
        let glass = NSGlassEffectView::initWithFrame(
            NSGlassEffectView::alloc(mtm),
            CGRect {
                origin: CGPoint { x: 0.0, y: 0.0 },
                size: CGSize { width, height },
            },
        );
        glass.setStyle(NSGlassEffectViewStyle::Regular);
        view.addSubview(&glass);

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
                    origin: CGPoint {
                        x: 24.0,
                        y: y + 3.0,
                    },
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

        let mouse_items = mouse_trigger_items();
        let mouse_trigger_popup = self.popup(
            CGRect {
                origin: CGPoint { x: field_x, y },
                size: CGSize {
                    width: field_w,
                    height: 25.0,
                },
            },
            &mouse_items.iter().map(|(_, n)| n.clone()).collect::<Vec<_>>(),
            mouse_items
                .iter()
                .position(|(b, _)| *b == config.mouse_trigger)
                .unwrap_or(0),
            tag::MOUSE_TRIGGER,
        );
        row("起動マウスボタン", &mouse_trigger_popup, y);
        y -= row_height;

        let capture_frame = CGRect {
            origin: CGPoint { x: field_x, y },
            size: CGSize {
                width: field_w,
                height: 25.0,
            },
        };
        let capture_keys: Vec<String> =
            CaptureKey::ALL.iter().map(|k| k.label().to_string()).collect();
        let selected = CaptureKey::ALL
            .iter()
            .position(|k| *k == config.capture_key)
            .unwrap_or(0);
        let capture_popup = self.popup(capture_frame, &capture_keys, selected, tag::CAPTURE_KEY);
        row("キャプチャキー", &capture_popup, y);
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
        y -= row_height;

        let appearance_popup = self.popup(
            CGRect {
                origin: CGPoint { x: field_x, y },
                size: CGSize {
                    width: field_w,
                    height: 25.0,
                },
            },
            &Appearance::ALL
                .iter()
                .map(|a| a.label().to_string())
                .collect::<Vec<_>>(),
            Appearance::ALL
                .iter()
                .position(|a| *a == config.appearance)
                .unwrap_or(0),
            tag::APPEARANCE,
        );
        row("配色", &appearance_popup, y);
        y -= row_height - 4.0;

        // The two schemes side by side, one column each.
        let column_w = 96.0;
        let column_x = [field_x, field_x + column_w + 8.0];
        for (x, title) in column_x.iter().zip(["ライト", "ダーク"]) {
            let heading = self.label(
                title,
                CGRect {
                    origin: CGPoint { x: *x, y },
                    size: CGSize {
                        width: column_w,
                        height: 18.0,
                    },
                },
            );
            view.addSubview(&heading);
        }
        y -= row_height - 6.0;

        let mut colors = Vec::new();
        let mut field_y = Vec::new();
        for field in SCHEME_FIELDS {
            field_y.push(y);
            let text = self.label(
                field,
                CGRect {
                    origin: CGPoint {
                        x: 24.0,
                        y: y + 3.0,
                    },
                    size: CGSize {
                        width: label_w,
                        height: 20.0,
                    },
                },
            );
            view.addSubview(&text);
            y -= row_height;
        }
        for (scheme_index, scheme) in [config.light.clone(), config.dark.clone()]
            .into_iter()
            .enumerate()
        {
            let mut scheme = scheme;
            for (field, field_y) in field_y.iter().enumerate() {
                let well = NSColorWell::colorWellWithStyle(NSColorWellStyle::Default, mtm);
                well.setFrame(CGRect {
                    origin: CGPoint {
                        x: column_x[scheme_index],
                        y: *field_y,
                    },
                    size: CGSize {
                        width: 52.0,
                        height: 24.0,
                    },
                });
                well.setSupportsAlpha(false);
                well.setColor(&crate::popup::color_from_hex(
                    scheme_color(&mut scheme, field),
                    1.0,
                ));
                well.setTag(tag::COLOR + (scheme_index * SCHEME_FIELDS.len() + field) as isize);
                unsafe {
                    well.setTarget(Some(&*self));
                    well.setAction(Some(sel!(settingChanged:)));
                }
                view.addSubview(&well);
                colors.push(well);
            }
        }

        // Glass: 0% is the plain background color, 100% bare glass.
        let glass_text = self.label(
            "ガラス効果",
            CGRect {
                origin: CGPoint {
                    x: 24.0,
                    y: y + 3.0,
                },
                size: CGSize {
                    width: label_w,
                    height: 20.0,
                },
            },
        );
        view.addSubview(&glass_text);
        let mut glass = Vec::new();
        let mut glass_labels = Vec::new();
        for (scheme_index, scheme) in [&config.light, &config.dark].into_iter().enumerate() {
            let slider = unsafe {
                NSSlider::sliderWithValue_minValue_maxValue_target_action(
                    scheme.glass * 100.0,
                    0.0,
                    100.0,
                    Some(&*self),
                    Some(sel!(settingChanged:)),
                    mtm,
                )
            };
            slider.setFrame(CGRect {
                origin: CGPoint {
                    x: column_x[scheme_index],
                    y,
                },
                size: CGSize {
                    width: 60.0,
                    height: 24.0,
                },
            });
            slider.setContinuous(true);
            slider.setTag(tag::GLASS + scheme_index as isize);
            view.addSubview(&slider);
            let percent = self.label(
                &format!("{:.0}%", scheme.glass * 100.0),
                CGRect {
                    origin: CGPoint {
                        x: column_x[scheme_index] + 62.0,
                        y: y + 3.0,
                    },
                    size: CGSize {
                        width: 36.0,
                        height: 18.0,
                    },
                },
            );
            view.addSubview(&percent);
            glass.push(slider);
            glass_labels.push(percent);
        }
        y -= row_height;

        let reset = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str("配色を初期値に戻す"),
                Some(&*self),
                Some(sel!(resetColorsClicked:)),
                mtm,
            )
        };
        reset.setFrame(CGRect {
            origin: CGPoint { x: field_x, y },
            size: CGSize {
                width: 160.0,
                height: 24.0,
            },
        });
        view.addSubview(&reset);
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

        *self.ivars().controls.borrow_mut() = Some(Controls {
            trigger: trigger_popup,
            capture_key: capture_popup,
            dictionary: dict_popup,
            font: font_popup,
            font_size: size_popup,
            launch_at_login: login,
            debug,
            mouse_trigger: mouse_trigger_popup,
            appearance: appearance_popup,
            colors,
            glass,
            glass_labels,
        });

        let status = self.label(
            "",
            CGRect {
                origin: CGPoint {
                    x: 24.0,
                    y: y + 4.0,
                },
                size: CGSize {
                    width: width - 48.0,
                    height: 18.0,
                },
            },
        );
        view.addSubview(&status);
        *self.ivars().permission_label.borrow_mut() = Some(status);
        y -= 26.0;

        // Each opens its pane in System Settings.
        for (title, tag, x, button_w) in [
            ("アクセシビリティ…", tag::OPEN_ACCESSIBILITY, 24.0, 140.0),
            ("入力監視…", tag::OPEN_INPUT_MONITORING, 170.0, 90.0),
            ("画面収録…", tag::OPEN_SCREEN_RECORDING, 266.0, 90.0),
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
                size: CGSize {
                    width: button_w,
                    height: 24.0,
                },
            });
            button.setTag(tag);
            view.addSubview(&button);
        }
        y -= 34.0;

        for (title, action, x, w) in [
            ("キャンセル", sel!(cancelClicked:), 24.0, 100.0),
            ("設定を保存", sel!(saveClicked:), width - 134.0, 110.0),
        ] {
            let button = unsafe {
                NSButton::buttonWithTitle_target_action(
                    &NSString::from_str(title),
                    Some(&*self),
                    Some(action),
                    mtm,
                )
            };
            button.setFrame(CGRect {
                origin: CGPoint { x, y },
                size: CGSize {
                    width: w,
                    height: 24.0,
                },
            });
            view.addSubview(&button);
        }

        (view, CGSize { width, height })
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

    /// Records a control's new value in the draft. Nothing takes effect
    /// until "設定を保存".
    fn record_setting(&self, sender: &NSControl) {
        let mut draft = self.ivars().draft.borrow_mut();
        let tag = sender.tag();
        let index = || -> isize {
            let popup: &NSPopUpButton = unsafe { &*(sender as *const NSControl as *const _) };
            popup.indexOfSelectedItem()
        };
        match tag {
            tag::TRIGGER => {
                draft.trigger = *Trigger::ALL
                    .get(index() as usize)
                    .unwrap_or(&Trigger::Command);
            }
            tag::CAPTURE_KEY => {
                draft.capture_key = *CaptureKey::ALL
                    .get(index() as usize)
                    .unwrap_or(&CaptureKey::OptionControl);
            }
            tag::DICTIONARY => {
                if let Some(name) = self.ivars().dictionaries.borrow().get(index() as usize) {
                    draft.dictionary = name.clone();
                }
            }
            tag::FONT => {
                if let Some(family) = self.ivars().fonts.borrow().get(index() as usize) {
                    draft.font_family = family.clone();
                }
            }
            tag::FONT_SIZE => {
                draft.font_size = *FONT_SIZES.get(index() as usize).unwrap_or(&13.0);
            }
            tag::LAUNCH_AT_LOGIN => draft.launch_at_login = sender.integerValue() != 0,
            tag::DEBUG => draft.debug = sender.integerValue() != 0,
            tag::MOUSE_TRIGGER => {
                draft.mouse_trigger = mouse_trigger_items()
                    .get(index() as usize)
                    .and_then(|(b, _)| *b);
            }
            tag::APPEARANCE => {
                draft.appearance = *Appearance::ALL
                    .get(index() as usize)
                    .unwrap_or(&Appearance::Auto);
            }
            t if (tag::COLOR..tag::COLOR + 2 * SCHEME_FIELDS.len() as isize).contains(&t) => {
                let offset = (t - tag::COLOR) as usize;
                let well: &NSColorWell = unsafe { &*(sender as *const NSControl as *const _) };
                if let Some(hex) = hex_from_color(&well.color()) {
                    let scheme = if offset < SCHEME_FIELDS.len() {
                        &mut draft.light
                    } else {
                        &mut draft.dark
                    };
                    *scheme_color(scheme, offset % SCHEME_FIELDS.len()) = hex;
                }
            }
            t if t == tag::GLASS || t == tag::GLASS + 1 => {
                let percent = sender.doubleValue().round();
                let scheme_index = (t - tag::GLASS) as usize;
                let scheme = if scheme_index == 0 {
                    &mut draft.light
                } else {
                    &mut draft.dark
                };
                scheme.glass = percent / 100.0;
                if let Some(controls) = self.ivars().controls.borrow().as_ref() {
                    controls.glass_labels[scheme_index]
                        .setStringValue(&NSString::from_str(&format!("{percent:.0}%")));
                }
            }
            _ => {}
        }
    }
}

/// The status-item glyph, optionally ringed to show the popup is on.
//
// lockFocus/unlockFocus are deprecated in favour of
// `NSImage(size:flipped:drawingHandler:)`, which needs a `block2` closure;
// this composes two fixed-size glyphs once at launch, where the older pair
// is equivalent and simpler.
#[allow(deprecated)]
fn icon_image(running: bool) -> Option<Retained<NSImage>> {
    let data = NSData::with_bytes(MENU_BAR_ICON);
    let book = NSImage::initWithData(NSImage::alloc(), &data)?;
    let box_size = CGSize {
        width: ICON_BOX,
        height: ICON_BOX,
    };
    if !running {
        book.setSize(box_size);
        book.setTemplate(true);
        return Some(book);
    }

    let canvas = NSImage::initWithSize(NSImage::alloc(), box_size);
    canvas.lockFocus();
    // The image is a template, so only its coverage matters here; macOS
    // tints the result for the menu bar's own appearance.
    NSColor::blackColor().set();
    let inset = 0.75;
    let ring = NSBezierPath::bezierPathWithOvalInRect(CGRect {
        origin: CGPoint { x: inset, y: inset },
        size: CGSize {
            width: ICON_BOX - inset * 2.0,
            height: ICON_BOX - inset * 2.0,
        },
    });
    ring.setLineWidth(1.5);
    ring.stroke();
    let offset = (ICON_BOX - RINGED_GLYPH) / 2.0;
    book.drawInRect(CGRect {
        origin: CGPoint {
            x: offset,
            y: offset,
        },
        size: CGSize {
            width: RINGED_GLYPH,
            height: RINGED_GLYPH,
        },
    });
    canvas.unlockFocus();
    canvas.setTemplate(true);
    Some(canvas)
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

/// `NSEvent` is only reached through `currentEvent`; naming it keeps the
/// import honest.
#[allow(dead_code)]
fn _event_type(_: &NSEvent) {}
