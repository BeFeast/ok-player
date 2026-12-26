use super::*;
use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
use okp_test_fixtures::unique_temp_dir;

fn image(format: ImageFormat, width: u32) -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    DynamicImage::ImageRgb8(RgbImage::from_pixel(width, 8, Rgb([19, 55, 181])))
        .write_to(&mut bytes, format)
        .unwrap();
    bytes.into_inner()
}

fn lookup(path: &Path) -> LocalPoster<'_> {
    LocalPoster::discover(path.to_str().unwrap()).unwrap()
}

#[test]
fn network_mount_aliases_are_excluded_at_a_component_boundary() {
    let volume = Path::new("/Volumes/Shared");
    assert!(on_mount(Path::new("/volumes/shared/Album"), volume));
    assert!(on_mount(volume, volume));
    assert!(!on_mount(Path::new("/Volumes/Shared2/Album"), volume));
    assert!(!on_mount(Path::new("/Volumes"), volume));
}

thread_local! {
    /// How often this thread has asked a disk for a folder.
    pub(super) static LOOKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[test]
fn a_caller_that_cannot_wait_asks_nothing_of_a_network_volume() {
    let root = unique_temp_dir("local-art-hover");
    let film = root.path().join("Film.mkv");
    fs::write(&film, b"film").unwrap();
    let film = film.to_str().unwrap();
    let before = LOOKS.get();
    assert!(LocalPoster::discover_local_on(film, |_| true).is_none());
    assert_eq!(LOOKS.get(), before);
    assert!(LocalPoster::discover_local_on(film, |_| false).is_some());
    assert_eq!(LOOKS.get(), before + 1);
}

#[cfg(unix)]
#[test]
fn a_network_volume_mounted_again_keeps_the_keys_of_its_films() {
    let root = unique_temp_dir("local-art-remount");
    let film = root.path().join("Film.mkv");
    fs::write(&film, b"film").unwrap();
    fs::write(root.path().join("Film-poster.jpg"), b"art").unwrap();
    let film = film.to_str().unwrap();
    for network in [true, false] {
        let first = LocalPoster::discover_on(film, |_| network).unwrap();
        let mut again = LocalPoster::discover_on(film, |_| network).unwrap();
        again.media.identity.0 += 1;
        again.sidecars[0].1.identity.0 += 1;
        assert_eq!(first.key() == again.key(), network, "network {network}");
        assert!(again.open_video().is_none(), "another file by its number");
        again.sidecars[0].1.identity.2 += 1;
        assert_ne!(first.key(), again.key(), "another poster");
        let mut film = LocalPoster::discover_on(film, |_| network).unwrap();
        film.media.identity.1 += 1;
        assert_ne!(first.key(), film.key(), "another film");
    }
}

#[test]
fn a_film_on_a_network_volume_has_a_poster_and_music_there_has_none() {
    let root = unique_temp_dir("local-art-network");
    let (film, song) = (root.path().join("Film.mkv"), root.path().join("Song.mp3"));
    fs::write(&film, b"film").unwrap();
    fs::write(&song, b"song").unwrap();
    let (film, song) = (film.to_str().unwrap(), song.to_str().unwrap());
    let network = LocalPoster::discover_on(film, |_| true).expect("a film is looked at");
    assert!(network.is_on_network());
    assert!(!lookup(Path::new(film)).is_on_network());
    assert_eq!(network.key(), lookup(Path::new(film)).key());
    assert!(LocalPoster::discover_on(song, |_| true).is_none());
    assert!(LocalPoster::discover_on(song, |_| false).is_some());
}

#[test]
fn remote_unrelated_hidden_and_traversing_paths_are_ineligible() {
    let root = unique_temp_dir("local-art");
    for path in [
        "relative.mp3",
        "https://example.org/song.mp3",
        "smb://nas/movie.mkv",
        r"\\nas\share\a.mp4",
    ] {
        assert!(LocalPoster::discover(path).is_none());
    }
    for name in ["document.pdf", "hidden.jpg", ".secret.mp3", "._movie.mkv"] {
        let file = root.path().join(name);
        fs::write(&file, b"not media").unwrap();
        assert!(LocalPoster::discover(file.to_str().unwrap()).is_none());
    }
    let media = root.path().join("song.mp3");
    fs::write(&media, b"audio").unwrap();
    let path = media.to_str().unwrap();
    assert!(LocalPoster::discover(&format!("/{path}")).is_none());
    fs::create_dir(root.path().join("child")).unwrap();
    let alias = root.path().join("child/../song.mp3");
    assert!(LocalPoster::discover(alias.to_str().unwrap()).is_none());
}

#[test]
fn a_folder_poster_belongs_to_its_film_only() {
    let root = unique_temp_dir("local-art");
    let dir = root.path().join("Concert");
    fs::create_dir(&dir).unwrap();
    let film = dir.join("Concert.mkv");
    let clip = dir.join("Clip.mov");
    fs::write(&film, b"movie").unwrap();
    fs::write(&clip, b"clip").unwrap();
    let key = lookup(&clip).key();
    let valid = image(ImageFormat::WebP, 8);
    fs::write(dir.join("poster.webp"), &valid).unwrap();
    fs::write(dir.join("Clip.png"), image(ImageFormat::Png, 8)).unwrap();
    let art = lookup(&film).artwork().unwrap();
    let center = (POSTER_HEIGHT / 2 * POSTER_WIDTH + POSTER_WIDTH / 2) * 4;
    assert_eq!(&art[center..center + 3], &[181, 55, 19]);
    assert_eq!(lookup(&clip).key(), key);
    assert!(lookup(&clip).artwork().is_none());
    fs::write(dir.join("Clip.poster.webp"), valid).unwrap();
    assert_eq!(lookup(&clip).artwork().unwrap(), art);
}

#[test]
fn byte_and_dimension_limits_apply_before_rendering() {
    let root = unique_temp_dir("local-art");
    let song = root.path().join("song.ogg");
    fs::write(&song, b"song").unwrap();
    let empty = lookup(&song).key();
    let cover = root.path().join("folder.png");
    fs::write(&cover, image(ImageFormat::Png, 8)).unwrap();
    File::options()
        .write(true)
        .open(&cover)
        .unwrap()
        .set_len(MAX_THUMBNAIL_BYTES + 1)
        .unwrap();
    assert_eq!(lookup(&song).key(), empty);
    assert!(lookup(&song).artwork().is_none());
    fs::write(&cover, image(ImageFormat::Png, MAX_SIDE + 1)).unwrap();
    assert!(lookup(&song).artwork().is_none());
    fs::write(&cover, image(ImageFormat::Png, MAX_SIDE)).unwrap();
    assert!(lookup(&song).artwork().is_some());
}

#[cfg(unix)]
#[test]
fn links_and_replaced_siblings_cannot_redirect_a_lookup() {
    use std::os::unix::fs::symlink;
    let root = unique_temp_dir("local-art");
    let album = root.path().join("album");
    fs::create_dir(&album).unwrap();
    let song = album.join("song.flac");
    fs::write(&song, b"song").unwrap();
    let key = lookup(&song).key();
    let outside = root.path().join("cover.png");
    let cover = album.join("cover.png");
    fs::write(&outside, image(ImageFormat::Png, 8)).unwrap();
    symlink(&outside, &cover).unwrap();
    symlink(&song, album.join("alias.flac")).unwrap();
    symlink(&album, root.path().join("link")).unwrap();
    for path in [album.join("alias.flac"), root.path().join("link/song.flac")] {
        assert!(LocalPoster::discover(path.to_str().unwrap()).is_none());
    }
    assert_eq!(lookup(&song).key(), key);
    assert!(lookup(&song).artwork().is_none());
    fs::remove_file(&cover).unwrap();
    fs::copy(&outside, &cover).unwrap();
    let selected = lookup(&song);
    assert!(selected.artwork().is_some());
    let time = cover.metadata().unwrap().modified().unwrap();
    File::options()
        .write(true)
        .open(&outside)
        .unwrap()
        .set_modified(time)
        .unwrap();
    fs::rename(&outside, &cover).unwrap();
    assert_ne!(selected.key(), lookup(&song).key());
    assert!(selected.artwork().is_none());
    let fresh = lookup(&song);
    fs::rename(&cover, &outside).unwrap();
    symlink(&outside, &cover).unwrap();
    assert!(fresh.artwork().is_none());
}

#[test]
fn malformed_tags_and_linked_pictures_never_become_cover_data() {
    let root = unique_temp_dir("local-art");
    let file = root.path().join("song.mp3");
    let picture = image(ImageFormat::Png, 8);
    let apic = |mime: &[u8]| {
        let data = [&[0u8], mime, &[0, 3, 0], &picture].concat();
        let size = (data.len() as u32).to_be_bytes();
        let frame = [b"APIC".as_slice(), &size, &[0, 0], &data].concat();
        let n = frame.len();
        [
            b"ID3\x03\0\0\0\0".as_slice(),
            &[(n >> 7) as u8, (n & 127) as u8],
            &frame,
        ]
        .concat()
    };
    for mut data in [
        b"ID3\x04\0\0\x7f\x7f\x7f\x7f".to_vec(),
        b"fLaC\x86\xff\xff\xff".to_vec(),
        b"\0\0\0\x08ftyp\0\0\0\x01moov".to_vec(),
        apic(b"-->"),
    ] {
        data.extend(&picture);
        fs::write(&file, data).unwrap();
        assert!(lookup(&file).artwork().is_none());
    }
    fs::write(&file, apic(b"image/png")).unwrap();
    assert_eq!(lookup(&file).artwork().unwrap(), decode(&picture).unwrap());
    assert_eq!(
        embedded_picture_bytes(&file).as_deref(),
        Some(picture.as_slice())
    );
}

#[test]
fn cached_artwork_is_a_jpeg_poster_and_never_touches_the_media_folder() {
    let root = unique_temp_dir("local-art");
    let film = root.path().join("Film.mkv");
    fs::write(&film, b"movie").unwrap();
    // A video without its own sidecar has nothing to reuse: sample frames.
    assert!(!lookup(&film).may_have_artwork());
    assert!(lookup(&film).artwork_jpeg().is_none());
    // Audio may always hold an embedded picture.
    let song = root.path().join("song.opus");
    fs::write(&song, b"song").unwrap();
    assert!(lookup(&song).may_have_artwork() && lookup(&song).is_audio());

    fs::write(
        root.path().join("Film-poster.png"),
        image(ImageFormat::Png, 8),
    )
    .unwrap();
    let before: Vec<_> = fs::read_dir(root.path())
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    let poster = lookup(&film);
    assert!(poster.may_have_artwork() && !poster.is_audio());
    let jpeg = poster.artwork_jpeg().unwrap();
    assert_eq!(image::guess_format(&jpeg).unwrap(), ImageFormat::Jpeg);
    let decoded = image::load_from_memory(&jpeg).unwrap().to_rgb8();
    assert_eq!(
        (decoded.width(), decoded.height()),
        (POSTER_WIDTH as u32, POSTER_HEIGHT as u32)
    );
    let center = decoded
        .get_pixel(POSTER_WIDTH as u32 / 2, POSTER_HEIGHT as u32 / 2)
        .0;
    for (actual, expected) in center.iter().zip([19u8, 55, 181]) {
        assert!(actual.abs_diff(expected) <= 6, "{center:?}");
    }
    let after: Vec<_> = fs::read_dir(root.path())
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(before, after, "no file appears next to the media");
}

#[test]
fn a_square_cover_fitted_into_a_poster_is_found_without_its_bars() {
    let cover = {
        let mut bytes = Cursor::new(Vec::new());
        DynamicImage::ImageRgb8(RgbImage::from_pixel(600, 600, Rgb([200, 120, 40])))
            .write_to(&mut bytes, ImageFormat::Png)
            .unwrap();
        bytes.into_inner()
    };
    let poster = decode(&cover).unwrap();
    // 600 x 600 fitted into 384 x 216: a 216 pixel square in the middle.
    assert_eq!(
        fitted_art_bounds(&poster, POSTER_WIDTH, POSTER_HEIGHT),
        Some((84, 0, 216, 216))
    );
    // A frame that fills the poster comes back whole.
    let full = vec![9u8; POSTER_WIDTH * POSTER_HEIGHT * 4];
    assert_eq!(
        fitted_art_bounds(&full, POSTER_WIDTH, POSTER_HEIGHT),
        Some((0, 0, POSTER_WIDTH, POSTER_HEIGHT))
    );
    // An empty frame, or a buffer too short for its size, has no artwork in it.
    let black = vec![0u8; POSTER_WIDTH * POSTER_HEIGHT * 4];
    assert_eq!(fitted_art_bounds(&black, POSTER_WIDTH, POSTER_HEIGHT), None);
    assert_eq!(
        fitted_art_bounds(&full[..16], POSTER_WIDTH, POSTER_HEIGHT),
        None
    );
}
