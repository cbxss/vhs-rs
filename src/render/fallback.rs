//! Glyph fallback for characters the terminal font lacks: system fonts (color
//! emoji, CJK, Arabic, ...), then an embedded monochrome emoji font.
//!
//! System fonts are discovered lazily, the first time a glyph is actually
//! missing, and once per process. `VHS_RS_NO_SYSTEM_FONTS=1` turns discovery
//! off so rendering depends only on the embedded fonts and is identical on
//! every machine.
//!
//! Glyphs are outlined one at a time with `ttf-parser` instead of going
//! through fontdue, which would tessellate all of a CJK font's tens of
//! thousands of glyphs up front.

use std::sync::OnceLock;

use ab_glyph_rasterizer::{Point, Rasterizer, point};
use fontdb::{Database, ID, Style};
use ttf_parser::{Face, GlyphId, OutlineBuilder, RasterImageFormat};

use super::font::{CachedGlyph, GlyphMetrics};

/// Noto Emoji, static Regular instance (see assets/fonts/EMOJI-OFL.txt).
const EMOJI: &[u8] = include_bytes!("../../assets/fonts/NotoEmoji-Regular.ttf");

/// Families tried first, in order; every other installed font follows.
const PREFERRED: &[&str] = &[
    "Apple Color Emoji",
    "Noto Color Emoji",
    "Twemoji",
    "Twemoji Mozilla",
    "Noto Sans Mono CJK SC",
    "Noto Sans Mono CJK JP",
    "Noto Sans CJK SC",
    "Noto Sans CJK JP",
    "PingFang SC",
    "Hiragino Sans",
    "Hiragino Sans GB",
    "Apple SD Gothic Neo",
    "Source Han Sans SC",
    "WenQuanYi Zen Hei Mono",
    "WenQuanYi Micro Hei Mono",
    "IPAGothic",
    "DejaVu Sans Mono",
    "Noto Sans Mono",
    "Menlo",
];

/// The box a fallback glyph must fit: one or two terminal cells.
#[derive(Debug, Clone, Copy)]
pub(super) struct GlyphBox {
    /// Pixel width of the cell(s) the character occupies.
    pub(super) width: f32,
    /// Font pixel size.
    pub(super) px: f32,
}

pub(super) struct SystemFonts {
    pub(super) db: Database,
    /// Every face, most suitable fallback first.
    order: Vec<ID>,
}

/// The process-wide system font index (loaded on first use).
pub(super) fn system() -> &'static SystemFonts {
    static FONTS: OnceLock<SystemFonts> = OnceLock::new();
    FONTS.get_or_init(|| {
        let mut db = Database::new();
        if std::env::var_os("VHS_RS_NO_SYSTEM_FONTS").is_none_or(|v| v.is_empty() || v == "0") {
            db.load_system_fonts();
        }
        // A total order (path and index last), so the choice doesn't depend
        // on directory iteration order.
        let mut faces: Vec<_> = db
            .faces()
            .map(|face| {
                let family = face.families.first().map_or("", |f| f.0.as_str());
                let rank = PREFERRED
                    .iter()
                    .position(|p| face.families.iter().any(|f| f.0 == *p))
                    .unwrap_or(PREFERRED.len());
                let path = match &face.source {
                    fontdb::Source::File(p) | fontdb::Source::SharedFile(p, _) => p.clone(),
                    fontdb::Source::Binary(_) => Default::default(),
                };
                (
                    (
                        rank,
                        face.style != Style::Normal,
                        face.weight.0.abs_diff(400),
                        !face.monospaced,
                        family.to_string(),
                        path,
                        face.index,
                    ),
                    face.id,
                )
            })
            .collect();
        faces.sort();
        let order = faces.into_iter().map(|(_, id)| id).collect();
        SystemFonts { db, order }
    })
}

/// Rasterizes `ch` from the first fallback font that can draw it.
pub(super) fn glyph(ch: char, fit: GlyphBox) -> Option<CachedGlyph> {
    let sys = system();
    sys.order
        .iter()
        .find_map(|&id| {
            sys.db
                .with_face_data(id, |data, index| {
                    draw(&Face::parse(data, index).ok()?, ch, fit)
                })
                .flatten()
        })
        .or_else(|| embedded_emoji(ch, fit))
}

pub(super) fn embedded_emoji(ch: char, fit: GlyphBox) -> Option<CachedGlyph> {
    draw(&Face::parse(EMOJI, 0).ok()?, ch, fit)
}

/// `None` when the face lacks the character or only has it in a format we
/// can't draw (COLR/SVG layers), so the caller moves on to the next font.
fn draw(face: &Face<'_>, ch: char, fit: GlyphBox) -> Option<CachedGlyph> {
    let id = face.glyph_index(ch)?;
    bitmap_glyph(face, id, fit).or_else(|| outline_glyph(face, id, fit))
}

/// Embedded PNG strikes (Noto Color Emoji's CBDT, Apple Color Emoji's sbix),
/// scaled to a square centered in the cell box.
fn bitmap_glyph(face: &Face<'_>, id: GlyphId, fit: GlyphBox) -> Option<CachedGlyph> {
    let image = face.glyph_raster_image(id, fit.px.ceil().min(f32::from(u16::MAX)) as u16)?;
    if image.format != RasterImageFormat::PNG {
        return None;
    }
    let (sw, sh, src) = decode_png(image.data)?;
    let side = fit.width.min(fit.px);
    let scale = side / sw.max(sh) as f32;
    let width = ((sw as f32 * scale).round() as usize).max(1);
    let height = ((sh as f32 * scale).round() as usize).max(1);
    let rgba = resize(&src, (sw, sh), (width, height));
    Some(CachedGlyph {
        metrics: GlyphMetrics {
            xmin: ((fit.width - width as f32) / 2.0).round() as i32,
            // The terminal font's ascent..descent midpoint sits 0.36em above
            // the baseline; center on it.
            ymin: (0.36 * fit.px - height as f32 / 2.0).round() as i32,
            width,
            height,
        },
        bitmap: rgba.as_chunks::<4>().0.iter().map(|p| p[3]).collect(),
        color: Some(rgba),
    })
}

fn decode_png(data: &[u8]) -> Option<(usize, usize, Vec<u8>)> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(data));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let buf = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf.to_vec(),
        png::ColorType::Rgb => buf
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        png::ColorType::GrayscaleAlpha => buf
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[0], p[0], p[1]])
            .collect(),
        png::ColorType::Grayscale => buf.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::Indexed => return None, // expanded by the decoder
    };
    Some((info.width as usize, info.height as usize, rgba))
}

/// Area-averaging resize, alpha-weighted so transparent pixels don't darken
/// the edges.
fn resize(src: &[u8], (sw, sh): (usize, usize), (dw, dh): (usize, usize)) -> Vec<u8> {
    let span = |i: usize, s: usize, d: usize| {
        let lo = i as f32 * s as f32 / d as f32;
        let hi = (i + 1) as f32 * s as f32 / d as f32;
        (lo.floor() as usize..(hi.ceil() as usize).min(s))
            .map(move |p| (p, hi.min((p + 1) as f32) - lo.max(p as f32)))
    };
    let mut out = Vec::with_capacity(dw * dh * 4);
    for y in 0..dh {
        for x in 0..dw {
            let (mut rgb, mut alpha, mut area) = ([0f32; 3], 0f32, 0f32);
            for (sy, wy) in span(y, sh, dh) {
                for (sx, wx) in span(x, sw, dw) {
                    let p = &src[(sy * sw + sx) * 4..][..4];
                    let a = wx * wy * f32::from(p[3]);
                    for (sum, &c) in rgb.iter_mut().zip(p) {
                        *sum += a * f32::from(c);
                    }
                    alpha += a;
                    area += wx * wy;
                }
            }
            out.extend(rgb.map(|c| {
                if alpha > 0.0 {
                    (c / alpha).round() as u8
                } else {
                    0
                }
            }));
            out.push((alpha / area).round() as u8);
        }
    }
    out
}

fn outline_glyph(face: &Face<'_>, id: GlyphId, fit: GlyphBox) -> Option<CachedGlyph> {
    let mut path = Path::default();
    let bbox = face.outline_glyph(id, &mut path)?;
    let mut scale = fit.px / f32::from(face.units_per_em());
    let mut advance = f32::from(face.glyph_hor_advance(id)?) * scale;
    // Shrink glyphs that are too wide for the grid rather than letting them
    // run into the next cell.
    if advance > fit.width {
        scale *= fit.width / advance;
        advance = fit.width;
    }
    let left = (fit.width - advance) / 2.0;
    let x0 = (left + f32::from(bbox.x_min) * scale).floor();
    let x1 = (left + f32::from(bbox.x_max) * scale).ceil();
    let y0 = (f32::from(bbox.y_min) * scale).floor();
    let y1 = (f32::from(bbox.y_max) * scale).ceil();
    let (width, height) = ((x1 - x0) as usize, (y1 - y0) as usize);
    if width == 0 || height == 0 {
        return None;
    }
    let mut raster = Rasterizer::new(width, height);
    path.draw(&mut raster, |p| {
        point(left + p.x * scale - x0, y1 - p.y * scale)
    });
    let mut bitmap = vec![0; width * height];
    raster.for_each_pixel(|i, cov| bitmap[i] = (cov.clamp(0.0, 1.0) * 255.0).round() as u8);
    Some(CachedGlyph {
        metrics: GlyphMetrics {
            xmin: x0 as i32,
            ymin: y0 as i32,
            width,
            height,
        },
        bitmap,
        color: None,
    })
}

enum Segment {
    Line(Point, Point),
    Quad(Point, Point, Point),
    Cubic(Point, Point, Point, Point),
}

/// Collects an outline in font units; the scale is only known afterwards.
#[derive(Default)]
struct Path {
    segments: Vec<Segment>,
    start: Point,
    last: Point,
}

impl Path {
    fn draw(&self, raster: &mut Rasterizer, map: impl Fn(Point) -> Point) {
        for segment in &self.segments {
            match *segment {
                Segment::Line(a, b) => raster.draw_line(map(a), map(b)),
                Segment::Quad(a, b, c) => raster.draw_quad(map(a), map(b), map(c)),
                Segment::Cubic(a, b, c, d) => raster.draw_cubic(map(a), map(b), map(c), map(d)),
            }
        }
    }
}

impl OutlineBuilder for Path {
    fn move_to(&mut self, x: f32, y: f32) {
        self.start = point(x, y);
        self.last = self.start;
    }
    fn line_to(&mut self, x: f32, y: f32) {
        let p = point(x, y);
        self.segments.push(Segment::Line(self.last, p));
        self.last = p;
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let p = point(x, y);
        self.segments
            .push(Segment::Quad(self.last, point(x1, y1), p));
        self.last = p;
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let p = point(x, y);
        self.segments
            .push(Segment::Cubic(self.last, point(x1, y1), point(x2, y2), p));
        self.last = p;
    }
    fn close(&mut self) {
        self.segments.push(Segment::Line(self.last, self.start));
        self.last = self.start;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDE: GlyphBox = GlyphBox {
        width: 28.0,
        px: 22.0,
    };

    #[test]
    fn embedded_emoji_draws_inside_the_cell_box() {
        for ch in ['🚀', '😀', '✅', '🎉'] {
            let g = embedded_emoji(ch, WIDE).unwrap_or_else(|| panic!("{ch} missing"));
            assert!(g.bitmap.iter().any(|&c| c > 128), "{ch} has no ink");
            assert_eq!(g.bitmap.len(), g.metrics.width * g.metrics.height);
            assert!(g.metrics.xmin >= -1, "{ch}: {:?}", g.metrics);
            assert!(g.metrics.xmin + g.metrics.width as i32 <= 29, "{ch}");
        }
        assert!(embedded_emoji('漢', WIDE).is_none());
    }

    #[test]
    fn resize_averages_area_and_ignores_transparent_color() {
        // Opaque red next to transparent green: red at half alpha, no green.
        let src = [255, 0, 0, 255, 0, 255, 0, 0];
        assert_eq!(resize(&src, (2, 1), (1, 1)), [255, 0, 0, 128]);
        // Upscaling repeats pixels.
        assert_eq!(
            resize(&[9, 8, 7, 255], (1, 1), (2, 2)),
            [9, 8, 7, 255].repeat(4)
        );
    }
}
