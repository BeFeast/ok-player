use super::*;
use okp_core::branding::full_mark_for_icon_size;
#[cfg(test)]
use okp_core::branding::{CANONICAL_FULL_MARK, FullMarkGeometry};

#[cfg(test)]
const MODERN_VIEWBOX_WIDTH: f64 = 124.0;
#[cfg(test)]
const MODERN_VIEWBOX_HEIGHT: f64 = 96.0;
const MODERN_FRAME_TICKS: [(f64, f64, f64, f64); 5] = [
    (14.0, 43.5, 5.5, 9.0),
    (22.0, 41.0, 5.5, 14.0),
    (31.0, 38.0, 5.5, 20.0),
    (40.5, 34.0, 5.5, 28.0),
    (51.0, 30.0, 5.5, 36.0),
];
const MODERN_TILE_TICK_OPACITY: [f64; 5] = [0.10, 0.18, 0.30, 0.44, 0.62];
#[cfg(test)]
const MODERN_MARK_TICK_OPACITY: [f64; 5] = [0.20, 0.30, 0.44, 0.60, 0.78];

pub(crate) fn launcher_brand_tile(size: i32, css_class: &str) -> gtk::Box {
    let texture = launcher_brand_texture(size);
    let picture = gtk::Picture::for_paintable(&texture);
    picture.set_size_request(size, size);
    picture.set_can_shrink(false);
    picture.set_can_target(false);

    let tile = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    tile.add_css_class("okp-brand-tile");
    tile.add_css_class(css_class);
    tile.set_size_request(size, size);
    tile.set_halign(gtk::Align::Center);
    tile.set_valign(gtk::Align::Center);
    tile.set_can_target(false);
    tile.append(&picture);
    tile
}

fn launcher_brand_texture(size: i32) -> gdk::MemoryTexture {
    let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, size, size)
        .expect("brand tile surface should be allocated");
    let cr = cairo::Context::new(&surface).expect("brand tile context should be created");
    draw_launcher_brand_tile(&cr, size, size, size.max(0) as u32);
    surface.flush();
    drop(cr);

    let stride = surface.stride() as usize;
    let bytes = {
        let data = surface
            .data()
            .expect("brand tile pixels should be readable");
        glib::Bytes::from_owned(data.to_vec())
    };
    gdk::MemoryTexture::new(size, size, launcher_texture_format(), &bytes, stride)
}

const fn launcher_texture_format() -> gdk::MemoryFormat {
    if cfg!(target_endian = "little") {
        gdk::MemoryFormat::B8g8r8a8Premultiplied
    } else {
        gdk::MemoryFormat::A8r8g8b8Premultiplied
    }
}

fn draw_launcher_brand_tile(cr: &cairo::Context, width: i32, height: i32, icon_size: u32) {
    let _ = full_mark_for_icon_size(icon_size);
    let width = f64::from(width);
    let height = f64::from(height);
    let unit = f64::min(width, height) / 128.0;
    let radius = (f64::from(icon_size) * 33.0 / 128.0).max(2.0);

    let _ = cr.save();
    rounded_rect(cr, 0.0, 0.0, width, height, radius);
    cr.set_source_rgb(242.0 / 255.0, 246.0 / 255.0, 252.0 / 255.0);
    let _ = cr.fill();

    let border_inset = (1.0 * unit).max(0.5);
    rounded_rect(
        cr,
        border_inset,
        border_inset,
        (width - 2.0 * border_inset).max(1.0),
        (height - 2.0 * border_inset).max(1.0),
        (radius - border_inset).max(1.0),
    );
    cr.set_source_rgb(205.0 / 255.0, 217.0 / 255.0, 234.0 / 255.0);
    cr.set_line_width((2.0 * unit).max(0.85));
    let _ = cr.stroke();

    cr.translate(8.0 * unit, 20.645161 * unit);
    cr.scale(0.903226 * unit, 0.903226 * unit);

    cr.set_line_cap(cairo::LineCap::Round);
    for ((x, y, tick_width, tick_height), opacity) in
        MODERN_FRAME_TICKS.into_iter().zip(MODERN_TILE_TICK_OPACITY)
    {
        cr.set_source_rgba(37.0 / 255.0, 99.0 / 255.0, 235.0 / 255.0, opacity);
        cr.set_line_width(tick_width);
        let center_x = x + tick_width / 2.0;
        cr.move_to(center_x, y + tick_width / 2.0);
        cr.line_to(center_x, y + tick_height - tick_width / 2.0);
        let _ = cr.stroke();
    }

    cr.set_line_join(cairo::LineJoin::Round);
    cr.move_to(64.0, 28.0);
    cr.line_to(108.0, 54.0);
    cr.line_to(64.0, 80.0);
    cr.close_path();
    cr.set_source_rgba(37.0 / 255.0, 99.0 / 255.0, 235.0 / 255.0, 0.09);
    cr.set_line_width(12.0);
    let _ = cr.stroke();

    cr.move_to(64.0, 22.0);
    cr.line_to(108.0, 48.0);
    cr.line_to(64.0, 74.0);
    cr.close_path();
    let gradient = cairo::LinearGradient::new(64.0, 22.0, 108.0, 74.0);
    gradient.add_color_stop_rgb(0.0, 37.0 / 255.0, 99.0 / 255.0, 235.0 / 255.0);
    gradient.add_color_stop_rgb(1.0, 23.0 / 255.0, 61.0 / 255.0, 146.0 / 255.0);
    let _ = cr.set_source(&gradient);
    cr.set_line_width(6.0);
    let _ = cr.fill_preserve();
    let _ = cr.stroke();
    let _ = cr.restore();
}

#[cfg(test)]
pub(crate) fn canonical_brand_mark(width: i32, height: i32, css_class: &str) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.add_css_class(css_class);
    area.set_content_width(width);
    area.set_content_height(height);
    area.set_size_request(width, height);
    area.set_can_target(false);
    area.set_draw_func(move |area, cr, actual_width, actual_height| {
        let color = area.color();
        draw_full_mark(
            cr,
            actual_width,
            actual_height,
            f64::from(actual_width),
            f64::from(actual_height),
            CANONICAL_FULL_MARK,
            (
                f64::from(color.red()),
                f64::from(color.green()),
                f64::from(color.blue()),
                f64::from(color.alpha()),
            ),
        );
    });
    area
}

#[cfg(test)]
fn draw_full_mark(
    cr: &cairo::Context,
    area_width: i32,
    area_height: i32,
    viewport_width: f64,
    viewport_height: f64,
    _geometry: FullMarkGeometry,
    color: (f64, f64, f64, f64),
) {
    let scale = f64::min(
        viewport_width / MODERN_VIEWBOX_WIDTH,
        viewport_height / MODERN_VIEWBOX_HEIGHT,
    );
    let rendered_width = MODERN_VIEWBOX_WIDTH * scale;
    let rendered_height = MODERN_VIEWBOX_HEIGHT * scale;
    let x = (f64::from(area_width) - rendered_width) / 2.0;
    let y = (f64::from(area_height) - rendered_height) / 2.0;

    let _ = cr.save();
    cr.translate(x, y);
    cr.scale(scale, scale);
    cr.set_line_cap(cairo::LineCap::Round);
    for ((tick_x, tick_y, tick_width, tick_height), opacity) in
        MODERN_FRAME_TICKS.into_iter().zip(MODERN_MARK_TICK_OPACITY)
    {
        cr.set_source_rgba(color.0, color.1, color.2, opacity * color.3);
        cr.set_line_width(tick_width);
        let center_x = tick_x + tick_width / 2.0;
        cr.move_to(center_x, tick_y + tick_width / 2.0);
        cr.line_to(center_x, tick_y + tick_height - tick_width / 2.0);
        let _ = cr.stroke();
    }

    cr.move_to(64.0, 22.0);
    cr.line_to(108.0, 48.0);
    cr.line_to(64.0, 74.0);
    cr.close_path();
    cr.set_source_rgba(color.0, color.1, color.2, color.3);
    cr.set_line_width(6.0);
    cr.set_line_join(cairo::LineJoin::Round);
    let _ = cr.fill_preserve();
    let _ = cr.stroke();
    let _ = cr.restore();
}

fn rounded_rect(cr: &cairo::Context, x: f64, y: f64, width: f64, height: f64, radius: f64) {
    let right = x + width;
    let bottom = y + height;
    cr.new_sub_path();
    cr.arc(
        right - radius,
        y + radius,
        radius,
        -std::f64::consts::FRAC_PI_2,
        0.0,
    );
    cr.arc(
        right - radius,
        bottom - radius,
        radius,
        0.0,
        std::f64::consts::FRAC_PI_2,
    );
    cr.arc(
        x + radius,
        bottom - radius,
        radius,
        std::f64::consts::FRAC_PI_2,
        std::f64::consts::PI,
    );
    cr.arc(
        x + radius,
        y + radius,
        radius,
        std::f64::consts::PI,
        std::f64::consts::PI * 1.5,
    );
    cr.close_path();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launcher_tile_paints_the_white_mark_with_its_own_gradient() {
        let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 48, 48)
            .expect("test image surface should be created");
        let cr = cairo::Context::new(&surface).expect("test Cairo context should be created");

        draw_launcher_brand_tile(&cr, 48, 48, 48);
        surface.flush();
        drop(cr);

        let stride = surface.stride() as usize;
        let data = surface
            .data()
            .expect("rendered launcher tile pixels should be readable");
        let mut white_pixels = 0;
        let mut blue_mark_pixels = 0;
        let mut teal_pixels = 0;
        for y in 0..48usize {
            let row = &data[y * stride..y * stride + 48 * 4];
            for pixel in row.as_chunks::<4>().0 {
                let (b, g, r, a) = if cfg!(target_endian = "little") {
                    (pixel[0], pixel[1], pixel[2], pixel[3])
                } else {
                    (pixel[3], pixel[2], pixel[1], pixel[0])
                };
                if r >= 230 && g >= 230 && b >= 230 {
                    white_pixels += 1;
                }
                if a >= 200 && b > r.saturating_add(40) && b >= g {
                    blue_mark_pixels += 1;
                }
                if g > r.saturating_add(80) && g > b {
                    teal_pixels += 1;
                }
            }
        }

        assert!(
            white_pixels >= 150,
            "launcher tile should render its light squircle surface, found {white_pixels} pixels"
        );
        assert!(
            blue_mark_pixels >= 100,
            "launcher tile should paint the blue play mark, found {blue_mark_pixels} pixels"
        );
        assert_eq!(teal_pixels, 0, "retired teal pixels must not appear");
    }

    #[test]
    fn launcher_tile_texture_uses_the_cairo_native_pixel_layout() {
        assert_eq!(
            if cfg!(target_endian = "little") {
                gdk::MemoryFormat::B8g8r8a8Premultiplied
            } else {
                gdk::MemoryFormat::A8r8g8b8Premultiplied
            },
            launcher_texture_format()
        );
    }
}
