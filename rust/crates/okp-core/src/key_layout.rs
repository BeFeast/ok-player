//! One key press seen through the active keyboard layout, and the shortcut it runs.
//!
//! A toolkit reports the symbol a press typed, and that symbol moves with Shift and with the
//! layout: the key bound as `Shift+.` types `greater` on a US layout, `Cyrillic_YU` on a
//! Russian one and `less` on a Hebrew one. The binding table names keys the way the US layout
//! prints them, so a press is looked up under every name of the key it hit, best name first.
//! The shell only reads those names from its keymap; the order lives here.

use crate::shortcuts::{
    ShortcutAction, ShortcutBinding, ShortcutChord, ShortcutModifiers, action_for_key,
    chord_from_captured_key,
};

/// The XKB key code (evdev code plus 8) of the US `A` key. Its letter tells whether a layout
/// types Latin letters.
pub const US_A_KEYCODE: u32 = 38;

/// The printing keys of a US keyboard: XKB key code and canonical key name.
const US_KEYS: &[(u32, &str)] = &[
    (10, "1"),
    (11, "2"),
    (12, "3"),
    (13, "4"),
    (14, "5"),
    (15, "6"),
    (16, "7"),
    (17, "8"),
    (18, "9"),
    (19, "0"),
    (20, "minus"),
    (21, "equal"),
    (24, "q"),
    (25, "w"),
    (26, "e"),
    (27, "r"),
    (28, "t"),
    (29, "y"),
    (30, "u"),
    (31, "i"),
    (32, "o"),
    (33, "p"),
    (34, "bracketleft"),
    (35, "bracketright"),
    (38, "a"),
    (39, "s"),
    (40, "d"),
    (41, "f"),
    (42, "g"),
    (43, "h"),
    (44, "j"),
    (45, "k"),
    (46, "l"),
    (47, "semicolon"),
    (48, "apostrophe"),
    (49, "grave"),
    (51, "backslash"),
    (52, "z"),
    (53, "x"),
    (54, "c"),
    (55, "v"),
    (56, "b"),
    (57, "n"),
    (58, "m"),
    (59, "comma"),
    (60, "period"),
    (61, "slash"),
];

/// The US key at `keycode` when the active layout has no Latin letters (Russian, Hebrew,
/// Greek), `None` in a Latin layout, where the typed symbol already names the key.
/// `letter` is what the layout types at [`US_A_KEYCODE`].
pub fn us_key_for_layout(letter: Option<char>, keycode: u32) -> Option<&'static str> {
    // The Latin blocks end at U+024F.
    if !letter.is_some_and(|letter| letter.is_alphabetic() && letter > '\u{24f}') {
        return None;
    }
    US_KEYS
        .iter()
        .find(|(code, _)| *code == keycode)
        .map(|(_, name)| *name)
}

/// What a bound key press does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortcutMatch {
    Run(ShortcutAction),
    /// An auto-repeat of a held key whose action runs once per physical press: the press is
    /// taken and nothing runs.
    HeldRepeat,
}

/// One key press under every name its key has. Names are canonical and case-folded, the way
/// [`action_for_key`] compares them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyPress {
    /// The symbol the press typed: `greater`, `Cyrillic_yu`, `x`, `KP_Left`.
    pub symbol: Option<String>,
    /// With Shift held, the symbol the same key types without it: `period` for `greater`.
    pub unshifted: Option<String>,
    /// The US key in the same place, from [`us_key_for_layout`].
    pub us_key: Option<&'static str>,
    pub modifiers: ShortcutModifiers,
}

impl KeyPress {
    /// The layout-independent name of the key, for recording a shortcut and for the shell's
    /// fixed chords: the key a US keyboard prints there, whatever the press typed.
    pub fn key(&self) -> Option<&str> {
        self.us_key
            .or(self.unshifted.as_deref())
            .or(self.symbol.as_deref())
    }

    /// The chord a press records in the Settings shortcut editor.
    pub fn chord(&self) -> Result<ShortcutChord, &'static str> {
        chord_from_captured_key(self.key(), self.modifiers)
    }

    /// What this press does. `repeats` tells an auto-repeat of a held key from a new press.
    pub fn shortcut(&self, bindings: &[ShortcutBinding], repeats: bool) -> Option<ShortcutMatch> {
        let action = self.action(bindings)?;
        Some(if repeats && !action.repeats_while_held() {
            ShortcutMatch::HeldRepeat
        } else {
            ShortcutMatch::Run(action)
        })
    }

    /// The action bound to this press. The typed symbol wins, so a profile that names it
    /// (`Shift+greater`, `Cyrillic_ef`) keeps its meaning. The exception is a symbol that is
    /// another US key, such as the `.` of the Russian `/` key: there the place wins.
    pub fn action(&self, bindings: &[ShortcutBinding]) -> Option<ShortcutAction> {
        let symbol = self.symbol.as_deref();
        let displaced = symbol.is_some_and(|symbol| US_KEYS.iter().any(|(_, key)| *key == symbol));
        let names = [
            self.us_key.filter(|_| displaced),
            symbol,
            self.us_key.or(self.unshifted.as_deref()),
            symbol.and_then(keypad_twin),
        ];
        names
            .into_iter()
            .flatten()
            .find_map(|name| action_for_key(bindings, name, self.modifiers))
            .or_else(|| {
                // Some keyboards type `<` and `>` on a key of their own, without the comma
                // and period under them. The symbols still mean what the US chords print.
                let key = match symbol? {
                    "greater" => "period",
                    "less" => "comma",
                    _ => return None,
                };
                let modifiers = ShortcutModifiers {
                    shift: true,
                    ..self.modifiers
                };
                action_for_key(bindings, key, modifiers)
            })
    }
}

/// The main-block key a keypad key repeats: the arrows and paging keys it sends with Num Lock
/// off, and its digits. GDK names two of them by their older spelling.
fn keypad_twin(symbol: &str) -> Option<&str> {
    Some(match symbol.strip_prefix("KP_")? {
        "Next" => "Page_Down",
        "Prior" => "Page_Up",
        key => key,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shortcuts::default_bindings;

    fn press(symbol: &str) -> KeyPress {
        KeyPress {
            symbol: Some(symbol.to_owned()),
            ..KeyPress::default()
        }
    }

    fn shift(press: KeyPress) -> KeyPress {
        KeyPress {
            modifiers: ShortcutModifiers {
                shift: true,
                ..press.modifiers
            },
            ..press
        }
    }

    #[test]
    fn a_place_names_a_key_only_in_a_layout_without_latin_letters() {
        for letter in ['ф', 'ש', 'α', 'ش'] {
            assert_eq!(us_key_for_layout(Some(letter), 60), Some("period"));
        }
        // QWERTY, AZERTY and a layout whose first letter carries an accent.
        for letter in ['a', 'q', 'é', 'ā'] {
            assert_eq!(us_key_for_layout(Some(letter), 60), None, "{letter}");
        }
        assert_eq!(us_key_for_layout(None, 60), None);
        // Space is the same key in every layout.
        assert_eq!(us_key_for_layout(Some('ф'), 65), None);
    }

    #[test]
    fn the_keypad_with_num_lock_off_sends_the_arrow_and_paging_shortcuts() {
        let defaults = default_bindings();
        for (symbol, action) in [
            ("KP_Left", ShortcutAction::SeekBack),
            ("KP_Right", ShortcutAction::SeekForward),
            ("KP_Up", ShortcutAction::VolumeUp),
            ("KP_Down", ShortcutAction::VolumeDown),
            ("KP_Page_Up", ShortcutAction::PreviousItem),
            ("KP_Next", ShortcutAction::NextItem),
        ] {
            assert_eq!(press(symbol).action(&defaults), Some(action), "{symbol}");
        }
        assert_eq!(press("KP_4").action(&defaults), None);

        // A keypad key bound by itself keeps its own action.
        let own = ShortcutBinding {
            action: ShortcutAction::Mute,
            chord: press("KP_Left").chord().unwrap(),
        };
        let bindings: Vec<_> = std::iter::once(own).chain(defaults).collect();
        assert_eq!(
            press("KP_Left").action(&bindings),
            Some(ShortcutAction::Mute)
        );
        assert_eq!(
            press("Left").action(&bindings),
            Some(ShortcutAction::SeekBack)
        );
    }

    #[test]
    fn a_key_that_types_angle_brackets_itself_changes_the_speed() {
        let defaults = default_bindings();
        for (press, action) in [
            (press("greater"), ShortcutAction::SpeedUp),
            (shift(press("greater")), ShortcutAction::SpeedUp),
            (press("less"), ShortcutAction::SpeedDown),
            (shift(press("less")), ShortcutAction::SpeedDown),
        ] {
            assert_eq!(press.action(&defaults), Some(action), "{press:?}");
        }
        // Ctrl or Alt makes it another chord.
        let mut ctrl = shift(press("greater"));
        ctrl.modifiers.ctrl = true;
        assert_eq!(ctrl.action(&defaults), None);
    }

    #[test]
    fn a_profile_that_names_the_typed_symbol_keeps_it() {
        let bind = |chord: ShortcutChord| {
            let own = ShortcutBinding {
                action: ShortcutAction::Mute,
                chord,
            };
            std::iter::once(own)
                .chain(default_bindings())
                .collect::<Vec<_>>()
        };
        let greater = shift(press("greater"));
        let shift_period = KeyPress {
            unshifted: Some("period".to_owned()),
            ..greater.clone()
        };
        assert_eq!(
            shift_period.action(&bind(greater.chord().unwrap())),
            Some(ShortcutAction::Mute)
        );
        // Recorded by a build that stored the Russian letter: S keeps Add Subtitle in a
        // Latin layout, and the letter keeps the profile's action in the Russian one.
        let cyrillic = KeyPress {
            us_key: Some("s"),
            ..press("Cyrillic_yeru")
        };
        let bindings = bind(press("Cyrillic_yeru").chord().unwrap());
        assert_eq!(cyrillic.action(&bindings), Some(ShortcutAction::Mute));
        assert_eq!(
            press("s").action(&bindings),
            Some(ShortcutAction::AddSubtitle)
        );
    }

    #[test]
    fn a_held_key_runs_a_toggle_once_and_a_step_again() {
        let defaults = default_bindings();
        for binding in &defaults {
            let press = KeyPress {
                symbol: Some(binding.chord.key().to_owned()),
                modifiers: binding.chord.modifiers(),
                ..KeyPress::default()
            };
            let run = Some(ShortcutMatch::Run(binding.action));
            assert_eq!(press.shortcut(&defaults, false), run);
            let held = if binding.action.repeats_while_held() {
                run
            } else {
                Some(ShortcutMatch::HeldRepeat)
            };
            assert_eq!(press.shortcut(&defaults, true), held, "{binding:?}");
        }
        assert_eq!(press("q").shortcut(&defaults, true), None);
    }
}
