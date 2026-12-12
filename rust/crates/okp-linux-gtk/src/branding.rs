use super::*;

// The same full-bleed, 2x tile ships inside the macOS bundle. Embed the
// artwork so the first launch works before desktop integration is installed.
const PLAYER_TILE: &[u8] = include_bytes!("../../../../macos/Resources/WelcomeIcon.png");

pub(crate) fn launcher_brand_tile(size: i32, css_class: &str) -> gtk::Image {
    let texture = gdk::Texture::from_bytes(&glib::Bytes::from_static(PLAYER_TILE))
        .expect("bundled OK Player icon must decode");
    let image = gtk::Image::from_paintable(Some(&texture));
    image.add_css_class(css_class);
    image.set_pixel_size(size);
    image.set_halign(gtk::Align::Center);
    image.set_valign(gtk::Align::Center);
    image.set_can_target(false);
    image
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launcher_tile_has_transparent_corners_and_blue_play_on_a_light_ground() {
        let icon = gtk::gdk_pixbuf::Pixbuf::from_read(std::io::Cursor::new(PLAYER_TILE)).unwrap();
        assert_eq!((icon.width(), icon.height()), (96, 96));
        assert!(icon.has_alpha());
        let pixels = icon.read_pixel_bytes();
        let pixel = |x: usize, y: usize| {
            let start = y * icon.rowstride() as usize + x * 4;
            &pixels[start..start + 4]
        };
        assert_eq!(pixel(0, 0)[3], 0);
        let ground = pixel(48, 12);
        assert!(ground.iter().all(|c| *c >= 230));
        let play = pixel(56, 48);
        assert!(play[0] < 70 && play[2] > 130 && play[3] == 255);
    }
}
