use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rustc-link-lib=X11");
    compile_chrome_icons();
    if cfg!(target_os = "linux") {
        // The headers may live outside the compiler's default search path.
        let mut include_paths = Vec::new();
        for library in ["wayland-client", "wayland-egl", "egl"] {
            let found = pkg_config::Config::new()
                .probe(library)
                .unwrap_or_else(|_| panic!("{library} development files are required"));
            include_paths.extend(found.include_paths);
        }
        let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo must provide OUT_DIR"));
        let protocols = PathBuf::from(
            pkg_config::get_variable("wayland-protocols", "pkgdatadir")
                .expect("wayland-protocols development files are required"),
        );
        let viewporter_xml = protocols.join("stable/viewporter/viewporter.xml");
        let viewporter_header = out_dir.join("viewporter-client-protocol.h");
        let viewporter_code = out_dir.join("viewporter-protocol.c");
        generate_wayland_protocol(&viewporter_xml, &viewporter_header, &viewporter_code);
        let presentation_xml = protocols.join("stable/presentation-time/presentation-time.xml");
        let presentation_header = out_dir.join("presentation-time-client-protocol.h");
        let presentation_code = out_dir.join("presentation-time-protocol.c");
        generate_wayland_protocol(&presentation_xml, &presentation_header, &presentation_code);

        cc::Build::new()
            .file("src/native_wayland_video.c")
            .file(&viewporter_code)
            .file(&presentation_code)
            .include(&out_dir)
            .includes(&include_paths)
            .warnings(true)
            .compile("okp_native_wayland_video");
        // Cargo places pkg-config libraries before this package's static archive.
        // Repeat the direct Wayland dependencies at the end so --as-needed links
        // the archive and system libmpv references correctly in Fedora RPM builds.
        println!("cargo:rustc-link-arg=-Wl,-lwayland-egl,-lwayland-client");
        println!("cargo:rerun-if-changed=src/native_wayland_video.c");
        println!("cargo:rerun-if-changed={}", viewporter_xml.display());
        println!("cargo:rerun-if-changed={}", presentation_xml.display());
    }
    println!("cargo:rerun-if-env-changed=OKP_BUILD_VERSION");
    println!("cargo:rerun-if-env-changed=OKP_PACKAGE_KIND");
    println!("cargo:rerun-if-env-changed=OKP_BUILD_SHA");
    println!("cargo:rerun-if-env-changed=OKP_UPDATE_SOURCE_SHA");
    println!("cargo:rerun-if-env-changed=OKP_FEDORA_RPM");
    watch_git_head();
    // A new tag changes a development build's version.
    for tags in ["refs/tags", "packed-refs"] {
        if let Some(path) = git_path(tags) {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }

    // A packaged build names its version. A development build takes the release line of
    // the nearest `v<major>.<minor>.<patch>` tag, the way the macOS Info.plist does, and
    // without tags (a shallow clone, a source tarball) the crate version.
    let version = env::var("OKP_BUILD_VERSION")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .or_else(nearest_release_tag)
        .or_else(|| env::var("CARGO_PKG_VERSION").ok())
        .unwrap_or_else(|| "0.0.0-dev".to_owned());
    println!("cargo:rustc-env=OKP_BUILD_VERSION={version}");

    let package_kind = env::var("OKP_PACKAGE_KIND").unwrap_or_else(|_| "development".to_owned());
    assert!(
        matches!(
            package_kind.as_str(),
            "deb" | "appimage" | "rpm" | "development"
        ),
        "OKP_PACKAGE_KIND must be deb, appimage, rpm, or development"
    );
    println!("cargo:rustc-env=OKP_PACKAGE_KIND={package_kind}");

    let sha = env::var("OKP_BUILD_SHA")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .or_else(|| {
            Command::new("git")
                .args(["rev-parse", "--short=7", "HEAD"])
                .output()
                .ok()
                .filter(|output| output.status.success())
                .and_then(|output| String::from_utf8(output.stdout).ok())
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        })
        .unwrap_or_else(|| "unknown".to_owned());
    println!("cargo:rustc-env=OKP_BUILD_SHA={sha}");
    let update_source = env::var("OKP_UPDATE_SOURCE_SHA").unwrap_or_default();
    if package_kind == "appimage" && version.starts_with("0.11.0-beta.0.") {
        assert!(
            update_source.len() == 40
                && update_source
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
            "The managed AppImage needs the full source SHA in OKP_UPDATE_SOURCE_SHA"
        );
    }
    println!("cargo:rustc-env=OKP_UPDATE_SOURCE_SHA={update_source}");
}

/// Compile the shipped chrome icons into a `GResource`.
///
/// The icons travel inside the binary, so no packaging path - the .deb script,
/// the Fedora spec, the Flatpak manifest, the AppImage tree - has to learn about
/// a new directory, and no installed file can go missing underneath the running
/// shell.
/// Rebuild when the checked-out commit changes, so the dev-build SHA follows it.
///
/// Paths come from git itself, so a worktree (where `.git` is a file), a packed
/// branch ref and any branch name all resolve. Only existing paths are watched:
/// Cargo treats a missing `rerun-if-changed` path as always stale. Outside a git
/// checkout nothing is watched and `OKP_BUILD_SHA` decides.
fn watch_git_head() {
    let Some(head) = git_path("HEAD") else {
        return;
    };
    println!("cargo:rerun-if-changed={}", head.display());
    let Some(branch) = git_output(&["symbolic-ref", "-q", "HEAD"]) else {
        return; // Detached: HEAD itself holds the commit.
    };
    match git_path(&branch) {
        Some(loose) => println!("cargo:rerun-if-changed={}", loose.display()),
        None => {
            // A packed ref: a commit writes a new loose ref next to its siblings.
            if let Some(packed) = git_path("packed-refs") {
                println!("cargo:rerun-if-changed={}", packed.display());
            }
            let parent = Path::new(&branch).parent().and_then(|dir| dir.to_str());
            if let Some(directory) = parent.and_then(git_path) {
                println!("cargo:rerun-if-changed={}", directory.display());
            }
        }
    }
}

/// `0.11.0` for a nearest tag `v0.11.0-beta.1`: the release line, without the prerelease.
fn nearest_release_tag() -> Option<String> {
    let tag = git_output(&["describe", "--tags", "--abbrev=0", "--match", "v[0-9]*"])?;
    release_line(&tag)
}

fn release_line(tag: &str) -> Option<String> {
    let core = tag.strip_prefix('v')?.split(['-', '+']).next()?;
    let parts: Vec<&str> = core.split('.').collect();
    (parts.len() == 3
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())))
    .then(|| {
        parts
            .iter()
            .map(|part| part.parse::<u64>().map(|n| n.to_string()))
            .collect::<Result<Vec<_>, _>>()
            .ok()
            .map(|parts| parts.join("."))
    })
    .flatten()
}

fn git_path(name: &str) -> Option<PathBuf> {
    git_output(&["rev-parse", "--path-format=absolute", "--git-path", name])
        .map(PathBuf::from)
        .filter(|path| path.exists())
}

fn git_output(args: &[&str]) -> Option<String> {
    Command::new("git")
        .args(args)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn compile_chrome_icons() {
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo must provide OUT_DIR"));
    let icons = PathBuf::from("icons");
    let mut names: Vec<String> = fs::read_dir(&icons)
        .expect("the chrome icon directory must exist")
        .map(|entry| entry.expect("reading the chrome icon directory failed"))
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with("-symbolic.svg"))
        .collect();
    names.sort();
    assert!(
        !names.is_empty(),
        "no chrome icons found in {}",
        icons.display()
    );

    // GResource keeps the icon-theme directory convention, because that is what
    // GTK scans underneath a registered resource path.
    let staging = out_dir.join("chrome-icons");
    let scalable = staging.join("icons/scalable/actions");
    fs::create_dir_all(&scalable).expect("staging the chrome icons must succeed");
    for name in &names {
        fs::copy(icons.join(name), scalable.join(name))
            .unwrap_or_else(|error| panic!("copying {name} failed: {error}"));
    }

    let mut manifest = String::from(concat!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
        "<gresources>\n  <gresource prefix=\"/com/befeast/okplayer\">\n"
    ));
    for name in &names {
        manifest.push_str(&format!("    <file>icons/scalable/actions/{name}</file>\n"));
    }
    manifest.push_str("  </gresource>\n</gresources>\n");
    let manifest_path = staging.join("okp-chrome-icons.gresource.xml");
    fs::write(&manifest_path, manifest).expect("writing the icon manifest must succeed");

    let status = Command::new("glib-compile-resources")
        .arg("--sourcedir")
        .arg(&staging)
        .arg("--target")
        .arg(out_dir.join("okp-chrome-icons.gresource"))
        .arg(&manifest_path)
        .status()
        .unwrap_or_else(|error| {
            panic!(
                "running glib-compile-resources failed: {error}. It ships in \
                 libglib2.0-dev-bin on Debian and Ubuntu and in glib2-devel on Fedora."
            )
        });
    assert!(
        status.success(),
        "glib-compile-resources failed for the chrome icons"
    );
    println!("cargo:rerun-if-changed={}", icons.display());
}

fn generate_wayland_protocol(xml: &Path, header: &Path, code: &Path) {
    for (mode, output) in [("client-header", header), ("private-code", code)] {
        let status = Command::new("wayland-scanner")
            .arg(mode)
            .arg(xml)
            .arg(output)
            .status()
            .unwrap_or_else(|error| panic!("running wayland-scanner failed: {error}"));
        assert!(status.success(), "wayland-scanner {mode} failed");
    }
}
