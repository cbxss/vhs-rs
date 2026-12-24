//! The terminal font (embedded JetBrains Mono, or an installed family from
//! `Set FontFamily`), cell metrics, and a rasterized glyph cache.
//!
//! Characters the main font lacks fall back to a single symbols-only Nerd
//! Font (powerline/devicons/codicons/etc., regular weight — icons have no
//! bold/italic), which keeps the embedded payload small compared to shipping
//! four fully patched Nerd Font variants. Emoji, CJK and other scripts then
//! come from [`super::fallback`].

use std::cell::OnceCell;
use std::collections::HashMap;

use fontdue::{Font, FontSettings};
use unicode_width::UnicodeWidthChar;

use super::fallback::{self, GlyphBox};

const REGULAR: &[u8] = include_bytes!("../../assets/fonts/JetBrainsMono-Regular.ttf");
const BOLD: &[u8] = include_bytes!("../../assets/fonts/JetBrainsMono-Bold.ttf");
const ITALIC: &[u8] = include_bytes!("../../assets/fonts/JetBrainsMono-Italic.ttf");
const BOLD_ITALIC: &[u8] = include_bytes!("../../assets/fonts/JetBrainsMono-BoldItalic.ttf");
/// Symbols Nerd Font Mono: single-cell icon glyphs, one weight for all four
/// styles (see assets/fonts/SYMBOLS-LICENSE.txt).
const SYMBOLS: &[u8] = include_bytes!("../../assets/fonts/SymbolsNerdFontMono-Regular.ttf");

/// Glyph used when the font has no coverage for a character.
const REPLACEMENT: char = '\u{25A1}'; // WHITE SQUARE

/// Bitmap placement relative to the cell's left edge and the baseline
/// (`ymin` is the bottom edge, positive up).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlyphMetrics {
    pub xmin: i32,
    pub ymin: i32,
    pub width: usize,
    pub height: usize,
}

/// A rasterized glyph: placement metrics plus an 8-bit coverage map.
#[derive(Debug)]
pub struct CachedGlyph {
    pub metrics: GlyphMetrics,
    pub bitmap: Vec<u8>,
    /// Color glyphs (emoji) carry their own RGBA pixels, drawn as is instead
    /// of in the cell's foreground color.
    pub color: Option<Vec<u8>>,
}

/// Grid layout metrics for a font size + line height + letter spacing.
///
/// All vertical positions are relative to the top of a cell; `cell_w`/`cell_h`
/// are rounded to whole pixels so cells land on device-pixel boundaries.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Metrics {
    pub cell_w: f32,
    pub cell_h: f32,
    /// Baseline y-offset from the top of the cell.
    pub baseline: f32,
    pub underline_y: f32,
    pub strikeout_y: f32,
    /// Underline/strikethrough thickness in whole pixels (at least 1).
    pub line_thickness: f32,
    /// The pixel size the fonts are rasterized at.
    pub px: f32,
}

/// Regular, bold, italic and bold-italic of one family. Only the regular
/// variant is parsed eagerly (metrics need it); the others parse on first use.
struct Family {
    regular: Font,
    bold: OnceCell<Font>,
    italic: OnceCell<Font>,
    bold_italic: OnceCell<Font>,
    /// Installed family name; `None` for the embedded JetBrains Mono.
    name: Option<String>,
}

impl Family {
    fn embedded() -> Self {
        Self::with_regular(load(REGULAR), None)
    }

    /// An installed family, if the system has it and it can be parsed.
    fn installed(name: &str) -> Option<Self> {
        let regular = load_installed(name, false, false)?;
        // Metrics need both; a font without them can't drive the grid.
        regular.horizontal_line_metrics(16.0)?;
        (regular.metrics('0', 16.0).advance_width >= 1.0)
            .then(|| Self::with_regular(regular, Some(name.to_string())))
    }

    fn with_regular(regular: Font, name: Option<String>) -> Self {
        Self {
            regular,
            bold: OnceCell::new(),
            italic: OnceCell::new(),
            bold_italic: OnceCell::new(),
            name,
        }
    }

    fn pick(&self, bold: bool, italic: bool) -> &Font {
        let (cell, bytes) = match (bold, italic) {
            (false, false) => return &self.regular,
            (true, false) => (&self.bold, BOLD),
            (false, true) => (&self.italic, ITALIC),
            (true, true) => (&self.bold_italic, BOLD_ITALIC),
        };
        cell.get_or_init(|| match &self.name {
            None => load(bytes),
            Some(name) => {
                load_installed(name, bold, italic).unwrap_or_else(|| self.regular.clone())
            }
        })
    }
}

/// The terminal font, its fallbacks, and a glyph cache, all at one fixed
/// pixel size. Fonts parse lazily, so runs that never rasterize styled text
/// (or never rasterize at all) skip the cost.
pub struct FontSet {
    main: Family,
    /// Set when `main` is an installed family: covers what it lacks.
    embedded: OnceCell<Family>,
    symbols: OnceCell<Font>,
    /// Requested families when none of them is installed.
    missing_family: Option<String>,
    px: f32,
    cache: HashMap<(char, bool, bool), CachedGlyph>,
    /// Running max of `ymin + height` over every cached glyph: how far above
    /// the baseline any glyph ever rasterized reaches (in pixels).
    max_rise: i32,
    /// Running min of `ymin` over every cached glyph: the deepest descender
    /// below the baseline (negative) ever rasterized.
    min_ymin: i32,
}

// `fontdue::Font` has no `Debug` impl; the pixel size and cache occupancy
// are the useful bits anyway.
impl std::fmt::Debug for FontSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FontSet")
            .field("px", &self.px)
            .field("cached_glyphs", &self.cache.len())
            .finish_non_exhaustive()
    }
}

fn load(bytes: &[u8]) -> Font {
    Font::from_bytes(bytes, FontSettings::default()).expect("embedded font must parse")
}

/// Loads the installed face closest to the requested style.
fn load_installed(name: &str, bold: bool, italic: bool) -> Option<Font> {
    let db = &fallback::system().db;
    let id = db.query(&fontdb::Query {
        families: &[fontdb::Family::Name(name)],
        weight: if bold {
            fontdb::Weight::BOLD
        } else {
            fontdb::Weight::NORMAL
        },
        style: if italic {
            fontdb::Style::Italic
        } else {
            fontdb::Style::Normal
        },
        ..fontdb::Query::default()
    })?;
    db.with_face_data(id, |data, collection_index| {
        let settings = FontSettings {
            collection_index,
            ..FontSettings::default()
        };
        Font::from_bytes(data, settings).ok()
    })?
}

/// Families the embedded fonts already cover (JetBrains Mono, its Nerd Font
/// patched variants, and the generic name).
fn is_embedded_family(name: &str) -> bool {
    let compact = name.replace(' ', "").to_ascii_lowercase();
    compact.starts_with("jetbrainsmono") || compact == "monospace"
}

impl FontSet {
    /// Loads the embedded fonts for rasterization at `px` pixels.
    pub fn new(px: f32) -> Self {
        Self::with_family(px, None)
    }

    /// Like [`FontSet::new`], but with the first installed family of a
    /// comma-separated list as the terminal font. Falls back to the embedded
    /// one when none is installed (see [`FontSet::missing_family`]).
    pub fn with_family(px: f32, families: Option<&str>) -> Self {
        let mut main = None;
        let mut missing_family = None;
        if let Some(list) = families {
            let mut names = list
                .split(',')
                .map(|n| n.trim().trim_matches(['"', '\'']))
                .filter(|n| !n.is_empty())
                .peekable();
            if names.peek().is_some() {
                main = names.find_map(|name| {
                    if is_embedded_family(name) {
                        Some(Family::embedded())
                    } else {
                        Family::installed(name)
                    }
                });
                if main.is_none() {
                    missing_family = Some(list.to_string());
                }
            }
        }
        Self {
            main: main.unwrap_or_else(Family::embedded),
            embedded: OnceCell::new(),
            symbols: OnceCell::new(),
            missing_family,
            px,
            cache: HashMap::new(),
            max_rise: 0,
            min_ymin: 0,
        }
    }

    /// The requested font family, when it isn't installed.
    pub fn missing_family(&self) -> Option<&str> {
        self.missing_family.as_deref()
    }

    /// Vertical reach of every glyph rasterized so far, relative to the
    /// baseline: `(max ymin + height, min ymin)`. Bounds how far above/below
    /// its cell any drawn glyph can bleed; grows monotonically as new glyphs
    /// enter the cache, and every glyph on a rendered canvas has passed
    /// through the cache.
    pub fn glyph_reach(&self) -> (i32, i32) {
        (self.max_rise, self.min_ymin)
    }

    pub fn px(&self) -> f32 {
        self.px
    }

    /// The font for an attribute combination (parsed on first use).
    pub fn pick(&self, bold: bool, italic: bool) -> &Font {
        self.main.pick(bold, italic)
    }

    /// The symbols fallback font (parsed on first use).
    fn symbols(&self) -> &Font {
        self.symbols.get_or_init(|| load(SYMBOLS))
    }

    /// Computes grid metrics from the regular variant.
    pub fn metrics(&self, line_height: f32, letter_spacing: f32) -> Metrics {
        let font = self.pick(false, false);
        let lm = font
            .horizontal_line_metrics(self.px)
            .expect("horizontal font must have line metrics");
        // Cell size as in VHS (and xterm.js): whole-pixel advance, and the
        // font's own ascent and descent, scaled by the line height.
        let advance = font.metrics('0', self.px).advance_width;
        let cell_w = (advance.floor() + letter_spacing.round()).max(1.0);
        let natural_h = lm.ascent.round() + (-lm.descent).round();
        let cell_h = (natural_h * line_height).floor().max(1.0);
        // Center the font's ascent..descent span within the cell (descent is
        // negative in fontdue).
        let glyph_span = lm.ascent - lm.descent;
        let baseline = ((cell_h - glyph_span) / 2.0 + lm.ascent).round();
        // Keep the underline inside the cell even at tight line heights.
        let line_thickness = (self.px / 14.0).round().max(1.0);
        let underline_y = (baseline + (self.px / 10.0).max(1.0))
            .round()
            .min(cell_h - line_thickness);
        let strikeout_y = (baseline - self.px * 0.3).round();
        Metrics {
            cell_w,
            cell_h,
            baseline,
            underline_y,
            strikeout_y,
            line_thickness,
            px: self.px,
        }
    }

    /// Rasterizes (or returns the cached) glyph for a character + attributes.
    ///
    /// Resolution order: the terminal font in that style, embedded JetBrains
    /// Mono, the symbols font (regular weight regardless of style — icons
    /// have no bold/italic), system fonts, the embedded emoji font, then
    /// U+25A1 WHITE SQUARE. The cache is keyed by (char, bold, italic); the
    /// cached entry simply holds whatever font rasterized it.
    pub fn glyph(&mut self, ch: char, bold: bool, italic: bool) -> &CachedGlyph {
        let key = (ch, bold, italic);
        if !self.cache.contains_key(&key) {
            let entry = self.rasterize(ch, bold, italic);
            self.max_rise = self
                .max_rise
                .max(entry.metrics.ymin + entry.metrics.height as i32);
            self.min_ymin = self.min_ymin.min(entry.metrics.ymin);
            self.cache.insert(key, entry);
        }
        &self.cache[&key]
    }

    fn rasterize(&self, ch: char, bold: bool, italic: bool) -> CachedGlyph {
        let has = |font: &Font, ch| font.lookup_glyph_index(ch) != 0;
        let draw = |font: &Font, ch| {
            let (m, bitmap) = font.rasterize(ch, self.px);
            CachedGlyph {
                metrics: GlyphMetrics {
                    xmin: m.xmin,
                    ymin: m.ymin,
                    width: m.width,
                    height: m.height,
                },
                bitmap,
                color: None,
            }
        };
        let main = self.pick(bold, italic);
        if has(main, ch) {
            return draw(main, ch);
        }
        let embedded = if self.main.name.is_some() {
            self.embedded
                .get_or_init(Family::embedded)
                .pick(bold, italic)
        } else {
            main
        };
        if has(embedded, ch) {
            return draw(embedded, ch);
        }
        if has(self.symbols(), ch) {
            return draw(self.symbols(), ch);
        }
        let cells = if ch.width() == Some(2) { 2.0 } else { 1.0 };
        let fit = GlyphBox {
            width: self.main.regular.metrics('0', self.px).advance_width * cells,
            px: self.px,
        };
        fallback::glyph(ch, fit).unwrap_or_else(|| draw(embedded, REPLACEMENT))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metrics_are_sane() {
        let fonts = FontSet::new(22.0);
        let m = fonts.metrics(1.0, 1.0);
        assert_eq!(m.cell_h, 29.0); // JetBrains Mono is 1.32em tall
        assert!(m.cell_w > 8.0 && m.cell_w < 22.0, "cell_w = {}", m.cell_w);
        assert_eq!(m.cell_w.fract(), 0.0, "cell_w must be whole pixels");
        assert!(m.baseline > 0.0 && m.baseline <= m.cell_h + 4.0);
        assert!(m.underline_y > m.strikeout_y);
        // Line height scales the cell.
        let m2 = fonts.metrics(1.5, 1.0);
        assert_eq!(m2.cell_h, 43.0);
    }

    #[test]
    fn glyph_cache_and_variants() {
        let mut fonts = FontSet::new(22.0);
        let g = fonts.glyph('A', false, false);
        assert!(g.metrics.width > 0 && g.metrics.height > 0);
        assert!(g.bitmap.iter().any(|&c| c > 0), "glyph has coverage");
        let regular_w = g.metrics.width;
        // Bold variant rasterizes from a different font.
        let gb = fonts.glyph('A', true, false);
        assert!(gb.bitmap.iter().any(|&c| c > 0));
        assert!(gb.metrics.width >= regular_w);
        // All four variants resolve to distinct fonts.
        let names: Vec<*const Font> = [(false, false), (true, false), (false, true), (true, true)]
            .iter()
            .map(|&(b, i)| fonts.pick(b, i) as *const Font)
            .collect();
        for i in 0..4 {
            for j in (i + 1)..4 {
                assert_ne!(names[i], names[j]);
            }
        }
    }

    #[test]
    fn nerd_glyph_coverage_via_symbols_fallback() {
        let mut fonts = FontSet::new(22.0);
        // The devicon U+E718 is absent from plain JetBrains Mono in every
        // variant, so rendering it must go through the symbols fallback.
        for &(b, i) in &[(false, false), (true, false), (false, true), (true, true)] {
            assert_eq!(
                fonts.pick(b, i).lookup_glyph_index('\u{E718}'),
                0,
                "U+E718 unexpectedly in the main font (bold={b} italic={i})"
            );
        }
        assert_ne!(
            fonts.symbols().lookup_glyph_index('\u{E718}'),
            0,
            "U+E718 missing from the symbols font"
        );

        // Both the powerline triangle and the devicon rasterize with ink in
        // all four styles (icons resolve through the single symbols weight).
        for ch in ['\u{E0B0}', '\u{E718}'] {
            for &(b, i) in &[(false, false), (true, false), (false, true), (true, true)] {
                let g = fonts.glyph(ch, b, i);
                assert!(
                    g.bitmap.iter().any(|&c| c > 0),
                    "U+{:04X} has no ink (bold={b} italic={i})",
                    ch as u32
                );
                assert!(g.metrics.width > 0 && g.metrics.height > 0);
            }
        }
    }

    #[test]
    fn cell_metrics_match_plain_jetbrains_mono() {
        // JetBrains Mono's '0' advance is 600/1000 em; the grid derives from
        // the main font only, never the symbols fallback. Guard within 1%.
        let px = 22.0;
        let fonts = FontSet::new(px);
        let advance = fonts.pick(false, false).metrics('0', px).advance_width;
        let expected = 0.6 * px;
        assert!(
            (advance - expected).abs() <= expected * 0.01,
            "'0' advance {advance} deviates >1% from {expected}"
        );
    }

    #[test]
    fn missing_glyph_falls_back() {
        let mut fonts = FontSet::new(22.0);
        // A noncharacter no font covers: must not panic and should draw the
        // replacement square (which has ink).
        let g = fonts.glyph('\u{10FFFE}', false, false);
        assert!(g.bitmap.iter().any(|&c| c > 0), "replacement glyph has ink");
    }

    #[test]
    fn emoji_never_render_as_the_replacement_square() {
        let mut fonts = FontSet::new(22.0);
        let square = fonts.glyph('\u{10FFFE}', false, false).bitmap.clone();
        for ch in ['🚀', '😀', '✅', '🔥'] {
            let g = fonts.glyph(ch, false, false);
            assert!(
                g.bitmap.iter().any(|&c| c > 0) && g.bitmap != square,
                "{ch}"
            );
        }
    }

    #[test]
    fn font_family_resolution() {
        let embedded = FontSet::new(22.0).metrics(1.0, 1.0);
        for name in [
            "JetBrains Mono",
            "JetBrainsMono Nerd Font Mono",
            "monospace",
        ] {
            let fonts = FontSet::with_family(22.0, Some(name));
            assert_eq!(fonts.missing_family(), None, "{name}");
            assert_eq!(fonts.metrics(1.0, 1.0), embedded, "{name}");
        }
        let fonts = FontSet::with_family(22.0, Some("No Such Font 123"));
        assert_eq!(fonts.missing_family(), Some("No Such Font 123"));
        assert_eq!(fonts.metrics(1.0, 1.0), embedded);
        // A list falls through to the first available family.
        let fonts = FontSet::with_family(22.0, Some("No Such Font 123, 'JetBrains Mono'"));
        assert_eq!(fonts.missing_family(), None);
    }
}
