//! The IMKInputController subclass: one per client text view. It feeds key
//! events to an `ime_session::Session` and writes the result back to the client
//! (marked text, committed text) and to the UI helper (candidates, mode HUD).

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use ime_core::{CandidateSource, Engine};
use ime_protocol::{Annotation, InputMode, Item, Rect, ToUi};
use ime_session::{Mode, Response, SegmentStyle, Session};
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyObject, Bool};
use objc2::{AllocAnyThread, DefinedClass, Message, define_class, msg_send};
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType};
use objc2_foundation::{
    NSAttributedString, NSDictionary, NSMutableAttributedString, NSNotFound, NSPoint, NSRange,
    NSRect, NSSize, NSString,
};
use objc2_input_method_kit::{IMKInputController, IMKServer};

use crate::keys::{Modifiers, map_key};
use crate::{engine, locale, primary_screen_height, ui};

// TSM highlight styles for `markForStyle:atRange:` (AERegistry.h).
const HILITE_RAW_TEXT: isize = 2;
const HILITE_CONVERTED_TEXT: isize = 4;
const HILITE_SELECTED_CONVERTED_TEXT: isize = 5;

thread_local! {
    /// The controller whose candidate window is showing (main thread only), so
    /// a click from the UI helper reaches the right session and client.
    static ACTIVE: RefCell<Option<Retained<Controller>>> = const { RefCell::new(None) };
}

/// Applies a click on candidate `index` to the controller that showed the
/// window. Runs on the main thread.
pub fn candidate_clicked(index: usize) {
    let Some(controller) = ACTIVE.with(|a| a.borrow().clone()) else { return };
    // SAFETY: `-[IMKInputController client]` returns the current client, which
    // conforms to IMKTextInput.
    let client: Option<Retained<AnyObject>> = unsafe { msg_send![&*controller, client] };
    let Some(client) = client else { return };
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
            let session = engine().map(Session::new);
            let this = this.set_ivars(Ivars { session: RefCell::new(session), ui_shown: Cell::new(false) });
            unsafe { msg_send![super(this), initWithServer: server, delegate: delegate, client: client] }
        }

        #[unsafe(method(handleEvent:client:))]
        fn handle_event(&self, event: Option<&NSEvent>, sender: Option<&AnyObject>) -> Bool {
            let (Some(event), Some(client)) = (event, sender) else { return Bool::NO };
            if event.r#type() != NSEventType::KeyDown {
                return Bool::NO;
            }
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
                if active.as_deref().is_some_and(|c| std::ptr::eq(c, self)) {
                    *active = None;
                }
            });
            unsafe { msg_send![super(self), deactivateServer: sender] }
        }
    }
);

impl Controller {
    /// Commits whatever is pending (focus moved, app switched) and hides the UI.
    fn commit_pending(&self, sender: Option<&AnyObject>) {
        let text = self.ivars().session.borrow_mut().as_mut().and_then(|s| s.commit_all());
        if let (Some(text), Some(client)) = (text, sender)
            && !text.is_empty()
        {
            insert_text(client, &text);
            crate::save_history_soon();
        }
        self.hide_ui();
    }

    fn hide_ui(&self) {
        if self.ivars().ui_shown.replace(false)
            && let Some(ui) = ui()
        {
            ui.send(&ToUi::Hide);
        }
    }

    fn apply(&self, response: &Response, client: &AnyObject) {
        if let Some(text) = &response.commit {
            insert_text(client, text);
        }
        if response.handled {
            self.set_marked_text(response, client);
        }
        if let Some(view) = &response.candidates {
            let anchor = caret_rect(client, response.preedit.focus_utf16());
            let items = view.items.iter().map(|c| Item { text: c.surface.clone(), annotation: annotation(c.source) }).collect();
            if let Some(ui) = ui() {
                ui.send(&ToUi::Candidates { anchor, items, selected: view.selected, locale: locale() });
                self.ivars().ui_shown.set(true);
                ACTIVE.with(|a| *a.borrow_mut() = Some(self.retain()));
            }
        } else if let Some(view) = &response.predictions {
            // Predictions hang under the start of the composition.
            let anchor = caret_rect(client, 0);
            let items = view.items.iter().map(|c| Item { text: c.surface.clone(), annotation: annotation(c.source) }).collect();
            if let Some(ui) = ui() {
                ui.send(&ToUi::Prediction { anchor, items, selected: view.selected, locale: locale() });
                self.ivars().ui_shown.set(true);
            }
        } else {
            self.hide_ui();
        }
        if response.commit.is_some() {
            crate::save_history_soon();
        }
        if let Some(mode) = response.mode_changed {
            let mode = match mode {
                Mode::Hiragana => InputMode::Hiragana,
                Mode::Direct => InputMode::HalfWidthAlphanumeric,
            };
            if let Some(ui) = ui() {
                ui.send(&ToUi::ModeHud { anchor: caret_rect(client, 0), mode });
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

fn insert_text(client: &AnyObject, text: &str) {
    let text = NSString::from_str(text);
    let not_found = NSRange::new(NSNotFound as usize, 0);
    // SAFETY: the client conforms to IMKTextInput.
    unsafe {
        let _: () = msg_send![client, insertText: &*text, replacementRange: not_found];
    }
}

/// The screen rectangle of marked-text character `index`, in the protocol's
/// top-left coordinates.
fn caret_rect(client: &AnyObject, index: usize) -> Rect {
    let mut rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0));
    // SAFETY: the client conforms to IMKTextInput; the method fills `rect`.
    let _: Option<Retained<AnyObject>> =
        unsafe { msg_send![client, attributesForCharacterIndex: index, lineHeightRectangle: &mut rect] };
    Rect::from_appkit(rect.origin.x, rect.origin.y, rect.size.width, rect.size.height, primary_screen_height())
}

fn annotation(source: CandidateSource) -> Option<Annotation> {
    match source {
        CandidateSource::HalfWidth | CandidateSource::HalfWidthKatakana => Some(Annotation::HalfWidth),
        CandidateSource::FullWidth => Some(Annotation::FullWidth),
        CandidateSource::Date => Some(Annotation::Date),
        _ => None,
    }
}

