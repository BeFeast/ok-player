//! Windows folder paths as text. Nothing here asks a disk or a server, so a
//! folder that is away can be added, compared and removed at once.

/// The one spelling a chosen folder is kept in: `C:\Films`, `D:\` or
/// `\\server\share\Films`. `None` when it is not a full path to a drive or share.
pub(super) fn folder(path: &str) -> Option<String> {
    let path = path.replace('/', r"\");
    let path = match path.strip_prefix(r"\\?\") {
        Some(rest) => match rest.get(..4) {
            Some(unc) if unc.eq_ignore_ascii_case(r"UNC\") => format!(r"\\{}", &rest[4..]),
            _ => rest.to_owned(),
        },
        None => path,
    };
    let (root, rest) = if let Some(share) = path.strip_prefix(r"\\") {
        let mut parts = share.splitn(3, '\\');
        let (server, name) = (parts.next()?, parts.next()?);
        if server.is_empty() || name.is_empty() || matches!(server, "." | "?") {
            return None;
        }
        (
            format!(r"\\{server}\{name}"),
            parts.next().unwrap_or_default(),
        )
    } else {
        let mut start = path.chars();
        let letter = start.next().filter(char::is_ascii_alphabetic)?;
        let rest = start.as_str().strip_prefix(r":\")?;
        (format!("{}:", letter.to_ascii_uppercase()), rest)
    };
    let mut result = root;
    let mut bare = true;
    for part in rest.split('\\').filter(|part| !part.is_empty()) {
        if matches!(part, "." | "..") {
            return None;
        }
        result.push('\\');
        result.push_str(part);
        bare = false;
    }
    // `D:` alone would mean the current folder of that drive.
    if bare && result.ends_with(':') {
        result.push('\\');
    }
    Some(result)
}

/// Whether `path` is `folder` or inside it. Windows names ignore case.
pub(super) fn holds(folder: &str, path: &str) -> bool {
    let parts = |text: &str| -> Vec<String> {
        text.split(['\\', '/'])
            .filter(|part| !part.is_empty())
            .map(str::to_lowercase)
            .collect()
    };
    parts(path).starts_with(&parts(folder))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_has_one_spelling() {
        for (given, kept) in [
            (r"C:\Films", Some(r"C:\Films")),
            (r"c:\Films\", Some(r"C:\Films")),
            ("C:/Films/Новое", Some(r"C:\Films\Новое")),
            (r"\\?\C:\Films", Some(r"C:\Films")),
            (r"D:\", Some(r"D:\")),
            (r"\\server\share", Some(r"\\server\share")),
            (r"\\server\share\", Some(r"\\server\share")),
            (r"\\?\UNC\server\share\Films", Some(r"\\server\share\Films")),
            ("D:", None),
            ("Films", None),
            (r"\Films", None),
            (r"C:\Films\..\Other", None),
            (r"\\server", None),
            (r"\\.\PhysicalDrive0", None),
            (r"\\?\Volume{0000}\Films", None),
            ("ё", None),
            ("", None),
        ] {
            assert_eq!(folder(given).as_deref(), kept, "{given}");
        }
    }

    #[test]
    fn a_folder_holds_what_is_in_it_in_any_case() {
        for (outer, inner, held) in [
            (r"C:\Films", r"c:\FILMS\2024", true),
            (r"C:\Films", r"C:\films", true),
            (r"C:\Фильмы", r"C:\фильмы\а", true),
            (r"C:\Films", r"C:\Films 2", false),
            (r"C:\Films\2024", r"C:\Films", false),
            (r"D:\", r"d:\Films", true),
            (r"D:\", r"E:\Films", false),
            (r"\\Server\Share", r"\\server\share\Films", true),
            (r"\\server\share", r"\\server\share2", false),
        ] {
            assert_eq!(holds(outer, inner), held, "{outer} {inner}");
        }
    }
}
