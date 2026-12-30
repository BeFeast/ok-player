//! Which languages libmpv asks for when it turns a subtitle on by itself.

/// Where the languages of the system stand in that choice, as far as they are not in the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum System {
    /// They have no say, or they are in the list.
    Out,
    /// They are not known here, and count more than what a film marks as its default.
    BeforeDefault,
    /// They only choose among tracks that the film marks alike.
    AfterDefault,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Languages {
    /// In the order of the wish.
    pub(crate) named: Vec<String>,
    pub(crate) system: System,
}

impl Languages {
    /// `slang` as the engine has it. `matches_system`: the option `subs-match-os-language`. An engine
    /// without it, as libmpv 0.36, puts the languages of the system in the place of `auto`, which is
    /// its default. `system`: those languages, if they can be read.
    pub(crate) fn of(
        slang: &str,
        matches_system: Option<bool>,
        system: impl FnOnce() -> Option<Vec<String>>,
    ) -> Self {
        let words = slang.split(',').map(str::trim).filter(|it| !it.is_empty());
        let mut named: Vec<_> = words.map(str::to_owned).collect();
        let mut place = System::Out;
        match matches_system {
            Some(matches) if named.is_empty() && matches => place = System::AfterDefault,
            Some(_) => {}
            None => {
                if let Some(at) = named.iter().position(|it| it == "auto") {
                    match system() {
                        Some(languages) => drop(named.splice(at..=at, languages)),
                        None => {
                            named.truncate(at);
                            place = System::BeforeDefault;
                        }
                    }
                }
            }
        }
        Self {
            named,
            system: place,
        }
    }
}

/// The languages of the viewer in their order, as libmpv reads them.
#[cfg(target_os = "macos")]
pub(crate) fn of_system() -> Option<Vec<String>> {
    use std::ffi::{CStr, c_char, c_void};

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFLocaleCopyPreferredLanguages() -> *const c_void;
        fn CFArrayGetCount(array: *const c_void) -> isize;
        fn CFArrayGetValueAtIndex(array: *const c_void, index: isize) -> *const c_void;
        fn CFStringGetCString(
            text: *const c_void,
            buffer: *mut c_char,
            size: isize,
            encoding: u32,
        ) -> u8;
        fn CFRelease(object: *const c_void);
    }
    const UTF8: u32 = 0x0800_0100;

    // SAFETY: the array is ours until it is released, its values are strings that live as long as
    // it does, and CFStringGetCString ends what it wrote into the buffer with a zero.
    unsafe {
        let array = CFLocaleCopyPreferredLanguages();
        if array.is_null() {
            return None;
        }
        let languages = (0..CFArrayGetCount(array))
            .map(|index| {
                let mut buffer = [0 as c_char; 128];
                let text = CFArrayGetValueAtIndex(array, index);
                let size = buffer.len().cast_signed();
                (CFStringGetCString(text, buffer.as_mut_ptr(), size, UTF8) != 0).then(|| {
                    CStr::from_ptr(buffer.as_ptr())
                        .to_string_lossy()
                        .into_owned()
                })
            })
            .collect();
        CFRelease(array);
        languages
    }
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn of_system() -> Option<Vec<String>> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_stands_for_the_languages_of_the_system_where_the_engine_says_so() {
        let known = || Some(vec!["en-IL".to_owned(), "he-IL".to_owned()]);
        let unknown = || None;
        let of = |slang, matches, system: fn() -> _| {
            let found = Languages::of(slang, matches, system);
            (found.named.join(" "), found.system)
        };
        let is = |named: &str, system| (named.to_owned(), system);
        // libmpv 0.36.
        assert_eq!(of("auto", None, known), is("en-IL he-IL", System::Out));
        assert_eq!(
            of("ru,auto", None, known),
            is("ru en-IL he-IL", System::Out)
        );
        assert_eq!(of("en,eng", None, known), is("en eng", System::Out));
        assert_eq!(of("auto", None, unknown), is("", System::BeforeDefault));
        assert_eq!(
            of("ru,auto,de", None, unknown),
            is("ru", System::BeforeDefault)
        );
        // Later ones.
        assert_eq!(of("", Some(true), known), is("", System::AfterDefault));
        assert_eq!(of("", Some(false), known), is("", System::Out));
        assert_eq!(of("en,eng", Some(true), known), is("en eng", System::Out));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_system_has_a_language() {
        let languages = of_system().expect("a list");
        assert!(languages.iter().any(|it| it.len() >= 2), "{languages:?}");
    }
}
