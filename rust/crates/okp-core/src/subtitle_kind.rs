//! Which of the subtitles of one language a track is: the full text, the one for the hard of
//! hearing, or the forced one, which has only what is foreign in the film (#1769).
//!
//! A file says it with a flag. Many files have it in the title only, and libmpv before 0.41 does
//! not read the flag for the hard of hearing in Matroska.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SubtitleKind {
    pub forced: bool,
    pub hearing_impaired: bool,
}

impl SubtitleKind {
    /// Of the tracks of one language the lowest goes first.
    #[must_use]
    pub fn rank(self) -> u8 {
        match self {
            Self { forced: true, .. } => 2,
            Self {
                hearing_impaired: true,
                ..
            } => 1,
            Self { .. } => 0,
        }
    }
}

/// What the title of a track inside a film says, by whole words.
#[must_use]
pub fn told_by_title(title: &str) -> SubtitleKind {
    let title = title.to_lowercase();
    let words = title.split(|c: char| !c.is_alphanumeric());
    let words: Vec<_> = words.filter(|word| !word.is_empty()).collect();
    let pair = |first: &[&str], second: fn(&str) -> bool| {
        let mut pairs = words.windows(2);
        pairs.any(|pair| first.contains(&pair[0]) && second(pair[1]))
    };
    let forced = |word: &str| {
        matches!(word, "forced" | "signs")
            || word.starts_with("форсир")
            || word.starts_with("надпис")
    };
    let full = |word: &&str| *word == "full" || word.starts_with("полны");
    SubtitleKind {
        forced: words.iter().any(|word| forced(word))
            && !words.iter().any(full)
            && !pair(&["non", "not", "no", "не"], forced),
        hearing_impaired: words.iter().any(|word| matches!(*word, "sdh" | "cc"))
            || pair(&["hearing"], |word| word == "impaired"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_title_says_which_subtitles_these_are() {
        for (title, rank) in [
            ("", 0),
            ("Full", 0),
            ("Russian", 0),
            ("Forced", 2),
            ("Russian (forced)", 2),
            ("RUS_FORCED [Netflix]", 2),
            ("Форсированные", 2),
            ("Русские форсир.", 2),
            ("Non-forced", 0),
            ("Not Forced", 0),
            ("Signs & Songs", 2),
            ("Надписи", 2),
            ("Designs", 0),
            ("Full + Forced", 0),
            ("Полные и форсированные", 0),
            ("Unforced errors", 0),
            ("English SDH", 1),
            ("English [CC]", 1),
            ("Hearing Impaired", 1),
            ("Accent", 0),
            ("Forced SDH", 2),
        ] {
            assert_eq!(told_by_title(title).rank(), rank, "{title}");
        }
    }
}
