//! Which of the sounds of one language a track is: the ordinary one, one on which somebody talks
//! about the film, or one that also tells what is to be seen (#1779).
//!
//! libmpv passes on a flag for the last one only, and few files set it. Most say it in the title.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SoundKind {
    pub commentary: bool,
    pub description: bool,
}

/// What a sound is by its flag, and by whole words of its title.
#[must_use]
pub fn kind_of(visual_impaired: bool, title: Option<&str>) -> SoundKind {
    let title = title.unwrap_or_default().to_lowercase();
    let words = title.split(|c: char| !c.is_alphanumeric());
    let words: Vec<_> = words.filter(|word| !word.is_empty()).collect();
    let begins = |with: &[&str]| {
        let mut words = words.iter();
        words.any(|word| with.iter().any(|with| word.starts_with(with)))
    };
    let pair = |first: &str, second: &str| {
        let mut pairs = words.windows(2);
        pairs.any(|pair| pair[0].starts_with(first) && pair[1].starts_with(second))
    };
    // The Russian word for a description can be made with that for a commentary.
    let russian_description = begins(&["тифло"]);
    let commentary = [
        "comment",
        "coment",
        "komment",
        "koment",
        "коммент",
        "комент",
    ];
    // Many languages write "audio commentary" as one word.
    let of_audio = |word: &&str| {
        let mut audio = ["audio", "аудио", "аудіо"].iter();
        let rest = audio.find_map(|audio| word.strip_prefix(audio));
        rest.is_some_and(|rest| commentary.iter().any(|with| rest.starts_with(with)))
    };
    SoundKind {
        commentary: !russian_description && (begins(&commentary) || words.iter().any(of_audio)),
        description: visual_impaired
            || russian_description
            || words.contains(&"ad")
            || begins(&["audiodes", "descripti", "described", "hörfilm"])
            || begins(&["аудиодескр", "аудиоопис", "аудіодескр", "аудіоопис"])
            || pair("audio", "descri")
            || pair("audio", "deskr")
            || pair("аудио", "дескр")
            || pair("аудио", "опис")
            || pair("аудіо", "дескр")
            || pair("аудіо", "опис")
            || pair("visual", "impaired"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_title_says_which_sound_this_is() {
        for (title, commentary, description) in [
            ("", false, false),
            ("Surround 5.1", false, false),
            ("Дубляж", false, false),
            ("Original", false, false),
            ("Director's Commentary", true, false),
            ("Commentaires du réalisateur", true, false),
            ("Audiokommentar", true, false),
            ("Комментарий режиссёра", true, false),
            ("Аудиокомментарий", true, false),
            ("Аудиокомментарии создателей", true, false),
            ("Русский (с комментариями)", true, false),
            ("Аудіокоментар", true, false),
            ("Komentarz reżysera", true, false),
            ("Komentář režiséra", true, false),
            ("English AD", false, true),
            ("Audio Description", false, true),
            ("English [Descriptive]", false, true),
            ("Audiodescripción", false, true),
            ("Audio deskrypcja", false, true),
            ("Тифлокомментарий", false, true),
            ("Тифло-комментарий", false, true),
            ("Аудиодескрипция", false, true),
            ("Аудио дескрипция", false, true),
            ("Аудиоописание", false, true),
            ("Аудио описание", false, true),
            ("Аудіоопис", false, true),
            ("Аудіо опис", false, true),
            ("Аудіо дескрипція", false, true),
            ("For the visually impaired", false, true),
            ("Adventure", false, false),
            ("Recommended", false, false),
            ("Аудио 5.1", false, false),
        ] {
            let kind = SoundKind {
                commentary,
                description,
            };
            assert_eq!(kind_of(false, Some(title)), kind, "{title}");
        }
        assert!(kind_of(true, None).description);
    }
}
