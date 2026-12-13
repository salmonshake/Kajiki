//! The IMKInputController subclass: one per client text view. It feeds key
//! events to an `ime_session::Session` and writes the result back to the client
//! (marked text, committed text) and to the panel (candidates, predictions,
//! mode HUD).

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use ime_core::{CandidateSource, Engine, Settings};
use ime_session::{Mode, Response, SegmentStyle, Session};
use objc2::rc::{Allocated, Retained, Weak};
use objc2::runtime::{AnyObject, Bool};
use objc2::{
    AllocAnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel,
};
use objc2_app_kit::{NSMenu, NSMenuItem, NSEvent, NSEventModifierFlags, NSEventType};
use objc2_foundation::{
    NSAttributedString, NSDictionary, NSMutableAttributedString, NSNotFound, NSPoint, NSRange,
    NSRect, NSSize, NSString,
};
use objc2_input_method_kit::{IMKInputController, IMKServer};

use crate::keys::{Modifiers, map_key};
use crate::ui::{Annotation, Content, Item, Locale, Panel, Rect};
use crate::{engine, locale};

// TSM highlight styles for `markForStyle:atRange:` (AERegistry.h).
const HILITE_RAW_TEXT: isize = 2;
const HILITE_CONVERTED_TEXT: isize = 4;
const HILITE_SELECTED_CONVERTED_TEXT: isize = 5;


thread_local! {
    /// The controller whose candidate window is showing (main thread only), so
    /// a click on the panel reaches the right session and client.
    /// Held weakly: a controller whose client went away is freed as usual.
    static ACTIVE: RefCell<Option<Weak<Controller>>> = const { RefCell::new(None) };
    /// The one panel (main thread only), made on first use.
    static PANEL: std::cell::OnceCell<Panel> = const { std::cell::OnceCell::new() };
}

/// Runs `f` with the panel, creating it first if needed.
fn with_panel(f: impl FnOnce(&Panel)) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    PANEL.with(|cell| f(cell.get_or_init(|| Panel::new(mtm))));
}

/// Builds the panel ahead of the first key.
pub fn warm_up(_mtm: MainThreadMarker) {
    with_panel(|_| {});
}

/// Applies a click on candidate `index` to the controller that showed the
/// window. Runs on the main thread (from the panel's mouseDown:).
pub fn candidate_clicked(index: usize) {
    let Some(controller) = ACTIVE.with(|a| a.borrow().as_ref().and_then(Weak::load)) else { return };
    // SAFETY: `-[IMKInputController client]` returns the current client, which
    // conforms to IMKTextInput.
    let client: Option<Retained<AnyObject>> = unsafe { msg_send![&*controller, client] };
    let Some(client) = client else { return };
    controller.sync_settings();
    let response = {
        let mut session = controller.ivars().session.borrow_mut();
        let Some(session) = session.as_mut() else { return };
        session.select_candidate(index)
    };
    if response.handled {
        controller.apply(&response, &client);
    }
}

pub struct Ivars {
    session: RefCell<Option<Session<Arc<Engine>>>>,
    /// Whether this controller last told the UI to show something.
    ui_shown: Cell<bool>,
    /// The settings this controller last applied to its session.
    settings: Cell<Settings>,
    /// The settings generation those settings came from.
    settings_gen: Cell<u64>,
    /// The volatile "do not learn" mode this controller last applied.
    secret_mode: Cell<bool>,
}

define_class!(
    #[unsafe(super(IMKInputController))]
    #[name = "ReMozcInputController"]
    #[ivars = Ivars]
    pub struct Controller;

    impl Controller {
        #[unsafe(method_id(initWithServer:delegate:client:))]
        fn init_with_server(
            this: Allocated<Self>,
            server: Option<&IMKServer>,
            delegate: Option<&AnyObject>,
            client: Option<&AnyObject>,
        ) -> Option<Retained<Self>> {
            let (settings, settings_gen) = crate::settings::current_with_gen();
            let secret_mode = crate::settings::secret_mode();
            let session = engine().map(|e| {
                let mut session = Session::with_settings(e, settings);
                session.set_secret_mode(secret_mode);
                session
            });
            let this = this.set_ivars(Ivars {
                session: RefCell::new(session),
                ui_shown: Cell::new(false),
                settings: Cell::new(settings),
                settings_gen: Cell::new(settings_gen),
                secret_mode: Cell::new(secret_mode),
            });
            unsafe { msg_send![super(this), initWithServer: server, delegate: delegate, client: client] }
        }

        #[unsafe(method(handleEvent:client:))]
        fn handle_event(&self, event: Option<&NSEvent>, sender: Option<&AnyObject>) -> Bool {
            let (Some(event), Some(client)) = (event, sender) else { return Bool::NO };
            if event.r#type() != NSEventType::KeyDown {
                return Bool::NO;
            }
            self.sync_settings();
            let flags = event.modifierFlags();
            let mods = Modifiers {
                shift: flags.contains(NSEventModifierFlags::Shift),
                control: flags.contains(NSEventModifierFlags::Control),
                option: flags.contains(NSEventModifierFlags::Option),
                command: flags.contains(NSEventModifierFlags::Command),
            };
            let characters = event.characters().map(|s| s.to_string()).unwrap_or_default();
            let Some(key) = map_key(event.keyCode(), &characters, mods) else {
                return Bool::NO;
            };
            let response = {
                let mut session = self.ivars().session.borrow_mut();
                let Some(session) = session.as_mut() else { return Bool::NO };
                session.handle(key)
            };
            self.apply(&response, client);
            Bool::new(response.handled)
        }

        #[unsafe(method(commitComposition:))]
        fn commit_composition(&self, sender: Option<&AnyObject>) {
            self.commit_pending(sender);
        }

        #[unsafe(method(deactivateServer:))]
        fn deactivate_server(&self, sender: Option<&AnyObject>) {
            self.commit_pending(sender);
            ACTIVE.with(|a| {
                let mut active = a.borrow_mut();
                let is_self = active.as_ref().and_then(Weak::load).is_some_and(|c| std::ptr::eq(&*c, self));
                if is_self {
                    *active = None;
                }
            });
            unsafe { msg_send![super(self), deactivateServer: sender] }
        }

        #[unsafe(method(activateServer:))]
        fn activate_server(&self, sender: Option<&AnyObject>) {
            crate::settings::reload_if_changed();
            self.sync_settings();
            unsafe { msg_send![super(self), activateServer: sender] }
        }

        /// IMK calls this with the input mode's name (`com.apple.inputmethod.*`,
        /// the keys of `tsInputModeListKey` in Info.plist) when the user picks
        /// one of ReMozc's input sources: from the menu, with fn, or with the
        /// Ctrl+Shift shortcuts. Like Mozc, the tag is not checked.
        #[unsafe(method(setValue:forTag:client:))]
        fn set_value_for_tag_client(
            &self,
            value: Option<&AnyObject>,
            tag: isize,
            sender: Option<&AnyObject>,
        ) {
            let mode = value
                .and_then(|value| value.downcast_ref::<NSString>())
                .and_then(|value| mode_from_mode_name(&value.to_string()));
            if let Some(mode) = mode {
                self.sync_settings();
                let response =
                    self.ivars().session.borrow_mut().as_mut().map(|session| session.set_mode(mode));
                if let (Some(response), Some(client)) = (response, sender)
                    && response.handled
                {
                    // The system already shows this mode: do not select it again.
                    self.apply_inner(&response, client, false);
                }
            }
            unsafe { msg_send![super(self), setValue: value, forTag: tag, client: sender] }
        }


        #[unsafe(method_id(menu))]
        fn menu(&self) -> Option<Retained<NSMenu>> {
            MainThreadMarker::new().map(|mtm| {
                let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(""));
                let empty = NSString::from_str("");
                let secret_title = NSString::from_str(secret_mode_menu_title(locale()));
                // SAFETY: `toggleSecretMode:` is implemented below and the
                // strings outlive the call.
                let item = unsafe {
                    menu.addItemWithTitle_action_keyEquivalent(
                        &secret_title,
                        Some(sel!(toggleSecretMode:)),
                        &empty,
                    )
                };
                let state: isize = if crate::settings::secret_mode() { 1 } else { 0 };
                // SAFETY: `NSMenuItem` is an Objective-C object that responds to
                // `setState:`.
                unsafe {
                    let _: () = msg_send![&*item, setState: state];
                }
                menu.addItem(&NSMenuItem::separatorItem(mtm));
                let title = NSString::from_str(settings_menu_title(locale()));
                // SAFETY: `showPreferences:` is implemented below and the
                // strings outlive the call.
                unsafe {
                    let _ = menu.addItemWithTitle_action_keyEquivalent(
                        &title,
                        Some(sel!(showPreferences:)),
                        &empty,
                    );
                }
                menu
            })
        }

        #[unsafe(method(showPreferences:))]
        fn show_preferences(&self, _sender: Option<&AnyObject>) {
            crate::open_settings_app();
        }

        #[unsafe(method(toggleSecretMode:))]
        fn toggle_secret_mode(&self, _sender: Option<&AnyObject>) {
            crate::settings::toggle_secret_mode();
            self.sync_settings();
        }
    }
);

impl Controller {
    /// Applies settings from the global store if their generation changed.
    /// The fast path only loads an atomic and never takes the store lock.
    fn sync_settings(&self) -> Settings {
        let current_gen = crate::settings::generation();
        if self.ivars().settings_gen.get() != current_gen {
            let (settings, new_gen) = crate::settings::current_with_gen();
            if let Some(session) = self.ivars().session.borrow_mut().as_mut() {
                session.set_settings(settings);
            }
            self.ivars().settings.set(settings);
            self.ivars().settings_gen.set(new_gen);
        }
        let secret = crate::settings::secret_mode();
        if self.ivars().secret_mode.get() != secret {
            if let Some(session) = self.ivars().session.borrow_mut().as_mut() {
                session.set_secret_mode(secret);
            }
            self.ivars().secret_mode.set(secret);
        }
        self.ivars().settings.get()
    }

    /// Commits whatever is pending (focus moved, app switched) and hides the UI.
    fn commit_pending(&self, sender: Option<&AnyObject>) {
        let text = self.ivars().session.borrow_mut().as_mut().and_then(|s| s.commit_all());
        if let (Some(text), Some(client)) = (text, sender)
            && !text.is_empty()
        {
            insert_text(client, &text);
            if crate::settings::is_learning_active(self.ivars().settings.get()) {
                crate::save_history_soon();
            }
        }
        self.hide_ui();
    }

    fn hide_ui(&self) {
        if self.ivars().ui_shown.replace(false) {
            with_panel(|panel| panel.hide());
        }
    }

    fn show_ui(&self, content: Content, anchor: Rect) {
        with_panel(|panel| panel.show(content, anchor));
        self.ivars().ui_shown.set(true);
    }

    /// Writes a response to the client and panel. A mode change made inside
    /// ReMozc (Eisu / Kana keys) also selects the matching input source, so
    /// the menu bar and fn follow it (Mozc's switchDisplayMode).
    fn apply(&self, response: &Response, client: &AnyObject) {
        self.apply_inner(response, client, true);
    }

    fn apply_inner(&self, response: &Response, client: &AnyObject, select_input_source: bool) {
        let settings = self.ivars().settings.get();
        if let Some(text) = &response.commit {
            insert_text(client, text);
        }
        if response.handled {
            self.set_marked_text(response, client);
        }
        if let Some(view) = &response.candidates {
            let anchor = caret_rect(client, response.preedit.focus_utf16());
            let items = view.items.iter().map(item).collect();
            self.show_ui(
                Content::Candidates {
                    items,
                    selected: view.selected,
                    locale: locale(),
                    font_size: settings.candidate_font_size,
                    layout: settings.candidate_layout,
                },
                anchor,
            );
            ACTIVE.with(|a| *a.borrow_mut() = Some(Weak::new(self)));
        } else if let Some(view) = &response.predictions {
            // Predictions hang under the start of the composition.
            let anchor = caret_rect(client, 0);
            let items = view.items.iter().map(item).collect();
            self.show_ui(
                Content::Prediction {
                    items,
                    selected: view.selected,
                    locale: locale(),
                    font_size: settings.candidate_font_size,
                },
                anchor,
            );
        } else {
            self.hide_ui();
        }
        if response.commit.is_some() && crate::settings::is_learning_active(settings) {
            crate::save_history_soon();
        }
        if let Some(mode) = response.mode_changed
            && select_input_source
        {
            // Not every client implements the IMKTextInput mode selector.
            // SAFETY: `client` is the IMK client object.
            let responds: Bool =
                unsafe { msg_send![client, respondsToSelector: sel!(selectInputMode:)] };
            if responds.as_bool() {
                let name = NSString::from_str(mode_name(mode));
                // SAFETY: the client conforms to IMKTextInput.
                unsafe {
                    let _: () = msg_send![client, selectInputMode: &*name];
                }
            }
        }
    }

    /// Replaces the client's marked text with the session's preedit, one
    /// clause per part, underlined by IMK's standard styles.
    fn set_marked_text(&self, response: &Response, client: &AnyObject) {
        let preedit = &response.preedit;
        let marked = NSMutableAttributedString::new();
        let mut location = 0usize;
        for part in &preedit.parts {
            let text = NSString::from_str(&part.text);
            let len = part.text.encode_utf16().count();
            let style = match part.style {
                SegmentStyle::Input => HILITE_RAW_TEXT,
                SegmentStyle::Converted => HILITE_CONVERTED_TEXT,
                SegmentStyle::Focused => HILITE_SELECTED_CONVERTED_TEXT,
            };
            // SAFETY: plain IMK / Foundation calls on the main thread.
            let attrs: Option<Retained<NSDictionary>> =
                unsafe { self.markForStyle_atRange(style, NSRange::new(location, len)) };
            let piece: Retained<NSAttributedString> = unsafe {
                msg_send![NSAttributedString::alloc(), initWithString: &*text, attributes: attrs.as_deref()]
            };
            marked.appendAttributedString(&piece);
            location += len;
        }
        let selection = NSRange::new(location, 0);
        let not_found = NSRange::new(NSNotFound as usize, 0);
        // SAFETY: the client conforms to IMKTextInput.
        unsafe {
            let _: () = msg_send![client, setMarkedText: &*marked, selectionRange: selection, replacementRange: not_found];
        }
    }
}

/// Apple's standard input mode names, used as the keys of ReMozc's
/// `tsInputModeListKey` (scripts/bundle.sh), as Mozc does.
const MODE_HIRAGANA: &str = "com.apple.inputmethod.Japanese";
const MODE_KATAKANA: &str = "com.apple.inputmethod.Japanese.Katakana";
const MODE_HALFWIDTH_KANA: &str = "com.apple.inputmethod.Japanese.HalfWidthKana";
const MODE_FULLWIDTH_ROMAN: &str = "com.apple.inputmethod.Japanese.FullWidthRoman";
const MODE_ROMAN: &str = "com.apple.inputmethod.Roman";

/// The session mode for an input mode name IMK sends.
fn mode_from_mode_name(name: &str) -> Option<Mode> {
    match name {
        MODE_HIRAGANA => Some(Mode::Hiragana),
        MODE_KATAKANA => Some(Mode::Katakana),
        MODE_HALFWIDTH_KANA => Some(Mode::HalfWidthKatakana),
        MODE_FULLWIDTH_ROMAN => Some(Mode::FullWidthRoman),
        MODE_ROMAN => Some(Mode::Direct),
        _ => None,
    }
}

/// The input mode name for a session mode.
fn mode_name(mode: Mode) -> &'static str {
    match mode {
        Mode::Hiragana => MODE_HIRAGANA,
        Mode::Katakana => MODE_KATAKANA,
        Mode::HalfWidthKatakana => MODE_HALFWIDTH_KANA,
        Mode::FullWidthRoman => MODE_FULLWIDTH_ROMAN,
        Mode::Direct => MODE_ROMAN,
    }
}

/// Title of the input menu item that toggles the volatile "do not learn" mode.
fn secret_mode_menu_title(locale: Locale) -> &'static str {
    match locale {
        Locale::Ja => "学習しないモード",
        Locale::En => "Secret Mode",
    }
}

/// Title of the input menu item that opens the settings application.
fn settings_menu_title(locale: Locale) -> &'static str {
    match locale {
        Locale::Ja => "ReMozc の設定…",
        Locale::En => "ReMozc Settings…",
    }
}

fn insert_text(client: &AnyObject, text: &str) {
    let text = NSString::from_str(text);
    let not_found = NSRange::new(NSNotFound as usize, 0);
    // SAFETY: the client conforms to IMKTextInput.
    unsafe {
        let _: () = msg_send![client, insertText: &*text, replacementRange: not_found];
    }
}

/// The screen rectangle of marked-text character `index`, in AppKit screen
/// coordinates (what the panel placement uses).
fn caret_rect(client: &AnyObject, index: usize) -> Rect {
    let mut rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0));
    // SAFETY: the client conforms to IMKTextInput; the method fills `rect`.
    let _: Option<Retained<AnyObject>> =
        unsafe { msg_send![client, attributesForCharacterIndex: index, lineHeightRectangle: &mut rect] };
    Rect::new(rect.origin.x, rect.origin.y, rect.size.width, rect.size.height)
}

fn item(c: &ime_core::Candidate) -> Item {
    Item { text: c.surface.clone(), annotation: annotation(c.source) }
}

fn annotation(source: CandidateSource) -> Option<Annotation> {
    match source {
        CandidateSource::HalfWidth | CandidateSource::HalfWidthKatakana => Some(Annotation::HalfWidth),
        CandidateSource::FullWidth => Some(Annotation::FullWidth),
        CandidateSource::Date => Some(Annotation::Date),
        CandidateSource::Emoji => Some(Annotation::Emoji),
        CandidateSource::Symbol => Some(Annotation::Symbol),
        CandidateSource::Emoticon => Some(Annotation::Emoticon),
        CandidateSource::TypoCorrection => Some(Annotation::Corrected),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;


    #[test]
    fn mode_names_round_trip() {
        for mode in [
            Mode::Hiragana,
            Mode::Katakana,
            Mode::HalfWidthKatakana,
            Mode::FullWidthRoman,
            Mode::Direct,
        ] {
            assert_eq!(mode_from_mode_name(mode_name(mode)), Some(mode));
        }
        assert_eq!(mode_from_mode_name("com.apple.inputmethod.Korean"), None);
    }

    #[test]
    fn settings_menu_title_is_localized() {
        assert_eq!(settings_menu_title(Locale::Ja), "ReMozc の設定…");
        assert_eq!(settings_menu_title(Locale::En), "ReMozc Settings…");
    }

    #[test]
    fn secret_mode_menu_title_is_localized() {
        assert_eq!(secret_mode_menu_title(Locale::Ja), "学習しないモード");
        assert_eq!(secret_mode_menu_title(Locale::En), "Secret Mode");
    }

    #[test]
    fn annotation_covers_emoji_symbol_and_emoticon() {
        assert_eq!(annotation(CandidateSource::Emoji), Some(Annotation::Emoji));
        assert_eq!(annotation(CandidateSource::Symbol), Some(Annotation::Symbol));
        assert_eq!(annotation(CandidateSource::Emoticon), Some(Annotation::Emoticon));
    }

    #[test]
    fn annotation_marks_typo_correction() {
        assert_eq!(annotation(CandidateSource::TypoCorrection), Some(Annotation::Corrected));
    }

}
