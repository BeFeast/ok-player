use super::*;

use gtk::gio;

/// Where the shipped icons live inside the binary. `GtkApplication` derives this
/// same path from the application ID and registers it on the display's icon
/// theme by itself; we still add it explicitly, because the icons have to be
/// registered as a `GResource` first and adding the path afterwards is what
/// makes the theme rescan it.
pub(crate) const CHROME_ICON_RESOURCE_PATH: &str = "/com/befeast/okplayer/icons";

/// The prefix that makes an icon name ours.
///
/// The shell used to ask for the standard freedesktop names, which reads well on
/// paper and does not survive contact with a real desktop: a registered resource
/// path is consulted only *after* every theme in the selected theme's
/// inheritance chain, so a third-party theme that carries `system-search-symbolic`
/// keeps supplying its own magnifier no matter what the application ships. That
/// is what the operator photographed in #731 - `MacTahoe`'s ring-and-stub
/// magnifier in our Settings rail, resolved perfectly, simply not ours.
///
/// A private namespace is the mechanism that does hold: nothing shadows a name
/// no theme defines, so `okp-*` always resolves to the file below, on every
/// desktop, without overriding the user's icon theme for anything else (GTK's
/// own file chooser and portals keep the host's icons).
pub(crate) const CHROME_ICON_PREFIX: &str = "okp-";

/// Every icon the chrome renders. The inventory was assembled from the shell's
/// own call sites and then completed by observation - running the shell against
/// a stripped icon theme under `GTK_DEBUG=icontheme` and reading back what GTK
/// asked for - because widget internals request names that never appear in the
/// source. `edit-clear` (`GtkSearchEntry`'s clear button), `pan-down`
/// (`GtkMenuButton`/`GtkDropDown` arrows) and `process-working` (`GtkSpinner`)
/// were all found that way; grep alone would have missed them.
pub(crate) const CHROME_ICONS: &[&str] = &[
    "okp-arrow-down-up-symbolic",
    "okp-audio-volume-high-symbolic",
    "okp-audio-volume-low-symbolic",
    "okp-audio-volume-muted-symbolic",
    "okp-audio-x-generic-symbolic",
    "okp-camera-photo-symbolic",
    "okp-dialog-error-symbolic",
    "okp-dialog-information-symbolic",
    "okp-dialog-warning-symbolic",
    "okp-document-open-recent-symbolic",
    "okp-document-open-symbolic",
    "okp-document-send-symbolic",
    "okp-edit-clear-all-symbolic",
    "okp-edit-clear-symbolic",
    "okp-edit-copy-symbolic",
    "okp-edit-find-symbolic",
    "okp-emblem-system-symbolic",
    "okp-go-down-symbolic",
    "okp-go-next-symbolic",
    "okp-go-previous-symbolic",
    "okp-go-up-symbolic",
    "okp-image-x-generic-symbolic",
    "okp-insert-link-symbolic",
    "okp-list-add-symbolic",
    "okp-list-drag-handle-symbolic",
    "okp-list-remove-symbolic",
    "okp-media-playback-pause-symbolic",
    "okp-media-playback-start-symbolic",
    "okp-media-seek-forward-symbolic",
    "okp-media-skip-backward-symbolic",
    "okp-media-skip-forward-symbolic",
    "okp-media-view-subtitles-symbolic",
    "okp-network-server-symbolic",
    "okp-non-starred-symbolic",
    "okp-object-select-symbolic",
    "okp-pan-down-symbolic",
    "okp-process-working-symbolic",
    "okp-starred-symbolic",
    "okp-system-search-symbolic",
    "okp-thumbs-down-symbolic",
    "okp-thumbs-up-symbolic",
    "okp-user-bookmarks-symbolic",
    "okp-video-x-generic-symbolic",
    "okp-view-conceal-symbolic",
    "okp-view-fullscreen-symbolic",
    "okp-view-grid-symbolic",
    "okp-view-list-symbolic",
    "okp-view-more-symbolic",
    "okp-view-pin-symbolic",
    "okp-view-restore-symbolic",
    "okp-window-close-symbolic",
];

/// The shipped icons that `scripts/generate-chrome-icons.py` still draws, by
/// stem. Everything else in the set is Lucide artwork under ISC and MIT (see
/// THIRD-PARTY-NOTICES.md), so the generator must not write it.
///
/// Nothing at runtime resolves icons by provenance - this records the split for
/// the tests that hold the generator and the shipped set to it.
#[cfg(test)]
pub(crate) const GENERATED_CHROME_ICON_STEMS: &[&str] = &["process-working"];

/// Names the chrome still resolves through the host theme and GTK's own builtin
/// icons, each with the reason it is not ours to own.
pub(crate) const THEME_ONLY_ICONS: &[(&str, &str)] = &[
    (
        "image-missing",
        "GTK's last-resort marker for a name that resolved to nothing. Shipping a \
         copy would replace the evidence of a failure with a picture of one.",
    ),
    (
        "com.befeast.okplayer",
        "the application icon. It is desktop integration, installed into hicolor \
         by the packages, and #731 leaves it untouched.",
    ),
];

/// Make the shipped icons resolvable, and make them win.
pub(crate) fn register_chrome_icons() {
    gio::resources_register_include!("okp-chrome-icons.gresource")
        .expect("the shipped chrome icons must register");

    let Some(display) = gdk::Display::default() else {
        return;
    };
    // Unconditionally, even though `GtkApplication` already added this path:
    // adding it is what invalidates the icon theme, and the theme has to be
    // rescanned now that the resource behind the path exists. A repeated path
    // costs one extra directory scan and nothing else.
    let theme = gtk::IconTheme::for_display(&display);
    theme.add_resource_path(CHROME_ICON_RESOURCE_PATH);
    report_chrome_icon_inventory(&theme);
}

/// Say, on the running application's own authority, where each chrome icon came
/// from.
///
/// "Ours wins" is a claim about resolution under whatever icon theme the desktop
/// happens to have selected, so the shell resolves the whole inventory and
/// reports the file behind every name. The GUI gate reads these lines back; a
/// host theme that had taken one of our names would show up as a `file://`
/// source instead of a `resource://` one.
fn report_chrome_icon_inventory(theme: &gtk::IconTheme) {
    if env::var_os("OKP_DEBUG_INTERACTIONS").is_none() {
        return;
    }
    println!(
        "interaction: chrome-icon-theme name={} count={}",
        theme.theme_name(),
        CHROME_ICONS.len()
    );
    for name in CHROME_ICONS {
        let paintable = theme.lookup_icon(
            name,
            &[],
            16,
            1,
            gtk::TextDirection::None,
            gtk::IconLookupFlags::empty(),
        );
        let source = paintable
            .file()
            .map(|file| file.uri().to_string())
            .unwrap_or_else(|| "none".to_owned());
        println!("interaction: chrome-icon name={name} source={source}");
    }
    for (name, _) in THEME_ONLY_ICONS {
        println!("interaction: chrome-icon-theme-only name={name}");
    }
}

/// The shipped name that stands in for a standard freedesktop name.
pub(crate) fn chrome_icon_for(standard: &str) -> Option<&'static str> {
    CHROME_ICONS
        .iter()
        .copied()
        .find(|name| name.strip_prefix(CHROME_ICON_PREFIX) == Some(standard))
}

/// Rewrite the standard icon names GTK's own widget internals set on themselves.
///
/// A widget that builds its own `GtkImage` asks for a standard name from inside
/// GTK, where neither the call site nor the resource path can reach it. The name
/// is reachable on the instance, though, so replace it there.
fn adopt_chrome_icons(widget: &impl IsA<gtk::Widget>) {
    let mut next = widget.as_ref().first_child();
    while let Some(child) = next {
        if let Some(image) = child.downcast_ref::<gtk::Image>()
            && let Some(name) = image.icon_name()
            && let Some(ours) = chrome_icon_for(name.as_str())
        {
            image.set_icon_name(Some(ours));
        }
        adopt_chrome_icons(&child);
        next = child.next_sibling();
    }
}

/// A `GtkSearchEntry` that draws the shipped magnifier and clear button.
///
/// This is the widget from the #731 report. Its two icons are created by GTK
/// from `system-search-symbolic` and `edit-clear-symbolic`, so they appear
/// nowhere in this crate's source and are re-themed on the instance instead -
/// once at construction and again on every map, because a re-theme is cheap and
/// GTK is free to rebuild its own children.
pub(crate) fn chrome_search_entry() -> gtk::SearchEntry {
    let search = gtk::SearchEntry::new();
    adopt_chrome_icons(&search);
    search.connect_map(adopt_chrome_icons);
    search
}

#[cfg(test)]
mod tests {
    use super::*;
    use gtk::{gdk_pixbuf, glib};
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    fn crate_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
    }

    fn icon_dir() -> PathBuf {
        crate_dir().join("icons")
    }

    fn shipped_files() -> BTreeSet<String> {
        gio::resources_register_include!("okp-chrome-icons.gresource")
            .expect("the shipped chrome icons must register");
        gio::functions::resources_enumerate_children(
            "/com/befeast/okplayer/icons/scalable/actions/",
            gio::ResourceLookupFlags::NONE,
        )
        .expect("the shipped chrome icons must be enumerable")
        .into_iter()
        .map(|name| name.to_string())
        .collect()
    }

    /// The inventory check: every name the table claims is shipped is in the
    /// binary. Delete one SVG under `icons/` and this is the test that fails,
    /// naming it.
    #[test]
    fn every_named_chrome_icon_is_shipped_in_the_binary() {
        let shipped = shipped_files();
        let missing: Vec<&str> = CHROME_ICONS
            .iter()
            .copied()
            .filter(|name| !shipped.contains(&format!("{name}.svg")))
            .collect();
        assert!(
            missing.is_empty(),
            "chrome icons named but not shipped: {missing:?}"
        );
    }

    /// And nothing rides along unnamed, so the table stays the inventory rather
    /// than a subset of one.
    #[test]
    fn nothing_ships_that_the_inventory_does_not_name() {
        let named: BTreeSet<String> = CHROME_ICONS
            .iter()
            .map(|name| format!("{name}.svg"))
            .collect();
        let extra: Vec<String> = shipped_files().difference(&named).cloned().collect();
        assert!(
            extra.is_empty(),
            "icons shipped but not in the inventory: {extra:?}"
        );
    }

    #[test]
    fn the_inventory_is_sorted_and_unique() {
        let mut sorted = CHROME_ICONS.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.as_slice(), CHROME_ICONS);
    }

    #[test]
    fn every_shipped_name_carries_the_prefix_and_the_symbolic_suffix() {
        for name in CHROME_ICONS {
            assert!(
                name.starts_with(CHROME_ICON_PREFIX) && name.ends_with("-symbolic"),
                "{name} is not a shipped chrome icon name"
            );
        }
    }

    /// An icon theme that carries every standard name the chrome used to ask
    /// for, each drawn as one marker no OK Player icon resembles. It stands in
    /// for MacTahoe from the #731 report: the names resolve perfectly, to a file
    /// that is not ours.
    fn write_hostile_theme(root: &Path) {
        let actions = root.join("OkpHostileTheme/actions/24");
        std::fs::create_dir_all(&actions).expect("the hostile theme directory");
        std::fs::write(
            root.join("OkpHostileTheme/index.theme"),
            "[Icon Theme]\nName=OkpHostileTheme\nInherits=hicolor\nDirectories=actions/24\n\n\
             [actions/24]\nSize=24\nContext=Actions\nType=Fixed\n",
        )
        .expect("the hostile theme index");
        let marker = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24"><rect x="2" y="2" width="20" height="20" fill="#f2f2f2"/><rect x="7" y="7" width="10" height="10" fill="#101010"/></svg>"##;
        for name in CHROME_ICONS {
            let standard = name
                .strip_prefix(CHROME_ICON_PREFIX)
                .expect("a chrome icon carries the prefix");
            std::fs::write(actions.join(format!("{standard}.svg")), marker)
                .expect("a hostile icon");
        }
    }

    /// The hostile theme as the display's icon theme for as long as the guard
    /// lives. All display-backed tests share one display, so a theme left behind
    /// would change what every later test lays out, and point it at a scratch
    /// directory that is gone.
    struct HostileDisplayTheme {
        icons: gtk::IconTheme,
        settings: gtk::Settings,
        search_path: Vec<PathBuf>,
        name: Option<glib::GString>,
    }

    impl HostileDisplayTheme {
        fn select(display: &gdk::Display, themes: &Path) -> Self {
            let icons = gtk::IconTheme::for_display(display);
            let settings = gtk::Settings::for_display(display);
            let guard = Self {
                search_path: icons.search_path(),
                name: settings.gtk_icon_theme_name(),
                icons,
                settings,
            };
            guard.icons.add_search_path(themes);
            guard
                .settings
                .set_gtk_icon_theme_name(Some("OkpHostileTheme"));
            guard
        }
    }

    impl Drop for HostileDisplayTheme {
        fn drop(&mut self) {
            self.settings.set_gtk_icon_theme_name(self.name.as_deref());
            let search_path: Vec<&Path> = self.search_path.iter().map(PathBuf::as_path).collect();
            self.icons.set_search_path(&search_path);
        }
    }

    /// The inventory, established by resolution rather than by reading source
    /// text: every shipped file and every name the table claims is looked up
    /// through a real `GtkIconTheme` that has the hostile theme selected, and
    /// each one has to come out of the binary. A name that survives only in dead
    /// code or a comment resolves to nothing here, and a rename of a local
    /// changes nothing. Driven under Xvfb by
    /// `scripts/smoke-linux-chrome-icon-resolution.sh`.
    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn every_chrome_icon_resolves_from_the_binary_under_a_hostile_theme() {
        let themes = tempfile::tempdir().expect("a scratch directory");
        write_hostile_theme(themes.path());
        let search_path = themes.path().to_path_buf();
        let mut names: BTreeSet<String> =
            CHROME_ICONS.iter().map(|name| (*name).to_owned()).collect();
        names.extend(
            shipped_files()
                .iter()
                .map(|file| file.trim_end_matches(".svg").to_owned()),
        );

        crate::tests::on_gtk_thread(move || {
            gio::resources_register_include!("okp-chrome-icons.gresource")
                .expect("the shipped chrome icons must register");
            let theme = gtk::IconTheme::new();
            theme.set_search_path(&[search_path.as_path()]);
            theme.set_theme_name(Some("OkpHostileTheme"));
            theme.add_resource_path(CHROME_ICON_RESOURCE_PATH);
            let source_of = |name: &str| {
                theme
                    .lookup_icon(
                        name,
                        &[],
                        16,
                        1,
                        gtk::TextDirection::None,
                        gtk::IconLookupFlags::empty(),
                    )
                    .file()
                    .map(|file| file.uri().to_string())
                    .unwrap_or_default()
            };

            // The control inside the test: the hostile theme is really selected,
            // so a standard name does resolve to the theme's file here.
            let standard = source_of("system-search-symbolic");
            assert!(
                standard.contains("OkpHostileTheme"),
                "the hostile theme was not in effect: {standard}"
            );

            let foreign: Vec<String> = names
                .iter()
                .filter_map(|name| {
                    let source = source_of(name);
                    (!source.starts_with("resource:///com/befeast/okplayer/icons/"))
                        .then(|| format!("{name} -> {source:?}"))
                })
                .collect();
            assert!(
                foreign.is_empty(),
                "chrome icons that did not come out of the binary: {foreign:?}"
            );
        });
    }

    /// The spinner override, exercised. `GtkSpinner` is the only widget whose
    /// icon the shell cannot name: it takes `process-working-symbolic` from the
    /// theme unless the stylesheet points the node at the shipped copy, and the
    /// settings smoke never shows one. This puts the real `MediaStateOverlay` into
    /// its loading state under the hostile theme and lets it draw; the driver
    /// script reads the icon lookups GTK made while it did.
    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn the_loading_spinner_draws_the_shipped_icon_while_the_host_theme_carries_its_name() {
        let themes = tempfile::tempdir().expect("a scratch directory");
        write_hostile_theme(themes.path());
        let search_path = themes.path().to_path_buf();

        crate::tests::on_gtk_thread(move || {
            let display = gdk::Display::default().expect("a display");
            let _theme = HostileDisplayTheme::select(&display, &search_path);
            register_chrome_icons();
            let _css = crate::tests::AppStylesheet::install();

            let app = crate::tests::test_application();
            let window = gtk::ApplicationWindow::builder()
                .application(&app)
                .default_width(640)
                .default_height(360)
                .build();
            let root = tempfile::tempdir().unwrap();
            let state = Rc::new(RefCell::new(PlayerState {
                settings: settings::SettingsStore::open_at(root.path().join("settings.json")),
                ..PlayerState::default()
            }));
            let overlay =
                MediaStateOverlay::new(&window, Rc::clone(&state), Rc::new(StatusToast::new()));
            let host = gtk::Overlay::new();
            host.set_child(Some(&gtk::Box::new(gtk::Orientation::Vertical, 0)));
            host.add_overlay(overlay.widget());
            window.set_child(Some(&host));
            window.present();

            overlay.update(
                CanvasLayers {
                    cue: Some(CanvasCue::Loading),
                    ..CanvasLayers::default()
                },
                false,
                None,
                None,
                None,
                false,
            );
            // The spinner is revealed only after LOADING_REVEAL_DELAY, then needs frames.
            for _ in 0..40 {
                crate::tests::settle_main_loop(5);
            }
            println!(
                "chrome-spinner: spinning={} mapped={} revealed={} size={}x{}",
                overlay.spinner.is_spinning(),
                overlay.spinner.is_mapped(),
                overlay.revealer.reveals_child(),
                overlay.spinner.width(),
                overlay.spinner.height(),
            );
            assert!(
                overlay.revealer.reveals_child(),
                "the loading state never revealed"
            );
            assert!(
                overlay.spinner.is_spinning() && overlay.spinner.is_mapped(),
                "the loading spinner is not on screen"
            );
            window.destroy();
        });
    }

    /// The CSS-driven nodes are the third way an icon gets requested, and the
    /// only way to take one is by name in the stylesheet. Read the names out of
    /// the stylesheet the shell actually installs, and resolve every one of them
    /// against what the binary ships.
    #[test]
    fn css_driven_icon_nodes_name_the_shipped_icons() {
        let mut named = BTreeSet::new();
        for (index, _) in OKP_STYLESHEET.match_indices("-gtk-icontheme('") {
            let start = index + "-gtk-icontheme('".len();
            let rest = &OKP_STYLESHEET[start..];
            let end = rest.find('\'').expect("a CSS icon name must be closed");
            named.insert(rest[..end].to_owned());
        }
        let shipped = shipped_files();
        for name in &named {
            assert!(
                shipped.contains(&format!("{name}.svg")),
                "the stylesheet points a node at {name}, which the binary does not ship"
            );
        }
        assert_eq!(
            named.len(),
            2,
            "the stylesheet's CSS-driven icon nodes changed: {named:?}"
        );
    }

    fn icon_files() -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = std::fs::read_dir(icon_dir())
            .expect("the shipped icon directory must be readable")
            .map(|entry| entry.expect("reading the icon directory failed").path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "svg"))
            .collect();
        files.sort();
        files
    }

    /// #731 rejected text glyphs outright: a glyph renders only if the matched
    /// font carries the codepoint, which is the same class of failure by another
    /// route.
    #[test]
    fn no_shipped_icon_draws_text() {
        for path in icon_files() {
            let svg = std::fs::read_to_string(&path).expect("an icon must be readable");
            for forbidden in ["<text", "<tspan", "font-family"] {
                assert!(
                    !svg.contains(forbidden),
                    "{} draws {forbidden}",
                    path.display()
                );
            }
        }
    }

    /// The bytes of one shipped icon, as the binary carries them.
    fn shipped_bytes(name: &str) -> glib::Bytes {
        gio::functions::resources_lookup_data(
            &format!("/com/befeast/okplayer/icons/scalable/actions/{name}"),
            gio::ResourceLookupFlags::NONE,
        )
        .unwrap_or_else(|err| panic!("{name} is not in the binary: {err}"))
    }

    /// Decodes icon bytes through gdk-pixbuf's stream loader with no format
    /// hint - `gdk_pixbuf_new_from_stream` - which is how GTK up to 4.18 (the
    /// 4.14 of Ubuntu 24.04) loads a symbolic SVG icon out of a resource. GTK
    /// 4.20 and later parse symbolic icons themselves, into a render node, and
    /// take neither gdk-pixbuf nor librsvg on the way; see
    /// `shipped_icons_stay_inside_gtks_symbolic_node_vocabulary` for that path.
    /// Measured on gdk-pixbuf 2.42: a root element 249 bytes in is recognised
    /// and one 264 bytes in is not, by this call and by `Pixbuf::from_file`
    /// alike.
    fn decode_through_gdk_pixbuf(bytes: &glib::Bytes) -> Result<gdk_pixbuf::Pixbuf, glib::Error> {
        let stream = gio::MemoryInputStream::from_bytes(bytes);
        gdk_pixbuf::Pixbuf::from_stream(&stream, gio::Cancellable::NONE)
    }

    fn painted_pixels(pixbuf: &gdk_pixbuf::Pixbuf) -> usize {
        let bytes = pixbuf.read_pixel_bytes();
        let channels = pixbuf.n_channels() as usize;
        let stride = pixbuf.rowstride() as usize;
        let width = pixbuf.width() as usize;
        (0..pixbuf.height() as usize)
            .map(|y| {
                bytes[y * stride..y * stride + width * channels]
                    .chunks(channels)
                    .filter(|pixel| channels < 4 || pixel[3] > 0)
                    .count()
            })
            .sum()
    }

    /// Every icon the binary ships decodes through gdk-pixbuf's stream loader,
    /// the path GTK 4.14-4.18 loads it by, and paints something. The first cut
    /// of this set put its provenance comment between the XML declaration and
    /// the root element, which pushed `<svg` past the loader's sniff window:
    /// every chrome icon came up as GTK's image-missing marker with
    /// "Unrecognized image file format" in the log, and a byte search for
    /// `<svg` is not what decides that - the loader is. (GTK 4.20+ never
    /// reaches this loader for a symbolic icon; a bad icon there renders blank
    /// without a warning, which is what the vocabulary test below guards.)
    #[test]
    fn every_shipped_icon_decodes_through_gdk_pixbufs_stream_loader_and_paints() {
        for name in shipped_files() {
            let pixbuf = decode_through_gdk_pixbuf(&shipped_bytes(&name))
                .unwrap_or_else(|err| panic!("{name} does not decode through gdk-pixbuf: {err}"));
            // The set is drawn on the 16px grid (one upstream extent rounds to
            // 15.98, which rasterises to 15 or 16 rows), and a glyph on it has
            // dozens of inked pixels - the sparsest shipped one has 24 - so an
            // icon that came out tiny or nearly blank would be as invisible as
            // one that did not decode. The floor sits at half the sparsest.
            assert!(
                pixbuf.width() == 16 && (15..=16).contains(&pixbuf.height()),
                "{name} decodes to {}x{}, not the 16px grid",
                pixbuf.width(),
                pixbuf.height()
            );
            let inked = painted_pixels(&pixbuf);
            assert!(inked >= 12, "{name} decodes but paints only {inked} pixels");
        }
    }

    /// Pins the failure the test above guards against, so the guard cannot go
    /// vacuous: a shipped icon with a comment between its XML declaration and
    /// its root element - the first cut's layout, with the comment made longer
    /// than any sniff buffer gdk-pixbuf reads (4 KiB), so the pin does not
    /// depend on the exact window - is refused by that same loader as an
    /// unknown format, while the same comment inside the element is taken.
    #[test]
    fn a_root_element_past_the_sniff_window_is_refused_by_gdk_pixbufs_stream_loader() {
        let name = shipped_files()
            .into_iter()
            .next()
            .expect("at least one chrome icon ships");
        let original = shipped_bytes(&name);
        let comment = format!("<!-- {} -->\n", "provenance ".repeat(400));
        assert!(comment.len() > 4096);

        let text = String::from_utf8(original.to_vec()).expect("icons are UTF-8");
        let root = text.find("<svg").expect("an icon has a root element");
        let ahead = format!("{}{comment}{}", &text[..root], &text[root..]);
        let error = decode_through_gdk_pixbuf(&glib::Bytes::from_owned(ahead.into_bytes()))
            .expect_err("a root element past the sniff window must be refused");
        assert_eq!(
            error.kind::<gdk_pixbuf::PixbufError>(),
            Some(gdk_pixbuf::PixbufError::UnknownType),
            "unexpected refusal: {error}"
        );

        let open_end = root + text[root..].find('>').expect("the root element opens") + 1;
        let inside = format!("{}{comment}{}", &text[..open_end], &text[open_end..]);
        decode_through_gdk_pixbuf(&glib::Bytes::from_owned(inside.into_bytes()))
            .expect("the same comment inside the root element decodes");
    }

    /// One element of a shipped icon: its name and its attributes, in order.
    fn svg_elements(svg: &str) -> Vec<(String, Vec<(String, String)>)> {
        // Strip comments first: the provenance comment is free text.
        let mut text = String::new();
        let mut rest = svg;
        while let Some(start) = rest.find("<!--") {
            text.push_str(&rest[..start]);
            let end = rest[start..].find("-->").expect("a comment closes") + start + 3;
            rest = &rest[end..];
        }
        text.push_str(rest);
        let mut elements = Vec::new();
        let mut cursor = text.as_str();
        while let Some(open) = cursor.find('<') {
            let tag = &cursor[open + 1..];
            let close = tag.find('>').expect("a tag closes");
            let body = tag[..close].trim_end_matches('/').trim();
            cursor = &tag[close + 1..];
            if body.starts_with('?') || body.starts_with('/') {
                continue;
            }
            let (name, attrs) = body.split_once(char::is_whitespace).unwrap_or((body, ""));
            let mut attributes = Vec::new();
            let mut attrs = attrs.trim();
            while let Some(eq) = attrs.find("=\"") {
                let key = attrs[..eq].trim().to_owned();
                let value_start = eq + 2;
                let value_end = attrs[value_start..]
                    .find('"')
                    .expect("an attribute value closes")
                    + value_start;
                attributes.push((key, attrs[value_start..value_end].to_owned()));
                attrs = attrs[value_end + 1..].trim();
            }
            elements.push((name.to_owned(), attributes));
        }
        elements
    }

    fn is_plain_number(value: &str) -> bool {
        !value.is_empty() && value.parse::<f64>().is_ok()
    }

    /// GTK 4.20 and later do not hand a symbolic icon to gdk-pixbuf or librsvg:
    /// `gsk_render_node_new_from_bytes_symbolic` (gtk/gdktextureutils.c,
    /// `start_element_cb`, GTK 4.20.0 and 4.22.2) parses the SVG itself into a
    /// render node, and an icon it cannot parse falls back to GTK's own SVG
    /// renderer, where a parse failure draws nothing and logs nothing. That
    /// parser has a small vocabulary, and it diverges from librsvg in ways a
    /// decode through gdk-pixbuf cannot see, so the set has to stay inside the
    /// vocabulary the two GTK generations share:
    ///
    /// * elements: `svg`, `g`, `circle`, `path` (4.22 adds `rect` and ignores
    ///   `defs`, `style`, `metadata` and editor namespaces; 4.20 refuses them);
    /// * `svg` carries numeric `width` and `height` (an optional `px` suffix),
    ///   and a `viewBox`, if present, that is exactly `0 0 width height` - the
    ///   parser applies no viewBox transform, so any other box renders wrong;
    /// * a shape's attributes come from the parser's list - anything else
    ///   (`transform`, `clip-path`, `visibility` before 4.22) is an unknown
    ///   attribute and the whole icon falls back;
    /// * `g` is skipped as an element, so every attribute on it is dropped: a
    ///   `transform` or `opacity` there renders differently from librsvg. Only
    ///   `fill` (a colour, overridden by the recolour anyway) and `id` may sit
    ///   on it;
    /// * without a `class`, a shape is always filled and never stroked -
    ///   `fill="none"` is ignored, and stroke attributes are too - so a shape
    ///   says neither; `class` itself selects semantic colours and is not used.
    #[test]
    fn shipped_icons_stay_inside_gtks_symbolic_node_vocabulary() {
        const SHAPE_ATTRIBUTES: &[&str] = &[
            "class",
            "opacity",
            "fill-rule",
            "fill-opacity",
            "stroke-width",
            "stroke-opacity",
            "stroke-linecap",
            "stroke-linejoin",
            "stroke-miterlimit",
            "stroke-dasharray",
            "stroke-dashoffset",
            "fill",
            "stroke",
            "style",
            "id",
            "color",
            "overflow",
            "d",
            "cx",
            "cy",
            "r",
        ];
        for path in icon_files() {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_owned();
            let svg = std::fs::read_to_string(&path).expect("an icon must be readable");
            let elements = svg_elements(&svg);
            assert_eq!(
                elements.first().map(|(element, _)| element.as_str()),
                Some("svg"),
                "{name}: the first element is the root"
            );
            for (element, attributes) in &elements {
                let attribute = |key: &str| {
                    attributes
                        .iter()
                        .find(|(k, _)| k == key)
                        .map(|(_, v)| v.as_str())
                };
                match element.as_str() {
                    "svg" => {
                        let size = |key: &str| {
                            let value = attribute(key)
                                .unwrap_or_else(|| panic!("{name}: the root has no {key}"));
                            let value = value.strip_suffix("px").unwrap_or(value);
                            assert!(is_plain_number(value), "{name}: {key}=\"{value}\"");
                            value.parse::<f64>().expect("checked above")
                        };
                        let (width, height) = (size("width"), size("height"));
                        if let Some(view_box) = attribute("viewBox") {
                            let parts: Vec<f64> = view_box
                                .split(' ')
                                .map(|part| part.parse::<f64>().unwrap_or(f64::NAN))
                                .collect();
                            assert!(
                                parts == [0.0, 0.0, width, height],
                                "{name}: viewBox=\"{view_box}\" is not 0 0 {width} {height}; GTK's node \
                                 parser applies no viewBox transform"
                            );
                        }
                    }
                    "g" => {
                        for (key, _) in attributes {
                            assert!(
                                key == "fill" || key == "id",
                                "{name}: <g {key}=…> - GTK's node parser skips <g> and drops its \
                                 attributes"
                            );
                        }
                    }
                    "circle" | "path" => {
                        for (key, value) in attributes {
                            assert!(
                                SHAPE_ATTRIBUTES.contains(&key.as_str()),
                                "{name}: <{element} {key}=…> is outside GTK's node parser vocabulary"
                            );
                            assert!(
                                (key != "fill" || value != "none") && !key.starts_with("stroke"),
                                "{name}: <{element} {key}=\"{value}\"> - the node parser always \
                                 fills and never strokes a class-less shape"
                            );
                            assert!(
                                key != "class",
                                "{name}: <{element} class> selects semantic colours"
                            );
                        }
                        if element == "circle" {
                            for key in ["cx", "cy", "r"] {
                                if let Some(value) = attribute(key) {
                                    assert!(is_plain_number(value), "{name}: {key}=\"{value}\"");
                                }
                            }
                        } else {
                            let d =
                                attribute("d").unwrap_or_else(|| panic!("{name}: a path has no d"));
                            assert!(
                                d.chars().all(|c| c.is_ascii_digit()
                                    || matches!(
                                        c,
                                        'M' | 'L'
                                            | 'H'
                                            | 'V'
                                            | 'C'
                                            | 'S'
                                            | 'Q'
                                            | 'T'
                                            | 'A'
                                            | 'Z'
                                            | 'm'
                                            | 'l'
                                            | 'h'
                                            | 'v'
                                            | 'c'
                                            | 's'
                                            | 'q'
                                            | 't'
                                            | 'a'
                                            | 'z'
                                            | '.'
                                            | '-'
                                            | '+'
                                            | ' '
                                            | ','
                                            | 'e'
                                            | 'E'
                                    )),
                                "{name}: d=\"{d}\" is not SVG path data"
                            );
                        }
                    }
                    other => panic!(
                        "{name}: <{other}> is outside the vocabulary GTK 4.20's node parser handles"
                    ),
                }
            }
        }
    }

    /// The whole set is drawn as fills: the converter renders every Lucide
    /// stroke as a filled outline, so each icon carries its weight in its
    /// geometry and one recolouring rule covers the set whichever way a GTK
    /// version applies it (an alpha mask over the whole drawing, or a `fill`
    /// rewrite). A stroked icon would be the odd one out on either path.
    #[test]
    fn shipped_icons_are_fills_only() {
        for path in icon_files() {
            let svg = std::fs::read_to_string(&path).expect("an icon must be readable");
            assert!(
                !svg.contains("stroke"),
                "{} uses a stroke, which GTK will not recolour",
                path.display()
            );
        }
    }

    /// Symbolic recolour keys off the file name, and the 16px grid is what the
    /// whole set is drawn on.
    #[test]
    fn shipped_icons_declare_the_symbolic_grid() {
        for path in icon_files() {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("");
            assert!(
                name.starts_with(CHROME_ICON_PREFIX) && name.ends_with("-symbolic.svg"),
                "{name} is not named as a symbolic icon"
            );
            let svg = std::fs::read_to_string(&path).expect("an icon must be readable");
            // The grid is the rule, not the literal string: upstream artwork can
            // carry a rounded extent (`0 0 16 15.980469`) from the tool that drew
            // it, which is the same 16px grid and renders identically.
            let box_attr = svg
                .split_once("viewBox=\"")
                .and_then(|(_, rest)| rest.split_once('"'))
                .map(|(value, _)| value.to_string())
                .unwrap_or_default();
            let extent: Vec<f64> = box_attr
                .split_whitespace()
                .filter_map(|value| value.parse::<f64>().ok())
                .collect();
            assert!(
                extent.len() == 4
                    && extent[0] == 0.0
                    && extent[1] == 0.0
                    && (extent[2] - 16.0).abs() < 0.05
                    && (extent[3] - 16.0).abs() < 0.05,
                "{name} is not drawn on the 16px grid: viewBox=\"{box_attr}\""
            );
        }
    }

    #[test]
    fn theme_only_icons_each_carry_a_reason() {
        for (name, reason) in THEME_ONLY_ICONS {
            assert!(!name.is_empty(), "a theme-only entry has no name");
            assert!(reason.len() > 40, "{name} is allowlisted without a reason");
        }
    }

    /// The generator used to own the whole chrome set. Now that the set is
    /// Lucide artwork apart from one icon, running it must no longer write the
    /// rest: it would overwrite Lucide files with GPL-3-headered script drawings
    /// and silently contradict THIRD-PARTY-NOTICES.md. The old assertion here
    /// required the opposite - that it draws every shipped name - so it is
    /// replaced rather than relaxed.
    #[test]
    fn the_generator_writes_only_the_still_first_party_icon() {
        // Run the generator and judge what it writes: exactly the still first-party
        // icons, byte-identical to the shipped copies, and none of the retired set
        // (which would overwrite the Lucide artwork shipped under the same names).
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let out = tempfile::tempdir().expect("generator output directory");
        let status = std::process::Command::new("python3")
            .arg(manifest.join("../../../scripts/generate-chrome-icons.py"))
            .arg(out.path())
            .stdout(std::process::Stdio::null())
            .status()
            .expect("python3 must run the icon generator");
        assert!(status.success(), "the icon generator failed: {status}");

        let mut written = std::fs::read_dir(out.path())
            .expect("generator output")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .into_string()
                    .expect("utf-8")
            })
            .collect::<Vec<_>>();
        written.sort();
        let mut expected = GENERATED_CHROME_ICON_STEMS
            .iter()
            .map(|stem| format!("{CHROME_ICON_PREFIX}{stem}-symbolic.svg"))
            .collect::<Vec<_>>();
        expected.sort();
        assert_eq!(
            written, expected,
            "the generator writes exactly the first-party icons"
        );

        for name in &written {
            let generated = std::fs::read(out.path().join(name)).expect("generated icon");
            let shipped = std::fs::read(manifest.join("icons").join(name)).expect("shipped icon");
            assert_eq!(
                generated, shipped,
                "{name} differs from the generator's output"
            );
        }
    }

    #[test]
    fn every_generated_icon_stem_is_actually_shipped() {
        for stem in GENERATED_CHROME_ICON_STEMS {
            let name = format!("{CHROME_ICON_PREFIX}{stem}-symbolic");
            assert!(
                CHROME_ICONS.contains(&name.as_str()),
                "{name} is generated but not shipped"
            );
        }
    }
}
