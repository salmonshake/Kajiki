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
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType, NSMenu, NSMenuItem};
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
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    PANEL.with(|cell| f(cell.get_or_init(|| Panel::new(mtm))));
}

/// Builds the panel ahead of the first key.
pub fn warm_up(_mtm: MainThreadMarker) {
    with_panel(|_| {});
}

/// Applies a click on candidate `index` to the controller that showed the
/// window. Runs on the main thread (from the panel's mouseDown:).
pub fn candidate_clicked(index: usize) {
    let Some(controller) = ACTIVE.with(|a| a.borrow().as_ref().and_then(Weak::load)) else {
        return;
    };
    // SAFETY: `-[IMKInputController client]` returns the current client, which
    // conforms to IMKTextInput.
    let client: Option<Retained<AnyObject>> = unsafe { msg_send![&*controller, client] };
    let Some(client) = client else { return };
    controller.guarded((), || {
        controller.sync_settings();
        let response = {
            let mut session = controller.ivars().session.borrow_mut();
            let Some(session) = session.as_mut() else {
                return;
            };
            session.select_candidate(index)
        };
        if response.handled {
            controller.apply(&response, &client);
        }
    });
}

/// Applies a click on prediction `index` (while typing or right after a
/// commit) to the controller that showed the panel.
pub fn prediction_clicked(index: usize) {
    let Some(controller) = ACTIVE.with(|a| a.borrow().as_ref().and_then(Weak::load)) else {
        return;
    };
    // SAFETY: `-[IMKInputController client]` returns the current client, which
    // conforms to IMKTextInput.
    let client: Option<Retained<AnyObject>> = unsafe { msg_send![&*controller, client] };
    let Some(client) = client else { return };
    controller.guarded((), || {
        controller.sync_settings();
        let response = {
            let mut session = controller.ivars().session.borrow_mut();
            let Some(session) = session.as_mut() else {
                return;
            };
            session.select_prediction(index)
        };
        if response.handled {
            controller.apply(&response, &client);
        }
    });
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
    /// The last caret rectangle used to place a panel.
    last_anchor: Cell<Option<Rect>>,
    /// Whether this controller last set non-empty marked text.
    had_marked_text: Cell<bool>,
}

define_class!(
    #[unsafe(super(IMKInputController))]
    #[name = "KajikiInputController"]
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
                last_anchor: Cell::new(None),
                had_marked_text: Cell::new(false),
            });
            unsafe { msg_send![super(this), initWithServer: server, delegate: delegate, client: client] }
        }

        #[unsafe(method(handleEvent:client:))]
        fn handle_event(&self, event: Option<&NSEvent>, sender: Option<&AnyObject>) -> Bool {
            let (Some(event), Some(client)) = (event, sender) else { return Bool::NO };
            let _interval = crate::signpost::interval(crate::signpost::Name::Key);
            match self.guarded(None, || Some(self.handle_key_event(event, client))) {
                Some(handled) => handled,
                None => {
                    // The session was reset after a panic: drop whatever marked
                    // text it had and let the client have the key.
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        clear_marked_text(client);
                    }));
                    Bool::NO
                }
            }
        }

        #[unsafe(method(commitComposition:))]
        fn commit_composition(&self, sender: Option<&AnyObject>) {
            crate::debug_log("commitComposition");
            self.guarded((), || self.commit_pending(sender));
        }

        #[unsafe(method(deactivateServer:))]
        fn deactivate_server(&self, sender: Option<&AnyObject>) {
            self.guarded((), || self.commit_pending(sender));
            self.ivars().last_anchor.set(None);
            self.ivars().had_marked_text.set(false);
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
            self.guarded((), || {
                crate::settings::reload_if_changed();
                self.sync_settings();
            });
            unsafe { msg_send![super(self), activateServer: sender] }
        }

        /// IMK calls this with the input mode's name (`com.apple.inputmethod.*`,
        /// the keys of `tsInputModeListKey` in Info.plist) when the user picks
        /// one of Kajiki's input sources: from the menu, with fn, or with the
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
                self.guarded((), || {
                    self.sync_settings();
                    let response = self
                        .ivars()
                        .session
                        .borrow_mut()
                        .as_mut()
                        .map(|session| session.set_mode(mode));
                    if let (Some(response), Some(client)) = (response, sender)
                        && response.handled
                    {
                        // The system already shows this mode: do not select it again.
                        self.apply_inner(&response, client, false);
                    }
                });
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
            self.guarded((), || {
                self.sync_settings();
            });
        }
    }
);

impl Controller {
    /// The body of `handleEvent:client:`, run inside `guarded`.
    fn handle_key_event(&self, event: &NSEvent, client: &AnyObject) -> Bool {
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
        let characters = event
            .characters()
            .map(|s| s.to_string())
            .unwrap_or_default();
        let Some(key) = map_key(event.keyCode(), &characters, mods) else {
            let dismissed = self
                .ivars()
                .session
                .borrow_mut()
                .as_mut()
                .is_some_and(|session| session.dismiss_zero_query());
            if dismissed {
                self.hide_ui();
            }
            return Bool::NO;
        };
        let response = {
            let mut session = self.ivars().session.borrow_mut();
            let Some(session) = session.as_mut() else {
                return Bool::NO;
            };
            let _interval = crate::signpost::interval(crate::signpost::Name::Session);
            session.handle(key)
        };
        if crate::debug_log_enabled()
            && let Some(engine) = engine()
        {
            crate::debug_log(&format!(
                "key {:?}: handled={} commit={} preedit_parts={} predictions={} candidates={} boundaries={} bigram_keys={}",
                debug_key_kind(key),
                response.handled,
                response.commit.is_some(),
                response.preedit.parts.len(),
                response.predictions.as_ref().map_or(0, |p| p.items.len()),
                response.candidates.is_some(),
                engine.boundary_count(),
                engine.bigram_key_count(),
            ));
        }
        self.apply(&response, client);
        Bool::new(response.handled)
    }

    /// Runs `f`, catching a panic: unwinding into Objective-C would abort the
    /// whole input method. The panic hook has logged where it happened (never
    /// the text); this controller's session is replaced by a fresh one, the
    /// panel is hidden and `fallback` is returned.
    fn guarded<R>(&self, fallback: R, f: impl FnOnce() -> R) -> R {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
            Ok(value) => value,
            Err(_) => {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    self.recover_after_panic();
                }));
                fallback
            }
        }
    }

    fn recover_after_panic(&self) {
        let settings = self.ivars().settings.get();
        let secret = crate::settings::secret_mode();
        let session = engine().map(|e| {
            let mut session = Session::with_settings(e, settings);
            session.set_secret_mode(secret);
            session
        });
        if let Ok(mut slot) = self.ivars().session.try_borrow_mut() {
            *slot = session;
        }
        self.ivars().had_marked_text.set(false);
        self.hide_ui();
    }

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
        let text = self
            .ivars()
            .session
            .borrow_mut()
            .as_mut()
            .and_then(|s| s.commit_all());
        if let (Some(text), Some(client)) = (text, sender)
            && !text.is_empty()
        {
            insert_text(client, &text);
            if crate::settings::is_learning_active(self.ivars().settings.get()) {
                crate::save_history_soon();
            }
        }
        self.hide_ui();
        self.ivars().had_marked_text.set(false);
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

    /// The anchor for a prediction panel: the caret when the client can report
    /// it, otherwise the last anchor seen, otherwise nothing (the panel is
    /// hidden rather than shown at the screen origin).
    fn resolve_prediction_anchor(&self, response: &Response, client: &AnyObject) -> Option<Rect> {
        if !response.preedit.is_empty() {
            let r = caret_rect(client, 0);
            if is_valid_anchor(r) {
                self.ivars().last_anchor.set(Some(r));
                Some(r)
            } else {
                self.ivars().last_anchor.get()
            }
        } else {
            // The caret query first, as for marked text (Mozc does the same);
            // right after a commit some clients report a stale or off-screen
            // rectangle for the selection.
            let r = caret_rect(client, 0);
            let debug = crate::debug_log_enabled();
            if !debug && is_valid_anchor(r) {
                self.ivars().last_anchor.set(Some(r));
                return Some(r);
            }
            let sel = caret_rect_at_selection(client);
            if debug {
                crate::debug_log(&format!(
                    "next-word panel rects: caret=({:.0},{:.0},{:.0},{:.0}) selection={:?}",
                    r.x,
                    r.y,
                    r.width,
                    r.height,
                    sel.map(|s| (s.x.round(), s.y.round(), s.width.round(), s.height.round()))
                ));
            }
            if is_valid_anchor(r) {
                crate::debug_log("next-word panel anchor: caret");
                self.ivars().last_anchor.set(Some(r));
                return Some(r);
            }
            if let Some(r) = sel {
                crate::debug_log("next-word panel anchor: selection");
                self.ivars().last_anchor.set(Some(r));
                return Some(r);
            }
            let last = self.ivars().last_anchor.get();
            crate::debug_log(if last.is_some() {
                "next-word panel anchor: last"
            } else {
                "next-word panel anchor: none (panel hidden)"
            });
            last
        }
    }

    /// Writes a response to the client and panel. A mode change made inside
    /// Kajiki (Eisu / Kana keys) also selects the matching input source, so
    /// the menu bar and fn follow it (Mozc's switchDisplayMode).
    fn apply(&self, response: &Response, client: &AnyObject) {
        self.apply_inner(response, client, true);
    }

    fn apply_inner(&self, response: &Response, client: &AnyObject, select_input_source: bool) {
        let settings = self.ivars().settings.get();
        if let Some(text) = &response.commit {
            insert_text(client, text);
        }
        let should_set_marked = response.handled
            && (response.commit.is_some()
                || !response.preedit.is_empty()
                || self.ivars().had_marked_text.get());
        if should_set_marked {
            self.set_marked_text(response, client);
            self.ivars()
                .had_marked_text
                .set(!response.preedit.is_empty());
        }
        if let Some(view) = &response.candidates {
            let anchor = caret_rect(client, response.preedit.focus_utf16());
            if is_valid_anchor(anchor) {
                self.ivars().last_anchor.set(Some(anchor));
            }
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
            let items = view.items.iter().map(item).collect();
            if let Some(anchor) = self.resolve_prediction_anchor(response, client) {
                ACTIVE.with(|a| *a.borrow_mut() = Some(Weak::new(self)));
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

/// Apple's standard input mode names, used as the keys of Kajiki's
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
        Locale::Ja => "Kajiki の設定…",
        Locale::En => "Kajiki Settings…",
    }
}

/// Removes the client's marked text without committing it.
fn clear_marked_text(client: &AnyObject) {
    let text = NSString::from_str("");
    let not_found = NSRange::new(NSNotFound as usize, 0);
    // SAFETY: the client conforms to IMKTextInput.
    unsafe {
        let _: () = msg_send![client, setMarkedText: &*text, selectionRange: NSRange::new(0, 0), replacementRange: not_found];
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

/// Whether `rect` is a usable caret anchor rather than the zero rectangle some
/// clients report when they cannot tell where the caret is.
fn is_valid_anchor(rect: Rect) -> bool {
    rect.x.is_finite()
        && rect.y.is_finite()
        && rect.width.is_finite()
        && rect.height.is_finite()
        && (rect.height > 0.0 || rect.x != 0.0 || rect.y != 0.0)
}

/// The caret rectangle from the client's current selection, when the client
/// can report both the selection and a rectangle for a character range.
fn caret_rect_at_selection(client: &AnyObject) -> Option<Rect> {
    let responds_range: Bool =
        unsafe { msg_send![client, respondsToSelector: sel!(selectedRange)] };
    let responds_rect: Bool = unsafe {
        msg_send![client, respondsToSelector: sel!(firstRectForCharacterRange:actualRange:)]
    };
    if !responds_range.as_bool() || !responds_rect.as_bool() {
        return None;
    }
    let sel_range: NSRange = unsafe { msg_send![client, selectedRange] };
    if sel_range.location == NSNotFound as usize {
        return None;
    }
    let query = NSRange::new(sel_range.location, 0);
    let mut actual = NSRange::new(0, 0);
    let rect: NSRect =
        unsafe { msg_send![client, firstRectForCharacterRange: query, actualRange: &mut actual] };
    let rect = Rect::new(
        rect.origin.x,
        rect.origin.y,
        rect.size.width,
        rect.size.height,
    );
    is_valid_anchor(rect).then_some(rect)
}

/// The screen rectangle of marked-text character `index`, in AppKit screen
/// coordinates (what the panel placement uses).
fn caret_rect(client: &AnyObject, index: usize) -> Rect {
    let mut rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0));
    // SAFETY: the client conforms to IMKTextInput; the method fills `rect`.
    let _: Option<Retained<AnyObject>> = unsafe {
        msg_send![client, attributesForCharacterIndex: index, lineHeightRectangle: &mut rect]
    };
    Rect::new(
        rect.origin.x,
        rect.origin.y,
        rect.size.width,
        rect.size.height,
    )
}

fn item(c: &ime_core::Candidate) -> Item {
    Item {
        text: c.surface.clone(),
        annotation: annotation(c.source),
    }
}

fn annotation(source: CandidateSource) -> Option<Annotation> {
    match source {
        CandidateSource::HalfWidth | CandidateSource::HalfWidthKatakana => {
            Some(Annotation::HalfWidth)
        }
        CandidateSource::FullWidth => Some(Annotation::FullWidth),
        CandidateSource::Date => Some(Annotation::Date),
        CandidateSource::Emoji => Some(Annotation::Emoji),
        CandidateSource::Symbol => Some(Annotation::Symbol),
        CandidateSource::Emoticon => Some(Annotation::Emoticon),
        CandidateSource::TypoCorrection => Some(Annotation::Corrected),
        _ => None,
    }
}

/// A key's kind for the diagnostic log: never the typed character itself.
fn debug_key_kind(key: ime_session::Key) -> &'static str {
    use ime_session::Key;
    match key {
        Key::Char(_) => "char",
        Key::Space => "space",
        Key::Enter => "enter",
        Key::Backspace => "backspace",
        Key::Escape => "escape",
        Key::Tab => "tab",
        Key::Left | Key::Right | Key::Up | Key::Down => "arrow",
        Key::ShiftLeft | Key::ShiftRight => "resize",
        _ => "other",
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
        assert_eq!(settings_menu_title(Locale::Ja), "Kajiki の設定…");
        assert_eq!(settings_menu_title(Locale::En), "Kajiki Settings…");
    }

    #[test]
    fn secret_mode_menu_title_is_localized() {
        assert_eq!(secret_mode_menu_title(Locale::Ja), "学習しないモード");
        assert_eq!(secret_mode_menu_title(Locale::En), "Secret Mode");
    }

    #[test]
    fn annotation_covers_emoji_symbol_and_emoticon() {
        assert_eq!(annotation(CandidateSource::Emoji), Some(Annotation::Emoji));
        assert_eq!(
            annotation(CandidateSource::Symbol),
            Some(Annotation::Symbol)
        );
        assert_eq!(
            annotation(CandidateSource::Emoticon),
            Some(Annotation::Emoticon)
        );
    }

    #[test]
    fn is_valid_anchor_rejects_zero_and_non_finite_rects() {
        assert!(!is_valid_anchor(Rect::new(0.0, 0.0, 0.0, 0.0)));
        assert!(!is_valid_anchor(Rect::new(f64::NAN, 0.0, 0.0, 18.0)));
        assert!(!is_valid_anchor(Rect::new(0.0, f64::NAN, 0.0, 18.0)));
        assert!(!is_valid_anchor(Rect::new(0.0, 0.0, f64::NAN, 18.0)));
        assert!(!is_valid_anchor(Rect::new(0.0, 0.0, 0.0, f64::NAN)));
        assert!(!is_valid_anchor(Rect::new(f64::INFINITY, 0.0, 0.0, 18.0)));
        assert!(is_valid_anchor(Rect::new(300.0, 600.0, 0.0, 18.0)));
        assert!(is_valid_anchor(Rect::new(100.0, 200.0, 1.0, 16.0)));
    }

    #[test]
    fn annotation_marks_typo_correction() {
        assert_eq!(
            annotation(CandidateSource::TypoCorrection),
            Some(Annotation::Corrected)
        );
    }
}
