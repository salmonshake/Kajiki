//! NSEvent key-down data → `ime_session::Key`. Pure, so it is unit tested.

use ime_session::Key;

pub const KEY_RETURN: u16 = 36;
pub const KEY_L: u16 = 37;
pub const KEY_J: u16 = 38;
pub const KEY_QUOTE: u16 = 39;
pub const KEY_K: u16 = 40;
pub const KEY_SEMICOLON: u16 = 41;
pub const KEY_TAB: u16 = 48;
pub const KEY_SPACE: u16 = 49;
pub const KEY_DELETE: u16 = 51;
pub const KEY_ESCAPE: u16 = 53;
pub const KEY_ENTER: u16 = 76;
pub const KEY_JIS_YEN: u16 = 93;
/// The ANSI (US) backslash key. On JIS keyboards this key code types "]".
pub const KEY_ANSI_BACKSLASH: u16 = 42;
pub const KEY_EISU: u16 = 102;
pub const KEY_KANA: u16 = 104;
pub const KEY_PAGE_UP: u16 = 116;
pub const KEY_PAGE_DOWN: u16 = 121;
pub const KEY_LEFT: u16 = 123;
pub const KEY_RIGHT: u16 = 124;
pub const KEY_DOWN: u16 = 125;
pub const KEY_UP: u16 = 126;

/// Modifier state of a key event.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub shift: bool,
    pub control: bool,
    pub option: bool,
    pub command: bool,
}

/// Maps a key-down to a session key. `None` means the input method should not
/// handle it (shortcuts, function keys…), so the client gets it. Tab goes to
/// the session, which passes it through when nothing is being typed.
pub fn map_key(key_code: u16, characters: &str, mods: Modifiers) -> Option<Key> {
    if mods.control && mods.shift && !mods.command && !mods.option {
        match key_code {
            KEY_J => return Some(Key::ModeHiragana),
            KEY_K => return Some(Key::ModeKatakana),
            KEY_L => return Some(Key::ModeFullWidthRoman),
            KEY_SEMICOLON => return Some(Key::Eisu),
            KEY_QUOTE => return Some(Key::ModeHalfWidthKatakana),
            _ => {}
        }
    }
    if mods.command || mods.control {
        return None;
    }
    let key = match key_code {
        KEY_RETURN | KEY_ENTER => Key::Enter,
        KEY_SPACE => Key::Space,
        KEY_DELETE => Key::Backspace,
        KEY_ESCAPE => Key::Escape,
        KEY_EISU => Key::Eisu,
        KEY_KANA => Key::Kana,
        KEY_LEFT if mods.shift => Key::ShiftLeft,
        KEY_RIGHT if mods.shift => Key::ShiftRight,
        KEY_LEFT => Key::Left,
        KEY_RIGHT => Key::Right,
        KEY_DOWN => Key::Down,
        KEY_UP => Key::Up,
        KEY_PAGE_UP => Key::PageUp,
        KEY_PAGE_DOWN => Key::PageDown,
        KEY_TAB => Key::Tab,
        KEY_JIS_YEN if !mods.shift && !mods.option => Key::Yen,
        // The US "\" key follows the yen-key setting too (only when it types "\",
        // so the same key code on JIS keyboards keeps typing "]").
        KEY_ANSI_BACKSLASH if !mods.shift && !mods.option && characters == "\\" => Key::Yen,
        _ => {
            let mut chars = characters.chars();
            let c = chars.next()?;
            if chars.next().is_some() || c.is_control() || is_function_key(c) {
                return None;
            }
            Key::Char(c)
        }
    };
    Some(key)
}

/// AppKit puts F-keys, Home, Page Up and the like in the private-use range
/// U+F700–U+F8FF.
fn is_function_key(c: char) -> bool {
    ('\u{F700}'..='\u{F8FF}').contains(&c)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Modifiers = Modifiers {
        shift: false,
        control: false,
        option: false,
        command: false,
    };
    const SHIFT: Modifiers = Modifiers {
        shift: true,
        ..NONE
    };
    const CTRL_SHIFT: Modifiers = Modifiers {
        shift: true,
        control: true,
        ..NONE
    };

    #[test]
    fn letters_and_symbols_are_chars() {
        assert_eq!(map_key(0, "a", NONE), Some(Key::Char('a')));
        assert_eq!(map_key(0, "A", SHIFT), Some(Key::Char('A')));
        assert_eq!(map_key(27, "-", NONE), Some(Key::Char('-')));
    }

    #[test]
    fn special_keys() {
        assert_eq!(map_key(KEY_RETURN, "\r", NONE), Some(Key::Enter));
        assert_eq!(map_key(KEY_ENTER, "\u{3}", NONE), Some(Key::Enter));
        assert_eq!(map_key(KEY_SPACE, " ", NONE), Some(Key::Space));
        assert_eq!(map_key(KEY_DELETE, "\u{7f}", NONE), Some(Key::Backspace));
        assert_eq!(map_key(KEY_ESCAPE, "\u{1b}", NONE), Some(Key::Escape));
        assert_eq!(map_key(KEY_EISU, "", NONE), Some(Key::Eisu));
        assert_eq!(map_key(KEY_KANA, "", NONE), Some(Key::Kana));
        assert_eq!(map_key(KEY_LEFT, "\u{F702}", NONE), Some(Key::Left));
        assert_eq!(map_key(KEY_LEFT, "\u{F702}", SHIFT), Some(Key::ShiftLeft));
        assert_eq!(map_key(KEY_RIGHT, "\u{F703}", SHIFT), Some(Key::ShiftRight));
        assert_eq!(map_key(KEY_UP, "\u{F700}", NONE), Some(Key::Up));
        assert_eq!(map_key(KEY_TAB, "\t", NONE), Some(Key::Tab));
        assert_eq!(map_key(KEY_DOWN, "\u{F701}", NONE), Some(Key::Down));
        assert_eq!(map_key(KEY_PAGE_UP, "\u{F72C}", NONE), Some(Key::PageUp));
        assert_eq!(
            map_key(KEY_PAGE_DOWN, "\u{F72D}", NONE),
            Some(Key::PageDown)
        );
    }

    #[test]
    fn jis_yen_key() {
        assert_eq!(map_key(KEY_JIS_YEN, "¥", NONE), Some(Key::Yen));
        assert_eq!(map_key(KEY_JIS_YEN, "\\", NONE), Some(Key::Yen));
        assert_eq!(map_key(KEY_JIS_YEN, "|", SHIFT), Some(Key::Char('|')));
        assert_eq!(
            map_key(
                KEY_JIS_YEN,
                "\\",
                Modifiers {
                    option: true,
                    ..NONE
                }
            ),
            Some(Key::Char('\\'))
        );
        assert_eq!(
            map_key(
                KEY_JIS_YEN,
                "¥",
                Modifiers {
                    command: true,
                    ..NONE
                }
            ),
            None
        );
    }

    #[test]
    fn us_backslash_key_follows_the_yen_setting() {
        assert_eq!(map_key(KEY_ANSI_BACKSLASH, "\\", NONE), Some(Key::Yen));
        assert_eq!(
            map_key(KEY_ANSI_BACKSLASH, "|", SHIFT),
            Some(Key::Char('|'))
        );
        assert_eq!(
            map_key(
                KEY_ANSI_BACKSLASH,
                "«",
                Modifiers {
                    option: true,
                    ..NONE
                }
            ),
            Some(Key::Char('«'))
        );
        // JIS keyboards: the same key code types "]".
        assert_eq!(map_key(KEY_ANSI_BACKSLASH, "]", NONE), Some(Key::Char(']')));
    }

    #[test]
    fn ctrl_shift_switches_input_mode() {
        // NSEvent reports control characters for these combinations; the key
        // code, not `characters`, decides the mode.
        assert_eq!(map_key(KEY_J, "\u{0}", CTRL_SHIFT), Some(Key::ModeHiragana));
        assert_eq!(map_key(KEY_K, "\u{0}", CTRL_SHIFT), Some(Key::ModeKatakana));
        assert_eq!(
            map_key(KEY_L, "\u{0}", CTRL_SHIFT),
            Some(Key::ModeFullWidthRoman)
        );
        assert_eq!(map_key(KEY_SEMICOLON, "\u{0}", CTRL_SHIFT), Some(Key::Eisu));
        assert_eq!(
            map_key(KEY_QUOTE, "\u{0}", CTRL_SHIFT),
            Some(Key::ModeHalfWidthKatakana)
        );
    }

    #[test]
    fn other_ctrl_shift_combinations_pass_through() {
        let ctrl = Modifiers {
            control: true,
            ..NONE
        };
        let ctrl_shift_command = Modifiers {
            command: true,
            ..CTRL_SHIFT
        };
        let ctrl_shift_option = Modifiers {
            option: true,
            ..CTRL_SHIFT
        };
        for key_code in [KEY_J, KEY_K, KEY_L, KEY_SEMICOLON, KEY_QUOTE] {
            assert_eq!(map_key(key_code, "\u{0}", ctrl), None);
            assert_eq!(map_key(key_code, "\u{0}", ctrl_shift_command), None);
            assert_eq!(map_key(key_code, "\u{0}", ctrl_shift_option), None);
        }
    }

    #[test]
    fn shortcuts_and_function_keys_pass_through() {
        assert_eq!(
            map_key(
                8,
                "c",
                Modifiers {
                    command: true,
                    ..NONE
                }
            ),
            None
        );
        assert_eq!(
            map_key(
                0,
                "a",
                Modifiers {
                    control: true,
                    ..NONE
                }
            ),
            None
        );
        assert_eq!(map_key(122, "\u{F704}", NONE), None); // F1
        assert_eq!(map_key(0, "", NONE), None);
    }
}
