//! What a subtitle file on disk says: its text in the encodings such files come in, and whether
//! its right-to-left lines are typed in reading order.

/// The text of a subtitle file: UTF-8, UTF-16 with a byte order mark, or one of the single-byte
/// encodings of Russian, Hebrew and Western subtitles.
#[must_use]
pub fn decode(bytes: &[u8]) -> String {
    if let Some((encoding, _)) = encoding_rs::Encoding::for_bom(bytes) {
        return encoding.decode(bytes).0.into_owned();
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_owned();
    }
    single_byte(bytes).decode(bytes).0.into_owned()
}

fn single_byte(bytes: &[u8]) -> &'static encoding_rs::Encoding {
    let count = |test: fn(&u8) -> bool| bytes.iter().filter(|byte| test(byte)).count();
    let high = count(|byte| *byte >= 0xc0);
    // Accented letters stand among many plain ones.
    if high < count(u8::is_ascii_alphabetic) {
        encoding_rs::WINDOWS_1252
    } else if count(|byte| (0xe0..=0xfa).contains(byte)) * 20 >= high * 19 {
        // Hebrew letters end at 0xFA. Russian has capitals below them and ы, э, ю, я above.
        encoding_rs::WINDOWS_1255
    } else {
        encoding_rs::WINDOWS_1251
    }
}

/// Whether the right-to-left lines were typed for a player that lays them out from the left:
/// the full stop or question mark of a sentence is then at the beginning of its line, and a
/// speaker's dash at the end.
#[must_use]
pub fn is_reordered_for_left_to_right<'a>(texts: impl IntoIterator<Item = &'a str>) -> bool {
    let (mut reordered, mut natural) = (0_usize, 0_usize);
    for line in texts.into_iter().flat_map(str::lines) {
        // Direction marks do not print.
        let line = line.trim_matches(|c: char| {
            c.is_whitespace() || matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}')
        });
        if !line
            .chars()
            .find(|c| c.is_alphabetic())
            .is_some_and(is_right_to_left)
        {
            continue;
        }
        // An unfinished sentence may go on with dots in either kind of file.
        let dots = |text: &str| text.starts_with("..") || text.starts_with('…');
        let ends_sentence = |c: char| matches!(c, '.' | '?' | '!' | ',');
        reordered += usize::from(line.starts_with(ends_sentence) && !dots(line));
        reordered += usize::from(line.ends_with(" -"));
        natural += usize::from(line.ends_with(ends_sentence) && !line.ends_with(".."));
        natural += usize::from(line.starts_with("- "));
    }
    reordered > natural
}

const fn is_right_to_left(c: char) -> bool {
    matches!(c, '\u{590}'..='\u{8ff}' | '\u{fb1d}'..='\u{fdff}' | '\u{fe70}'..='\u{feff}')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subtitle_files_are_read_in_the_encodings_they_come_in() {
        let russian = "Вы не видели мою шляпу?\nОна была здесь.";
        let hebrew = "ראית את הכובע שלי?\nהוא היה כאן, David.";
        let french = "Où est mon chapeau ? Il était là.";
        for (text, encoding) in [
            (russian, encoding_rs::WINDOWS_1251),
            (hebrew, encoding_rs::WINDOWS_1255),
            (french, encoding_rs::WINDOWS_1252),
        ] {
            assert_eq!(decode(text.as_bytes()), text);
            assert_eq!(
                decode(&encoding.encode(text).0),
                text,
                "{}",
                encoding.name()
            );
            let wide =
                |unit: fn(u16) -> [u8; 2]| text.encode_utf16().flat_map(unit).collect::<Vec<_>>();
            assert_eq!(
                decode(&[vec![0xff, 0xfe], wide(u16::to_le_bytes)].concat()),
                text
            );
            assert_eq!(
                decode(&[vec![0xfe, 0xff], wide(u16::to_be_bytes)].concat()),
                text
            );
            assert_eq!(decode(format!("\u{feff}{text}").as_bytes()), text);
        }
        assert_eq!(decode(b""), "");
    }

    #[test]
    fn punctuation_typed_at_the_wrong_end_is_told_from_reading_order() {
        for natural in [
            "ראית את הכובע שלי?\n- מי שם, David?",
            "...ואז הלכנו הביתה.",
            "...ואז הלכנו",
            "\u{202b}שלום, עולם.\u{202c}",
            "שלום",
            "He said: שלום!\n.NET is not Hebrew",
            "Привет, мир!",
            ".Hello",
            "",
        ] {
            assert!(!is_reordered_for_left_to_right([natural]), "{natural}");
        }
        for reordered in [
            "?ראית את הכובע שלי\n?מי שם -",
            ".שלום, עולם",
            "מי שם -",
            "\u{202a}!בוא הנה\u{202c}",
        ] {
            assert!(is_reordered_for_left_to_right([reordered]), "{reordered}");
        }
        // One slip does not decide for the file.
        assert!(!is_reordered_for_left_to_right([".שלום", "שלום.", "כן."]));
        assert!(is_reordered_for_left_to_right([".שלום", "שלום.", ".כן"]));
    }
}
