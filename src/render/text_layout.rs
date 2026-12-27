//! Shape once in point space. Both painting and overflow use the same lines.
use super::{
    fonts::MissingGlyphs,
    geom_paths::PathCmd,
    omml_layout::{layout_omml, translate, MathLayout},
    scene::*,
    ImageEffects,
};
use bitefoundry_pptx::*;
use cosmic_text::{
    fontdb,
    skrifa::{
        instance::{LocationRef, Size},
        outline::{DrawSettings, OutlinePen},
        raw::TableProvider,
        FontRef, GlyphId, MetadataProvider,
    },
    Align, Attrs, Buffer, Family, FontSystem, LayoutGlyph, Metrics, Shaping, Style, Weight, Wrap,
};
use std::{
    borrow::Cow,
    collections::HashMap,
    ops::Range,
    sync::LazyLock,
    time::{SystemTime, UNIX_EPOCH},
};

/// The laid out size of a text body, shared by painting, table row heights,
/// canvas editing, hit testing and export.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TextBoxMeasure {
    /// The widest line, including paragraph margins.
    pub width_pt: f32,
    /// The text's height, without the body insets.
    pub height_pt: f32,
    /// The text is taller than its box, and the box does not grow to fit.
    pub overflow: bool,
}

struct TextLayout {
    box_pt: [f32; 4],
    paint: Painted,
    measure: TextBoxMeasure,
    /// `bodyPr@rot` and `@vert` turn the text about the box center.
    transform: Option<SceneAffine>,
}

/// `normAutofit` shrinks text no further than this.
const MIN_AUTOFIT: f32 = 0.25;
/// Superscript and subscript size relative to the text.
const SCRIPT_TEXT: f32 = 0.65;
/// Small capitals relative to the capitals.
const SMALL_CAPS: f32 = 0.8;
/// Equations draw over this character, sized to the equation's width.
const MATH_SLOT: &str = "\u{2003}";
static EMPTY: LazyLock<TextStyle> = LazyLock::new(TextStyle::default);

fn permits_subset(fs_type: u16) -> bool {
    fs_type & (0x0002 | 0x0100 | 0x0200) == 0
}

pub fn font_is_pdf_embeddable(bytes: &[u8], face_index: u32) -> bool {
    FontRef::from_index(bytes, face_index)
        .ok()
        .and_then(|f| f.os2().ok())
        .is_some_and(|os| permits_subset(os.fs_type()))
}

/// How an embedded font part stores its font.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontContainer {
    /// TrueType, OpenType or a collection, as is.
    Sfnt,
    /// Obfuscated: the first 32 bytes masked with the GUID the part is named after.
    Odttf,
    /// Embedded OpenType without MicroType Express compression.
    Eot,
}

/// What became of one face of `p:embeddedFontLst`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EmbeddedFontStatus {
    Loaded(FontContainer),
    /// The family was already in the font database, so the part was not read.
    AlreadyAvailable,
    /// Embedded OpenType compressed with MicroType Express, which is not decoded:
    /// text in this typeface falls back to another font.
    UnsupportedMtx,
    /// Neither sfnt, obfuscated sfnt nor Embedded OpenType.
    Unrecognized,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmbeddedFontReport {
    pub typeface: String,
    pub part_path: String,
    pub status: EmbeddedFontStatus,
}

/// EOT `Flags` (W3C EOT submission, section 4.2).
const TTEMBED_TTCOMPRESSED: u32 = 0x0000_0004;
const TTEMBED_XORENCRYPTDATA: u32 = 0x1000_0000;

fn is_sfnt(bytes: &[u8]) -> bool {
    matches!(
        bytes.get(..4),
        Some(b"\0\x01\0\0" | b"OTTO" | b"true" | b"ttcf")
    )
}

/// The sfnt font inside an embedded font part, by its content type and header.
pub fn decode_embedded_font(
    data: &EmbeddedFontData,
) -> std::result::Result<(FontContainer, Vec<u8>), EmbeddedFontStatus> {
    let bytes = &data.bytes;
    if is_sfnt(bytes) {
        return Ok((FontContainer::Sfnt, bytes.clone()));
    }
    let obfuscated = data
        .content_type
        .as_deref()
        .is_some_and(|t| t.ends_with("obfuscatedFont"));
    if !obfuscated && bytes.get(34..36) == Some(&[0x4C, 0x50]) {
        return eot_font(bytes).map(|f| (FontContainer::Eot, f));
    }
    if let Some(key) = data.font_key.as_deref().and_then(guid_key) {
        let mut font = bytes.clone();
        for (i, b) in font.iter_mut().take(32).enumerate() {
            *b ^= key[15 - i % 16];
        }
        if is_sfnt(&font) {
            return Ok((FontContainer::Odttf, font));
        }
    }
    Err(EmbeddedFontStatus::Unrecognized)
}

/// The 16 bytes of a GUID in the order its string writes them.
fn guid_key(guid: &str) -> Option<[u8; 16]> {
    let hex: Vec<u8> = guid.bytes().filter(u8::is_ascii_hexdigit).collect();
    if hex.len() != 32 {
        return None;
    }
    let mut key = [0; 16];
    for (k, pair) in key.iter_mut().zip(hex.chunks(2)) {
        *k = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(key)
}

/// `FontData` of an Embedded OpenType file: after the header's names, root
/// string and EUDC data, unmasked with 0x50 when `TTEMBED_XORENCRYPTDATA` is set.
fn eot_font(b: &[u8]) -> std::result::Result<Vec<u8>, EmbeddedFontStatus> {
    let u16_at = |o: usize| {
        b.get(o..o + 2)
            .map(|v| u16::from_le_bytes([v[0], v[1]]) as usize)
    };
    let u32_at = |o: usize| {
        b.get(o..o + 4)
            .map(|v| u32::from_le_bytes([v[0], v[1], v[2], v[3]]))
    };
    let flags = u32_at(12).unwrap_or_default();
    if flags & TTEMBED_TTCOMPRESSED != 0 {
        return Err(EmbeddedFontStatus::UnsupportedMtx);
    }
    let font = (|| {
        let (size, version) = (u32_at(4)? as usize, u32_at(8)?);
        // Padding1 at 80, then FamilyName, StyleName, VersionName, FullName and,
        // from version 2.1, RootString: each a length and UTF-16 text after a padding word.
        let mut at = 80;
        for _ in 0..if version >= 0x0002_0001 { 5 } else { 4 } {
            at += 4 + u16_at(at + 2)?;
        }
        if version >= 0x0002_0002 {
            // RootStringCheckSum, EUDCCodePage, Padding6, then the signature.
            at += 10;
            at += 2 + u16_at(at)?;
            // EUDCFlags, then the EUDC font.
            at += 4;
            at += 4 + u32_at(at)? as usize;
        }
        let mut font = b.get(at..at.checked_add(size)?)?.to_vec();
        if flags & TTEMBED_XORENCRYPTDATA != 0 {
            font.iter_mut().for_each(|v| *v ^= 0x50);
        }
        Some(font)
    })();
    font.filter(|f| is_sfnt(f))
        .ok_or(EmbeddedFontStatus::Unrecognized)
}

/// Add the faces of `p:embeddedFontLst` to `db`, and say what became of each. A
/// family `db` already has is left alone, so installed fonts and earlier loads win.
pub fn load_embedded_fonts(deck: &PptxDeck, db: &mut fontdb::Database) -> Vec<EmbeddedFontReport> {
    let fonts = deck.embedded_fonts().unwrap_or_default();
    let reports = embedded_fonts(deck, fonts, db, false);
    reports.into_iter().map(|(report, _)| report).collect()
}

/// [`load_embedded_fonts`], also decoding the faces of families `db` has, with
/// each face's decode error.
pub(crate) fn load_and_inspect_embedded_fonts(
    deck: &PptxDeck,
    db: &mut fontdb::Database,
) -> Vec<(EmbeddedFontReport, Option<EmbeddedFontStatus>)> {
    embedded_fonts(deck, deck.embedded_fonts().unwrap_or_default(), db, true)
}

/// Faces of `p:embeddedFontLst` the font system can read, loaded once per font
/// system. The font system keeps its caches when the deck embeds none.
pub(super) fn register_embedded_fonts(deck: &PptxDeck, fonts: &mut FontSystem) {
    let list = deck.embedded_fonts().unwrap_or_default();
    if !list.is_empty() {
        embedded_fonts(deck, list, fonts.db_mut(), false);
    }
}

fn embedded_fonts(
    deck: &PptxDeck,
    fonts: Vec<EmbeddedFont>,
    db: &mut fontdb::Database,
    inspect: bool,
) -> Vec<(EmbeddedFontReport, Option<EmbeddedFontStatus>)> {
    let mut out = vec![];
    for font in fonts.into_iter().filter(|f| !f.typeface.is_empty()) {
        let known = db
            .faces()
            .any(|f| f.families.iter().any(|(name, _)| *name == font.typeface));
        for face in &font.faces {
            let decoded = (inspect || !known).then(|| {
                deck.embedded_font_data(face)
                    .map_err(|_| EmbeddedFontStatus::Unrecognized)
                    .and_then(|d| decode_embedded_font(&d))
            });
            let err = decoded.as_ref().and_then(|d| d.as_ref().err().cloned());
            let status = match decoded {
                Some(Ok((container, bytes))) if !known => {
                    db.load_font_data(bytes);
                    EmbeddedFontStatus::Loaded(container)
                }
                Some(Err(status)) if !known => status,
                _ => EmbeddedFontStatus::AlreadyAvailable,
            };
            let report = EmbeddedFontReport {
                typeface: font.typeface.clone(),
                part_path: face.part_path.clone(),
                status,
            };
            out.push((report, err));
        }
    }
    out
}

/// Return distance above and below baseline per em for the actual selected TTC face.
fn face_metrics(fonts: &FontSystem, id: fontdb::ID) -> Option<(f32, f32)> {
    let db = fonts.db();
    db.with_face_data(id, |bytes, index| {
        let f = FontRef::from_index(bytes, index).ok()?;
        let em = f.head().ok()?.units_per_em() as f32;
        let h = f.hhea().ok()?;
        let asc = h.ascender().to_i16() as f32;
        let desc = -(h.descender().to_i16() as f32);
        let os = f.os2().ok();
        let (a, d) = os.as_ref().map_or((asc, desc), |t| {
            (t.us_win_ascent() as f32, t.us_win_descent() as f32)
        });
        let korean = os
            .and_then(|o| o.ul_code_page_range_1())
            .unwrap_or_default()
            & (1 << 19)
            != 0
            && db.face(id)?.families.iter().any(|(name, _)| {
                matches!(
                    name.as_str(),
                    "Malgun Gothic" | "Batang" | "Gulim" | "맑은 고딕" | "바탕" | "굴림"
                )
            });
        let (above, below) = if korean {
            let extra = 0.15 * (a + d);
            (a + extra, d + extra)
        } else {
            let total = asc + desc + h.line_gap().to_i16() as f32;
            (a + (total - a - d).max(0.), d)
        };
        Some((above / em, below / em))
    })?
}

fn extent(
    fonts: &FontSystem,
    cache: &mut HashMap<fontdb::ID, Option<(f32, f32)>>,
    id: fontdb::ID,
    size: f32,
) -> Option<(f32, f32)> {
    cache
        .entry(id)
        .or_insert_with(|| face_metrics(fonts, id))
        .map(|(a, d)| (a * size, d * size))
}

/// The theme font script (`a:font@script`) of `ch`, or `None` for spaces,
/// digits and punctuation, which take the script around them. Han ideographs
/// and CJK punctuation follow the run language.
pub fn script(ch: char, lang: Option<&str>) -> Option<&'static str> {
    let han = || {
        let s = lang.unwrap_or_default();
        let is = |p: &str| s.get(..p.len()).is_some_and(|l| l.eq_ignore_ascii_case(p));
        if is("ja") {
            "Jpan"
        } else if is("ko") {
            "Hang"
        } else if ["zh-tw", "zh-hk", "zh-mo", "zh-hant"].iter().any(|p| is(p)) {
            "Hant"
        } else {
            "Hans"
        }
    };
    Some(match ch as u32 {
        0x1100..=0x11FF | 0x3130..=0x318F | 0xA960..=0xA97F | 0xAC00..=0xD7A3 | 0xD7B0..=0xD7FF => {
            "Hang"
        }
        0x3040..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9F => "Jpan",
        0x2E80..=0x2FDF
        | 0x3000..=0x303F
        | 0x3400..=0x9FFF
        | 0xF900..=0xFAFF
        | 0xFE30..=0xFE4F
        | 0xFF00..=0xFFEF
        | 0x20000..=0x323AF => han(),
        0x0590..=0x05FF | 0xFB1D..=0xFB4F => "Hebr",
        0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF => {
            "Arab"
        }
        0x0700..=0x074F => "Syrc",
        0x0780..=0x07BF => "Thaa",
        0x0900..=0x097F => "Deva",
        0x0980..=0x09FF => "Beng",
        0x0A00..=0x0A7F => "Guru",
        0x0A80..=0x0AFF => "Gujr",
        0x0B00..=0x0B7F => "Orya",
        0x0B80..=0x0BFF => "Taml",
        0x0C00..=0x0C7F => "Telu",
        0x0C80..=0x0CFF => "Knda",
        0x0D00..=0x0D7F => "Mlym",
        0x0D80..=0x0DFF => "Sinh",
        0x0E00..=0x0E7F => "Thai",
        0x0E80..=0x0EFF => "Laoo",
        0x0F00..=0x0FFF => "Tibt",
        0x10A0..=0x10FF => "Geor",
        0x1200..=0x139F => "Ethi",
        0x1780..=0x17FF => "Khmr",
        0x1800..=0x18AF => "Mong",
        _ if ch.is_whitespace() || ch.is_ascii_punctuation() || ch.is_ascii_digit() => return None,
        _ => "Latn",
    })
}

const WINGDINGS: [(u8, char); 74] = [
    (0x21, '✏'),
    (0x22, '✂'),
    (0x23, '✁'),
    (0x28, '☎'),
    (0x2A, '✉'),
    (0x36, '⌛'),
    (0x37, '⌨'),
    (0x3E, '✇'),
    (0x3F, '✍'),
    (0x41, '✌'),
    (0x45, '☜'),
    (0x46, '☞'),
    (0x47, '☝'),
    (0x48, '☟'),
    (0x4A, '☺'),
    (0x4C, '☹'),
    (0x4E, '☠'),
    (0x51, '✈'),
    (0x52, '☼'),
    (0x54, '❄'),
    (0x56, '✞'),
    (0x58, '✠'),
    (0x59, '✡'),
    (0x5A, '☪'),
    (0x5B, '☯'),
    (0x5D, '☸'),
    (0x6C, '●'),
    (0x6D, '❍'),
    (0x6E, '■'),
    (0x6F, '□'),
    (0x70, '◻'),
    (0x71, '❑'),
    (0x72, '❒'),
    (0x73, '⬧'),
    (0x74, '⧫'),
    (0x75, '◆'),
    (0x76, '❖'),
    (0x77, '⬥'),
    (0x78, '⌧'),
    (0x7A, '⌘'),
    (0x9F, '•'),
    (0xA0, '▪'),
    (0xA1, '○'),
    (0xA4, '◉'),
    (0xA5, '◎'),
    (0xA7, '▪'),
    (0xA8, '□'),
    (0xAA, '✦'),
    (0xAB, '★'),
    (0xAC, '✶'),
    (0xAD, '✴'),
    (0xAE, '✹'),
    (0xAF, '✵'),
    (0xB1, '⌖'),
    (0xB5, '✪'),
    (0xB6, '✰'),
    (0xD5, '⌫'),
    (0xD6, '⌦'),
    (0xD8, '➢'),
    (0xE8, '➔'),
    (0xEF, '⇦'),
    (0xF0, '⇨'),
    (0xF1, '⇧'),
    (0xF2, '⇩'),
    (0xF3, '⬄'),
    (0xF4, '⇳'),
    (0xF9, '▭'),
    (0xFA, '▫'),
    (0xFB, '✗'),
    (0xFC, '✓'),
    (0xFD, '☒'),
    (0xFE, '☑'),
    (0x9E, '·'),
    (0x5C, 'ॐ'),
];
const WEBDINGS: [(u8, char); 5] = [
    (0x33, '◀'),
    (0x34, '▶'),
    (0x35, '▲'),
    (0x36, '▼'),
    (0x61, '✓'),
];
const SYMBOL: [(u8, char); 71] = [
    (0x22, '∀'),
    (0x24, '∃'),
    (0x27, '∋'),
    (0x2A, '∗'),
    (0x2D, '−'),
    (0x40, '≅'),
    (0x5C, '∴'),
    (0x5E, '⊥'),
    (0xA1, 'ϒ'),
    (0xA2, '′'),
    (0xA3, '≤'),
    (0xA4, '⁄'),
    (0xA5, '∞'),
    (0xA6, 'ƒ'),
    (0xA7, '♣'),
    (0xA8, '♦'),
    (0xA9, '♥'),
    (0xAA, '♠'),
    (0xAB, '↔'),
    (0xAC, '←'),
    (0xAD, '↑'),
    (0xAE, '→'),
    (0xAF, '↓'),
    (0xB0, '°'),
    (0xB1, '±'),
    (0xB2, '″'),
    (0xB3, '≥'),
    (0xB4, '×'),
    (0xB5, '∝'),
    (0xB6, '∂'),
    (0xB7, '•'),
    (0xB8, '÷'),
    (0xB9, '≠'),
    (0xBA, '≡'),
    (0xBB, '≈'),
    (0xBC, '…'),
    (0xC0, 'ℵ'),
    (0xC1, 'ℑ'),
    (0xC2, 'ℜ'),
    (0xC3, '℘'),
    (0xC4, '⊗'),
    (0xC5, '⊕'),
    (0xC6, '∅'),
    (0xC7, '∩'),
    (0xC8, '∪'),
    (0xC9, '⊃'),
    (0xCA, '⊇'),
    (0xCB, '⊄'),
    (0xCC, '⊂'),
    (0xCD, '⊆'),
    (0xCE, '∈'),
    (0xCF, '∉'),
    (0xD0, '∠'),
    (0xD1, '∇'),
    (0xD5, '∏'),
    (0xD6, '√'),
    (0xD7, '⋅'),
    (0xD8, '¬'),
    (0xD9, '∧'),
    (0xDA, '∨'),
    (0xDB, '⇔'),
    (0xDC, '⇐'),
    (0xDD, '⇑'),
    (0xDE, '⇒'),
    (0xDF, '⇓'),
    (0xE0, '◊'),
    (0xE1, '〈'),
    (0xE5, '∑'),
    (0xF1, '〉'),
    (0xF2, '∫'),
    (0x7E, '∼'),
];
const GREEK_UC: &str = "ΑΒΧΔΕΦΓΗΙϑΚΛΜΝΟΠΘΡΣΤΥςΩΞΨΖ";
const GREEK_LC: &str = "αβχδεφγηιϕκλμνοπθρστυϖωξψζ";

/// The Unicode character a symbol font draws for `ch`. Symbol, Wingdings and
/// Webdings text holds the font's 8-bit codes, bare or at U+F020..U+F0FF; a
/// private-use code in another font is read as Wingdings, then Symbol.
pub fn symbol_char(font: Option<&str>, ch: char) -> Option<char> {
    let code = match ch as u32 {
        c @ 0xF020..=0xF0FF => c - 0xF000,
        c @ 0x20..=0xFF => c,
        _ => return None,
    };
    let find = |table: &[(u8, char)]| {
        table
            .iter()
            .find(|(c, _)| u32::from(*c) == code)
            .map(|(_, u)| *u)
    };
    let wingdings = || match code {
        0x80 => Some('⓪'),
        0x81..=0x8A => char::from_u32(0x2460 + code - 0x81),
        0x8B => Some('⓿'),
        0x8C..=0x95 => char::from_u32(0x2776 + code - 0x8C),
        _ => find(&WINGDINGS),
    };
    let symbol = || match code {
        0x41..=0x5A => GREEK_UC.chars().nth((code - 0x41) as usize),
        0x61..=0x7A => GREEK_LC.chars().nth((code - 0x61) as usize),
        _ => find(&SYMBOL),
    };
    match font.unwrap_or_default() {
        "Wingdings" => wingdings(),
        "Symbol" => symbol(),
        "Webdings" => find(&WEBDINGS),
        _ if ch as u32 >= 0xF020 => wingdings().or_else(symbol),
        _ => None,
    }
}

/// `a:fld` types as text: the slide's number from `firstSlideNum`, today's date
/// in the field's `datetimeN` format (UTC), and the footer and header texts.
pub fn format_datetime(variant: &str, unix_secs: i64) -> String {
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    const DAYS: [&str; 7] = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    let days = unix_secs.div_euclid(86400);
    let t = unix_secs.rem_euclid(86400);
    // Civil date from days since 1970-01-01 (H. Hinnant).
    let z = days + 719_468;
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + z.div_euclid(146_097) * 400 + i64::from(m <= 2);
    let month = MONTHS[(m - 1) as usize];
    let mon = &month[..3];
    let weekday = DAYS[(days + 4).rem_euclid(7) as usize];
    let (h, min, s) = (t / 3600, t / 60 % 60, t % 60);
    let (h12, half) = (
        if h % 12 == 0 { 12 } else { h % 12 },
        if h < 12 { "AM" } else { "PM" },
    );
    let (date, yy) = (format!("{m}/{d}/{y}"), y % 100);
    match variant.trim_start_matches("datetime") {
        "2" => format!("{weekday}, {month} {d}, {y}"),
        "3" => format!("{d} {month} {y}"),
        "4" => format!("{month} {d}, {y}"),
        "5" => format!("{d}-{mon}-{yy:02}"),
        "6" => format!("{month} {yy:02}"),
        "7" => format!("{mon}-{yy:02}"),
        "8" => format!("{date} {h12}:{min:02} {half}"),
        "9" => format!("{date} {h12}:{min:02}:{s:02} {half}"),
        "10" => format!("{h}:{min:02}"),
        "11" => format!("{h}:{min:02}:{s:02}"),
        "12" => format!("{h12}:{min:02} {half}"),
        "13" => format!("{h12}:{min:02}:{s:02} {half}"),
        _ => date,
    }
}

const ALPHA_LC: &str = "abcdefghijklmnopqrstuvwxyz";
const ALPHA_UC: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ";
const THAI_ALPHA: &str = "กขคงจฉชซฌญฎฏฐฑฒณดตถทธนบปผฝพฟภมยรลวศษสหฬอฮ";
const HINDI_VOWELS: &str = "अआइईउऊऋएऐओऔ";
const HINDI_CONSONANTS: &str = "कखगघङचछजझञटठडढणतथदधनपफबभमयरलवशषसह";
const ARABIC_ALPHA: &str = "ابتثجحخدذرزسشصضطظعغفقكلمنهوي";
const ARABIC_ABJAD: &str = "ابجدهوزحطيكلمنسعفصقرشتثخذضظغ";
const GANADA: &str = "가나다라마바사아자차카타파하";
const CJK_DIGITS: [char; 10] = ['〇', '一', '二', '三', '四', '五', '六', '七', '八', '九'];

/// a … z, then aa … zz, as PowerPoint repeats the letter.
fn letters(list: &str, n: u32) -> String {
    let chars: Vec<char> = list.chars().collect();
    let len = chars.len() as u32;
    let c = chars[((n - 1) % len) as usize];
    std::iter::repeat_n(c, ((n - 1) / len + 1) as usize).collect()
}

fn roman(mut n: u32) -> String {
    let mut s = String::new();
    for (v, r) in [
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ] {
        while n >= v {
            s.push_str(r);
            n -= v;
        }
    }
    s
}

/// Ideographic numerals: 十, 二十一, 百.
fn cjk(n: u32) -> String {
    let mut s = String::new();
    for (unit, c) in [(1000, '千'), (100, '百'), (10, '十')] {
        let d = (n / unit % 10) as usize;
        if d > 1 {
            s.push(CJK_DIGITS[d]);
        }
        if d > 0 {
            s.push(c);
        }
    }
    if !n.is_multiple_of(10) {
        s.push(CJK_DIGITS[(n % 10) as usize]);
    }
    s
}

/// Hebrew letters by value, with 15 and 16 as טו and טז.
fn hebrew(mut n: u32) -> String {
    let mut s = "ת".repeat((n / 400) as usize);
    n %= 400;
    for (v, c) in [
        (300, 'ש'),
        (200, 'ר'),
        (100, 'ק'),
        (90, 'צ'),
        (80, 'פ'),
        (70, 'ע'),
        (60, 'ס'),
        (50, 'נ'),
        (40, 'מ'),
        (30, 'ל'),
        (20, 'כ'),
        (10, 'י'),
    ] {
        if n >= v && n != 15 && n != 16 {
            s.push(c);
            n -= v;
        }
    }
    match n {
        15 => s.push_str("טו"),
        16 => s.push_str("טז"),
        1..=9 => s.extend("אבגדהוזחט".chars().nth(n as usize - 1)),
        _ => {}
    }
    s
}

/// The label of item `n` in an `a:buAutoNum` list (ST_TextAutonumberScheme, all 41
/// schemes). The Japanese and Korean schemes count 가, 나, 다 in Korean text.
pub fn autonum(scheme: &str, n: u32, lang: Option<&str>) -> String {
    let n = n.max(1);
    let digits = |zero: char| -> String {
        n.to_string()
            .bytes()
            .filter_map(|b| char::from_u32(zero as u32 + u32::from(b - b'0')))
            .collect()
    };
    let korean = lang.is_some_and(|l| l.to_ascii_lowercase().starts_with("ko"));
    let body = match scheme {
        s if s.starts_with("alphaLc") => letters(ALPHA_LC, n),
        s if s.starts_with("alphaUc") => letters(ALPHA_UC, n),
        s if s.starts_with("roman") && n < 4000 => {
            let r = roman(n);
            if s.starts_with("romanLc") {
                r.to_ascii_lowercase()
            } else {
                r
            }
        }
        "circleNumDbPlain" | "circleNumWdWhitePlain" => match n {
            1..=20 => char::from_u32(0x2460 + n - 1),
            21..=35 => char::from_u32(0x3251 + n - 21),
            36..=50 => char::from_u32(0x32B1 + n - 36),
            _ => None,
        }
        .map_or_else(|| n.to_string(), String::from),
        "circleNumWdBlackPlain" => match n {
            1..=10 => char::from_u32(0x2776 + n - 1),
            11..=20 => char::from_u32(0x24EB + n - 11),
            _ => None,
        }
        .map_or_else(|| n.to_string(), String::from),
        s if s.starts_with("arabicDb") => digits('０'),
        s if s.starts_with("ea1JpnKor") && korean => letters(GANADA, n),
        s if s.starts_with("ea1") && n < 10000 => cjk(n),
        "arabic1Minus" => letters(ARABIC_ALPHA, n),
        "arabic2Minus" => letters(ARABIC_ABJAD, n),
        "hebrew2Minus" => hebrew(n),
        s if s.starts_with("thaiAlpha") => letters(THAI_ALPHA, n),
        s if s.starts_with("thaiNum") => digits('๐'),
        "hindiAlphaPeriod" => letters(HINDI_VOWELS, n),
        "hindiAlpha1Period" => letters(HINDI_CONSONANTS, n),
        s if s.starts_with("hindiNum") => digits('०'),
        _ => n.to_string(),
    };
    match scheme {
        s if s.ends_with("ParenBoth") => format!("({body})"),
        s if s.ends_with("ParenR") => format!("{body})"),
        s if s.ends_with("DbPeriod") => format!("{body}．"),
        s if s.ends_with("Minus") => format!("{body}-"),
        s if s.ends_with("Plain") => body,
        _ => format!("{body}."),
    }
}

fn spacing(value: Option<&TextSpacing>, natural: f32, default: f32) -> f32 {
    match value {
        Some(TextSpacing::Points(p)) => *p as f32 / 100.,
        Some(TextSpacing::Percent(p)) => natural * (*p as f32 / 100000.),
        None => default,
    }
}

fn rect_path(x: f32, y: f32, w: f32, h: f32) -> Vec<PathCmd> {
    use PathCmd::*;
    vec![
        MoveTo(x, y),
        LineTo(x + w, y),
        LineTo(x + w, y + h),
        LineTo(x, y + h),
        Close,
    ]
}

fn stroke(path: Vec<PathCmd>, color: Color, width_pt: f32, dash: Option<Vec<f32>>) -> SceneOp {
    SceneOp::StrokePath {
        path,
        color,
        width_pt,
        dash,
        cap: StrokeCap::Butt,
        join: StrokeJoin::Round,
    }
}

/// Rotation by `deg` (clockwise on the page) about `center`.
fn rotation(deg: f32, [cx, cy]: [f32; 2]) -> SceneAffine {
    let (s, c) = deg.to_radians().sin_cos();
    [c, s, -s, c, cx - c * cx + s * cy, cy - s * cx - c * cy]
}

/// `a` after `b`.
fn concat(a: SceneAffine, b: SceneAffine) -> SceneAffine {
    [
        a[0] * b[0] + a[2] * b[1],
        a[1] * b[0] + a[3] * b[1],
        a[0] * b[2] + a[2] * b[3],
        a[1] * b[2] + a[3] * b[3],
        a[0] * b[4] + a[2] * b[5] + a[4],
        a[1] * b[4] + a[3] * b[5] + a[5],
    ]
}

/// Glyph outlines in points, Y down, for outlined text and text effects.
fn glyph_outline(fonts: &FontSystem, run: &ShapedTextRun) -> Vec<PathCmd> {
    struct Pen {
        path: Vec<PathCmd>,
        at: [f32; 2],
    }
    impl Pen {
        fn p(&self, x: f32, y: f32) -> (f32, f32) {
            (self.at[0] + x, self.at[1] - y)
        }
    }
    impl OutlinePen for Pen {
        fn move_to(&mut self, x: f32, y: f32) {
            let (x, y) = self.p(x, y);
            self.path.push(PathCmd::MoveTo(x, y));
        }
        fn line_to(&mut self, x: f32, y: f32) {
            let (x, y) = self.p(x, y);
            self.path.push(PathCmd::LineTo(x, y));
        }
        fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
            let ((a, b), (x, y)) = (self.p(cx0, cy0), self.p(x, y));
            self.path.push(PathCmd::QuadTo(a, b, x, y));
        }
        fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
            let ((a, b), (c, d), (x, y)) = (self.p(cx0, cy0), self.p(cx1, cy1), self.p(x, y));
            self.path.push(PathCmd::CubicTo(a, b, c, d, x, y));
        }
        fn close(&mut self) {
            self.path.push(PathCmd::Close);
        }
    }
    let mut pen = Pen {
        path: vec![],
        at: [0.; 2],
    };
    fonts.db().with_face_data(run.font_id, |bytes, index| {
        let Ok(font) = FontRef::from_index(bytes, index) else {
            return;
        };
        let outlines = font.outline_glyphs();
        for g in &run.glyphs {
            let Some(glyph) = outlines.get(GlyphId::new(u32::from(g.glyph_id))) else {
                continue;
            };
            pen.at = [
                run.baseline[0] + g.x + g.font_size * g.x_offset,
                run.baseline[1] + g.y - g.font_size * g.y_offset,
            ];
            let settings = DrawSettings::unhinted(Size::new(g.font_size), LocationRef::default());
            let _ = glyph.draw(settings, &mut pen);
        }
    });
    pen.path
}

/// What a run looks like besides its glyphs.
#[derive(Clone, Default)]
struct Look<'a> {
    color: Color,
    /// `u`: sng is drawn with the run, other styles as paths.
    underline: Option<&'a str>,
    strike: Option<&'a str>,
    highlight: Option<Color>,
    outline: Option<(Color, f32)>,
    effects: Option<&'a EffectSpec>,
    /// Baseline shift in points, up.
    rise: f32,
    lang: Option<&'a str>,
}

/// Underlines other than single, the words-only underline and the double strike.
fn decorate(out: &mut Vec<SceneOp>, look: &Look, run: &ShapedTextRun) {
    let [x0, y0] = run.baseline;
    let (size, t) = (run.size_pt, run.size_pt / 18.);
    let base = run.glyphs.iter().map(|g| g.start).min().unwrap_or(0);
    let blank = |g: &LayoutGlyph| {
        run.text
            .get(g.start - base..g.end - base)
            .is_none_or(|s| s.trim().is_empty())
    };
    let extent = |gs: &[LayoutGlyph]| {
        let l = gs.iter().map(|g| g.x).fold(f32::INFINITY, f32::min);
        (x0 + l, x0 + gs.iter().map(|g| g.x + g.w).fold(l, f32::max))
    };
    let segments: Vec<(f32, f32)> = if look.underline == Some("words") {
        run.glyphs
            .chunk_by(|a, b| blank(a) == blank(b))
            .filter(|g| !blank(&g[0]))
            .map(extent)
            .collect()
    } else {
        vec![extent(&run.glyphs)]
    };
    let line = |out: &mut Vec<SceneOp>, y: f32, w: f32, dash: Option<Vec<f32>>| {
        for &(l, r) in &segments {
            let path = vec![PathCmd::MoveTo(l, y), PathCmd::LineTo(r, y)];
            out.push(stroke(path, look.color, w, dash.clone()));
        }
    };
    if let Some(u) = look.underline.filter(|u| *u != "sng") {
        let w = if u.contains("eavy") { 2. * t } else { t };
        let y = y0 + 0.1 * size + w / 2.;
        let pattern: &[f32] = match u.trim_end_matches("Heavy") {
            "dotted" => &[1., 2.],
            "dash" => &[4., 3.],
            "dashLong" => &[8., 3.],
            "dotDash" => &[4., 2., 1., 2.],
            "dotDotDash" => &[4., 2., 1., 2., 1., 2.],
            _ => &[],
        };
        match u {
            "dbl" => {
                line(out, y, w, None);
                line(out, y + 2. * w, w, None);
            }
            "wavy" | "wavyHeavy" | "wavyDbl" => {
                let rows: &[f32] = if u == "wavyDbl" { &[0., 3.] } else { &[0.] };
                for row in rows {
                    for &(l, r) in &segments {
                        let (y, mut x, mut up) = (y + w + row * w, l, true);
                        let mut path = vec![PathCmd::MoveTo(l, y)];
                        while x < r {
                            let nx = (x + 3. * w).min(r);
                            let peak = if up { y - 2. * w } else { y + 2. * w };
                            path.push(PathCmd::QuadTo((x + nx) / 2., peak, nx, y));
                            (x, up) = (nx, !up);
                        }
                        out.push(stroke(path, look.color, w, None));
                    }
                }
            }
            _ if pattern.is_empty() => line(out, y, w, None),
            _ => line(out, y, w, Some(pattern.iter().map(|v| v * w).collect())),
        }
    }
    if look.strike == Some("dblStrike") {
        let y = y0 - 0.3 * size;
        line(out, y - t, t, None);
        line(out, y + t, t, None);
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Piece {
    Text,
    /// Room before the first line, or the right-to-left mark. Never painted.
    Spacer,
    /// The paragraph's equation with this index.
    Math(usize),
}

struct Span<'a> {
    text: Cow<'a, str>,
    /// Bytes of the body the span shows: as long as `text` when shown as is.
    src: Range<usize>,
    /// Where `text` starts in the paragraph's buffer.
    buf: usize,
    attrs: Attrs<'a>,
    look: Look<'a>,
    link: Option<&'a HyperlinkAction>,
    piece: Piece,
}

fn spacer<'a>(text: &'static str, width: f32, at: usize) -> Span<'a> {
    let w = width.max(0.01);
    Span {
        text: Cow::Borrowed(text),
        src: at..at,
        buf: 0,
        attrs: Attrs::new().metrics(Metrics::new(w, w)),
        look: Look::default(),
        link: None,
        piece: Piece::Spacer,
    }
}

/// A run's resolved character properties.
struct Format<'a> {
    size: f32,
    weight: Weight,
    style: Style,
    letter_pt: f32,
    cap: TextCap,
    lang: Option<&'a str>,
    /// `a:sym`, or else the Latin face: where symbol font codes come from.
    symbols: Option<&'a str>,
    look: Look<'a>,
}

fn attrs<'a>(family: Family<'a>, f: &Format, size: f32) -> Attrs<'a> {
    Attrs::new()
        .family(family)
        .weight(f.weight)
        .style(f.style)
        .metrics(Metrics::new(size, size))
        .letter_spacing(f.letter_pt / size.max(0.01))
}

/// The glyphs of one unwrapped line and its width.
fn shape_line(fonts: &mut FontSystem, text: &str, attrs: &Attrs) -> (Vec<LayoutGlyph>, f32) {
    let size = attrs
        .metrics_opt
        .map_or(18., |m| Metrics::from(m).font_size);
    let mut buffer = Buffer::new_empty(Metrics::new(size, size));
    buffer.set_wrap(Wrap::None);
    buffer.set_text(text, attrs, Shaping::Advanced, None);
    buffer.shape_until_scroll(fonts, false);
    buffer
        .layout_runs()
        .next()
        .map_or((vec![], 0.), |l| (l.glyphs.to_vec(), l.line_w))
}

/// Everything painted for some text, in slide points.
#[derive(Default)]
struct Painted {
    runs: Vec<ShapedTextRun>,
    /// Highlights, shadows, glows and picture bullets, painted before the glyphs.
    under: Vec<SceneOp>,
    /// Styled underlines and strikes, glyph outlines and equation strokes.
    over: Vec<SceneOp>,
    links: Vec<LinkRegion>,
    missing: MissingGlyphs,
}

impl Painted {
    fn shift(&mut self, dx: f32, dy: f32) {
        for r in &mut self.runs {
            r.baseline[0] += dx;
            r.baseline[1] += dy;
        }
        for op in self.under.iter_mut().chain(&mut self.over) {
            match op {
                SceneOp::FillPath { path, .. }
                | SceneOp::StrokePath { path, .. }
                | SceneOp::EffectLayer { path, .. } => {
                    *path = translate(std::mem::take(path), dx, dy)
                }
                SceneOp::DrawImage { rect_pt, .. } => {
                    rect_pt[0] += dx;
                    rect_pt[1] += dy;
                }
                _ => {}
            }
        }
        for l in &mut self.links {
            l.rect_pt[0] += dx;
            l.rect_pt[1] += dy;
        }
    }
    fn append(&mut self, other: Painted) {
        self.runs.extend(other.runs);
        self.under.extend(other.under);
        self.over.extend(other.over);
        self.links.extend(other.links);
        self.missing.merge(&other.missing);
    }
}

/// One line, x on the page and y from its baseline.
struct Line {
    /// The first line of a paragraph.
    first: bool,
    /// Paragraph spacing above it.
    before: f32,
    above: f32,
    advance: f32,
    /// Its right end from the box's left edge.
    right: f32,
    paint: Painted,
}

/// One glyph of `run` as a run of its own on `baseline`.
fn glyph_run(
    run: &ShapedTextRun,
    g: &LayoutGlyph,
    base: usize,
    baseline: [f32; 2],
) -> ShapedTextRun {
    let (s, e) = (g.start - base, g.end - base);
    let src = run.source_byte_span.start;
    ShapedTextRun {
        baseline,
        glyphs: vec![g.clone()],
        font_id: run.font_id,
        size_pt: run.size_pt,
        color: run.color,
        bold: run.bold,
        italic: run.italic,
        underline: run.underline,
        strike: run.strike,
        source_byte_span: if run.source_byte_span.is_empty() {
            src..src
        } else {
            src + s..src + e
        },
        text: run.text.get(s..e).unwrap_or_default().into(),
    }
}

/// `eaVert` and `wordArtVert`: characters upright, top to bottom, in columns
/// from the right (or the left). Returns the runs, the columns' width and height.
fn stack(
    lines: Vec<Line>,
    [bx, by, bw, bh]: [f32; 4],
    from_right: bool,
) -> (Vec<ShapedTextRun>, f32, f32) {
    let (mut out, mut x, mut height) = (vec![], 0f32, 0f32);
    for line in lines {
        let (pitch, mut y) = (line.advance.max(1.), 0f32);
        for run in &line.paint.runs {
            let base = run.glyphs.iter().map(|g| g.start).min().unwrap_or(0);
            for g in &run.glyphs {
                let em = g.font_size;
                if y > 0. && y + em > bh {
                    (x, y) = (x + pitch, 0.);
                }
                let left = if from_right {
                    bx + bw - x - pitch
                } else {
                    bx + x
                };
                let at = [left + (pitch - g.w) / 2. - g.x, by + y + 0.88 * em];
                out.push(glyph_run(run, g, base, at));
                y += em;
                height = height.max(y);
            }
        }
        x += pitch;
    }
    (out, x, height)
}

/// `a:prstTxWarp` arches and waves: each glyph moves along the curve, upright.
fn warp(runs: Vec<ShapedTextRun>, preset: &str, [bx, _, bw, bh]: [f32; 4]) -> Vec<ShapedTextRun> {
    use std::f32::consts::PI;
    let curve: fn(f32) -> f32 = match preset {
        "textArchUp" | "textArchUpPour" | "textCircle" | "textCirclePour" => |t| -(PI * t).sin(),
        "textArchDown" | "textArchDownPour" => |t| (PI * t).sin(),
        "textWave1" => |t| (2. * PI * t).sin(),
        "textWave2" => |t| -(2. * PI * t).sin(),
        "textDoubleWave1" => |t| (4. * PI * t).sin(),
        "textWave4" => |t| -(4. * PI * t).sin(),
        _ => return runs,
    };
    let amp = 0.2 * bh;
    let mut out = vec![];
    for run in &runs {
        let base = run.glyphs.iter().map(|g| g.start).min().unwrap_or(0);
        for g in &run.glyphs {
            let t = ((run.baseline[0] + g.x + g.w / 2. - bx) / bw.max(1.)).clamp(0., 1.);
            let at = [run.baseline[0], run.baseline[1] + amp * curve(t)];
            out.push(glyph_run(run, g, base, at));
        }
    }
    out
}

/// Where and how one body is laid out.
struct Frame {
    /// The text area: the box inside the insets, turned for vertical text.
    area: [f32; 4],
    scale: f32,
    reduction: f32,
    /// The text's transform on the page, for links.
    transform: SceneAffine,
    /// Upright vertical text, its columns from the right.
    stacked: Option<bool>,
    /// Build what paints, not only the measure.
    paint: bool,
}

impl<'b> Builder<'b> {
    /// The face for text in `script`. Theme tokens resolve per script, and East
    /// Asian and complex script text follows the major fonts of a title.
    fn family<'a>(&self, styles: &[&'a TextStyle; 4], script: &str) -> Family<'a>
    where
        'b: 'a,
    {
        let latin = styles
            .iter()
            .find_map(|s| s.latin.as_deref())
            .unwrap_or("+mn-lt");
        let set = if latin.starts_with("+mj") {
            "+mj"
        } else {
            "+mn"
        };
        let (face, kind) = match script {
            "Latn" => (Some(latin), "lt"),
            "Hang" | "Jpan" | "Hans" | "Hant" => {
                (styles.iter().find_map(|s| s.ea.as_deref()), "ea")
            }
            _ => (styles.iter().find_map(|s| s.cs.as_deref()), "cs"),
        };
        let theme = &self.inherit.theme;
        let font = match face {
            Some(f) if !f.starts_with('+') => Some(f),
            Some(token) => theme.font(token, script),
            None => theme.font(&format!("{set}-{kind}"), script),
        };
        font.filter(|f| !f.is_empty())
            .map_or(Family::SansSerif, Family::Name)
    }

    /// Character properties from the first of run, paragraph, cell and list level
    /// that sets them. A link without its own fill takes the theme's hlink color.
    fn format<'a>(
        &self,
        styles: [&'a TextStyle; 4],
        scale: f32,
        link: Option<&'a HyperlinkAction>,
    ) -> Format<'a>
    where
        'b: 'a,
    {
        let mut size = styles
            .iter()
            .find_map(|s| s.size_100pt.filter(|v| *v > 0))
            .unwrap_or(1800) as f32
            / 100.
            * scale;
        let shift = styles.iter().find_map(|s| s.baseline_pct).unwrap_or(0) as f32 / 100000.;
        let rise = shift * size;
        if shift != 0. {
            size *= SCRIPT_TEXT;
        }
        let scheme = |name: &str| self.color(&ColorSpec::Scheme(name.into(), vec![]));
        let color = match styles[0].fill.as_ref() {
            Some(FillSpec::None) => Some([0; 4]),
            Some(fill) => self.ink(fill),
            None if link.is_some() => scheme("hlink"),
            None => styles[1..]
                .iter()
                .find_map(|s| s.fill.as_ref())
                .and_then(|f| self.ink(f)),
        }
        .or_else(|| scheme("tx1"))
        .unwrap_or([0, 0, 0, 255]);
        let latin = styles.iter().find_map(|s| s.latin.as_deref());
        Format {
            size,
            weight: if styles.iter().find_map(|s| s.bold).unwrap_or(false) {
                Weight::BOLD
            } else {
                Weight::NORMAL
            },
            style: if styles.iter().find_map(|s| s.italic).unwrap_or(false) {
                Style::Italic
            } else {
                Style::Normal
            },
            letter_pt: styles.iter().find_map(|s| s.spc_100pt).unwrap_or(0) as f32 / 100. * scale,
            cap: styles.iter().find_map(|s| s.cap).unwrap_or(TextCap::None),
            lang: styles.iter().find_map(|s| s.lang.as_deref()),
            symbols: styles.iter().find_map(|s| s.sym_font.as_deref()).or(latin),
            look: Look {
                color,
                underline: styles
                    .iter()
                    .find_map(|s| s.underline.as_deref())
                    .or(link.map(|_| "sng"))
                    .filter(|u| *u != "none"),
                strike: styles
                    .iter()
                    .find_map(|s| s.strike.as_deref())
                    .filter(|s| *s != "noStrike" && *s != "none"),
                highlight: styles
                    .iter()
                    .find_map(|s| s.highlight.as_ref())
                    .and_then(|c| self.color(c)),
                outline: styles
                    .iter()
                    .find_map(|s| s.outline.as_deref())
                    .and_then(|ln| Some((self.ink(&ln.fill)?, ln.width_emu.map_or(0.75, pt)))),
                effects: styles.iter().find_map(|s| s.effects.as_deref()),
                rise,
                lang: styles.iter().find_map(|s| s.lang.as_deref()),
            },
        }
    }

    /// The text of a field, or `None` to show the text saved with it.
    fn field_text(&self, run: &TextRun, hf: Option<&HeaderFooterSpec>) -> Option<String> {
        Some(match run.field.as_ref()? {
            FieldKind::SlideNum => {
                let id = self.scene.slide_id;
                let index = self.deck.slides().iter().position(|s| s.slide_id == id)?;
                (hf.and_then(|h| h.first_slide_num).unwrap_or(1) as usize + index).to_string()
            }
            FieldKind::DateTime(variant) => {
                let now = SystemTime::now().duration_since(UNIX_EPOCH);
                format_datetime(variant, now.map_or(0, |d| d.as_secs() as i64))
            }
            FieldKind::Footer => hf?.ftr_text.clone()?,
            FieldKind::Header => hf?.hdr_text.clone()?,
        })
    }

    /// Spans for `text`, split where the script, a symbol font code or small
    /// capitals change the face.
    fn push_text<'a>(
        &self,
        spans: &mut Vec<Span<'a>>,
        text: Cow<'a, str>,
        src: Range<usize>,
        styles: [&'a TextStyle; 4],
        f: &Format<'a>,
        link: Option<&'a HyperlinkAction>,
    ) where
        'b: 'a,
    {
        let verbatim = text.len() == src.len();
        let borrowed = match &text {
            Cow::Borrowed(t) => Some(*t),
            Cow::Owned(_) => None,
        };
        let mut current = text
            .chars()
            .find_map(|c| script(c, f.lang))
            .unwrap_or("Latn");
        let mut pieces: Vec<(Range<usize>, &str, Option<char>, bool)> = vec![];
        for (i, ch) in text.char_indices() {
            let script = script(ch, f.lang).unwrap_or(current);
            current = script;
            let symbol = symbol_char(f.symbols, ch);
            let small = f.cap == TextCap::Small && ch.is_lowercase();
            let end = i + ch.len_utf8();
            match pieces.last_mut() {
                Some((r, s, None, sm)) if symbol.is_none() && *s == script && *sm == small => {
                    r.end = end
                }
                _ => pieces.push((i..end, script, symbol, small)),
            }
        }
        for (r, script, symbol, small) in pieces {
            let shown: Cow<'a, str> = match (symbol, borrowed) {
                (Some(c), _) => c.to_string().into(),
                _ if f.cap == TextCap::All || small => text[r.clone()].to_uppercase().into(),
                (None, Some(t)) => Cow::Borrowed(&t[r.clone()]),
                (None, None) => text[r.clone()].to_string().into(),
            };
            let size = if small { f.size * SMALL_CAPS } else { f.size };
            let family = if symbol.is_some() {
                Family::SansSerif
            } else {
                self.family(&styles, script)
            };
            spans.push(Span {
                text: shown,
                src: if verbatim {
                    src.start + r.start..src.start + r.end
                } else {
                    src.clone()
                },
                buf: 0,
                attrs: attrs(family, f, size),
                look: f.look.clone(),
                link,
                piece: Piece::Text,
            });
        }
    }

    fn text_effects(&self, path: &[PathCmd], e: &EffectSpec, out: &mut Vec<SceneOp>) {
        if let Some(s) = &e.outer_shadow {
            if let Some(color) = self.color(&s.color) {
                let (sin, cos) = (s.direction_60k as f32 / 60000.).to_radians().sin_cos();
                let d = pt(s.distance_emu);
                out.push(SceneOp::EffectLayer {
                    path: path.to_vec(),
                    effect: SceneEffect::OuterShadow {
                        color,
                        blur_pt: pt(s.blur_emu),
                        offset: [d * cos, d * sin],
                    },
                });
            }
        }
        if let Some(g) = &e.glow {
            if let Some(color) = self.color(&g.color) {
                out.push(SceneOp::EffectLayer {
                    path: path.to_vec(),
                    effect: SceneEffect::Glow {
                        color,
                        radius_pt: pt(g.radius_emu),
                    },
                });
            }
        }
    }

    /// Paint a text body. `style` sits between the paragraph and its list level:
    /// a table cell's text style, or a shape's `a:fontRef`.
    pub(super) fn text(
        &mut self,
        shape_id: u32,
        body: &TextBody,
        rect: [f32; 4],
        transform: SceneAffine,
        style: Option<&TextStyle>,
        in_table: bool,
    ) {
        let Some(l) = self.layout(shape_id, body, rect, Some(transform), style, in_table) else {
            return;
        };
        let m = l.measure;
        let overflow_pt = m.height_pt - l.box_pt[3];
        if m.overflow && !self.is_master_decor && overflow_pt > 0.05 {
            self.scene.overflows.push(TextOverflowInfo {
                shape_id,
                box_height_pt: l.box_pt[3],
                content_height_pt: m.height_pt,
                overflow_pt,
            });
        }
        let Painted {
            runs,
            under,
            over,
            links,
            missing,
        } = l.paint;
        self.scene.links.extend(links);
        self.scene.missing_glyphs.merge(&missing);
        let ops = &mut self.scene.ops;
        ops.extend(l.transform.map(SceneOp::PushTransform));
        ops.extend(under);
        ops.push(SceneOp::DrawText {
            shape_id,
            box_pt: l.box_pt,
            runs,
            measure: m,
        });
        ops.extend(over);
        ops.extend(l.transform.map(|_| SceneOp::PopTransform));
    }

    /// Whether text can be shaped, which panics without any face. If not, the build fails.
    fn has_fonts(&mut self) -> bool {
        let any = !self.fonts.db().is_empty();
        self.scene.missing_glyphs.no_fonts |= !any;
        any
    }

    /// The size `text` would lay the body out at, without painting it.
    pub(super) fn measure_text_box(
        &mut self,
        shape_id: u32,
        body: &TextBody,
        rect: [f32; 4],
        style: Option<&TextStyle>,
        in_table: bool,
    ) -> TextBoxMeasure {
        self.layout(shape_id, body, rect, None, style, in_table)
            .map(|l| l.measure)
            .unwrap_or_default()
    }

    /// Insets, vertical text, `bodyPr@rot` and autofit around [Self::lay]. Without a
    /// transform only the measure is built.
    fn layout(
        &mut self,
        shape_id: u32,
        body: &TextBody,
        [x, y, w, h]: [f32; 4],
        transform: Option<SceneAffine>,
        cell: Option<&TextStyle>,
        in_table: bool,
    ) -> Option<TextLayout> {
        if !body
            .paragraphs
            .iter()
            .flat_map(|p| &p.runs)
            .any(|r| !r.text.trim().is_empty() || r.equation.is_some())
        {
            return None;
        }
        if !self.has_fonts() {
            return None;
        }
        let props = &body.props;
        let (left, top) = (
            pt(props.left_inset.unwrap_or(91440)),
            pt(props.top_inset.unwrap_or(45720)),
        );
        let width = (w - left - pt(props.right_inset.unwrap_or(91440))).max(0.);
        let height = (h - top - pt(props.bottom_inset.unwrap_or(45720))).max(0.);
        let center = [x + left + width / 2., y + top + height / 2.];
        let (turn, stacked) = match props.vertical.as_deref() {
            Some("vert" | "mongolianVert") => (90., None),
            Some("vert270") => (270., None),
            Some("eaVert" | "wordArtVertRtl") => (0., Some(true)),
            Some("wordArtVert") => (0., Some(false)),
            _ => (0., None),
        };
        let angle = turn + props.rot_60k.unwrap_or(0) as f32 / 60000.;
        let area = if turn == 0. {
            [x + left, y + top, width, height]
        } else {
            [
                center[0] - height / 2.,
                center[1] - width / 2.,
                height,
                width,
            ]
        };
        let rot = (angle % 360. != 0.).then(|| rotation(angle, center));
        let (scale, reduction) = match props.autofit {
            Some(AutofitMode::Normal {
                font_scale_pct,
                ln_spc_reduction_pct,
            }) => (
                if font_scale_pct > 0 {
                    font_scale_pct as f32 / 100000.
                } else {
                    1.
                },
                (1. - ln_spc_reduction_pct as f32 / 100000.).clamp(0.1, 1.),
            ),
            _ => (1., 1.),
        };
        let paint = transform.is_some();
        let transform = transform.unwrap_or([1., 0., 0., 1., 0., 0.]);
        let mut frame = Frame {
            area,
            scale,
            reduction,
            transform: rot.map_or(transform, |r| concat(transform, r)),
            stacked,
            paint,
        };
        let mut l = self.lay(shape_id, body, cell, in_table, &frame);
        // normAutofit: the largest scale below the saved one that fits. A box
        // nothing legible fits keeps its saved scale and reports the overflow.
        // Trials only measure; the chosen scale paints once.
        if l.measure.overflow && matches!(props.autofit, Some(AutofitMode::Normal { .. })) {
            let (mut lo, mut hi) = (MIN_AUTOFIT.min(scale), scale);
            (frame.scale, frame.paint) = (lo, false);
            let smallest = self.lay(shape_id, body, cell, in_table, &frame);
            if !smallest.measure.overflow {
                l = smallest;
                for _ in 0..6 {
                    frame.scale = (lo + hi) / 2.;
                    let next = self.lay(shape_id, body, cell, in_table, &frame);
                    if next.measure.overflow {
                        hi = frame.scale;
                    } else {
                        (lo, l) = (frame.scale, next);
                    }
                }
                if paint {
                    (frame.scale, frame.paint) = (lo, true);
                    l = self.lay(shape_id, body, cell, in_table, &frame);
                }
            }
        }
        l.transform = rot;
        Some(l)
    }

    fn lay(
        &mut self,
        shape_id: u32,
        body: &TextBody,
        cell: Option<&TextStyle>,
        in_table: bool,
        frame: &Frame,
    ) -> TextLayout {
        let &Frame {
            area: [bx, by, bw, bh],
            scale,
            reduction,
            transform,
            stacked,
            paint: draw,
        } = frame;
        // Upright vertical text measures its painted runs.
        let draw = draw || stacked.is_some();
        let props = &body.props;
        // Slide shape IDs say nothing about decorations from other parts, and
        // table cells take no placeholder lists.
        let cascade = if self.is_master_decor || in_table {
            &self.inherit.default_style
        } else {
            self.inherit
                .placeholders
                .iter()
                .find(|p| p.shape_id == shape_id)
                .map(|p| &p.styles)
                .or_else(|| self.lists.get(&shape_id))
                .unwrap_or(&self.inherit.default_style)
        }
        .clone();
        let cell = cell.unwrap_or(&EMPTY);
        let hf = body
            .paragraphs
            .iter()
            .flat_map(|p| &p.runs)
            .any(|r| r.field.is_some())
            .then(|| self.deck.header_footer(Some(self.scene.slide_id)).ok())
            .flatten();
        let cols = props.num_col.unwrap_or(1).clamp(1, 16) as usize;
        let gap = pt(props.spc_col_emu.unwrap_or(0));
        let col_w = ((bw - gap * (cols - 1) as f32) / cols as f32).max(0.);
        let mut metrics = HashMap::new();
        let mut numbering: [Option<(&str, u32, u32)>; 9] = Default::default();
        let mut lines: Vec<Line> = vec![];
        let (mut offset, mut after) = (0, 0f32);
        for (pi, para) in body.paragraphs.iter().enumerate() {
            let level = usize::from(para.level).min(8);
            let base = &cascade.levels[level];
            let p = &para.style;
            let visible = para
                .runs
                .iter()
                .any(|r| !r.line_break && (!r.text.is_empty() || r.equation.is_some()));
            let first = para.runs.iter().find(|r| !r.line_break).map(|r| &r.style);
            // An empty paragraph is as tall as its end mark.
            let lead = if visible {
                first
            } else {
                para.end_para_rpr.as_deref().or(first)
            }
            .unwrap_or(&EMPTY);
            let lead_styles = [lead, p, cell, base];
            let lead_fmt = self.format(lead_styles, scale, None);
            let margin = pt(p.margin_left.or(base.margin_left).unwrap_or_default());
            let indent = pt(p.indent.or(base.indent).unwrap_or_default());
            let rtl = p.rtl.or(base.rtl).unwrap_or(false);
            let align = match (p.align.as_ref().or(base.align.as_ref()), rtl) {
                (Some(TextAlign::Center), _) => Align::Center,
                (Some(TextAlign::Right), _) | (None, true) => Align::Right,
                (Some(TextAlign::Justified | TextAlign::Distributed), _) => Align::Justified,
                _ => Align::Left,
            };
            let from_start = align == Align::Justified || (align == Align::Right) == rtl;

            // Bullets and numbering. Numbers continue a list at this level until a
            // paragraph without one; a different scheme or start restarts it.
            // A paragraph's own bullet, a picture included, replaces its level's.
            let (spec, blip) = if p.bullet.is_some() || p.bu_blip_part.is_some() {
                (p.bullet.as_ref(), p.bu_blip_part.as_deref())
            } else if in_table {
                (None, None)
            } else {
                (base.bullet.as_ref(), base.bu_blip_part.as_deref())
            };
            let mut label = None;
            if visible {
                numbering[level + 1..].fill(None);
                numbering[level] = match spec {
                    Some(BulletSpec::AutoNum { scheme, start_at }) => {
                        let (start, n) = match numbering[level] {
                            Some((s, start, n))
                                if s == scheme && (*start_at == start || *start_at == 1) =>
                            {
                                (start, n + 1)
                            }
                            _ => (*start_at, *start_at),
                        };
                        label = Some(autonum(scheme, n, lead_fmt.lang));
                        Some((scheme.as_str(), start, n))
                    }
                    Some(BulletSpec::Char(c)) => {
                        label = Some(c.clone());
                        None
                    }
                    None if blip.is_some() => {
                        label = Some(String::new());
                        None
                    }
                    _ => None,
                };
            }
            let bullet = label.filter(|_| stacked.is_none()).map(|label| {
                let font = p.bullet_font.as_deref().or(base.bullet_font.as_deref());
                let mapped = matches!(spec, Some(BulletSpec::Char(_)))
                    .then(|| label.chars().next().and_then(|c| symbol_char(font, c)))
                    .flatten();
                let text = format!("{} ", mapped.map_or(label, String::from));
                let size = match (
                    p.bu_sz_pts.or(base.bu_sz_pts),
                    p.bu_sz_pct.or(base.bu_sz_pct),
                ) {
                    (Some(v), _) => v as f32 / 100. * scale,
                    (_, Some(v)) => lead_fmt.size * v as f32 / 100000.,
                    _ => lead_fmt.size,
                };
                let family = match font {
                    _ if mapped.is_some() => Family::SansSerif,
                    Some(f) if f.starts_with('+') => self
                        .inherit
                        .theme
                        .font(f, "Latn")
                        .map_or(Family::SansSerif, Family::Name),
                    Some(f) => Family::Name(f),
                    None => self.family(&lead_styles, "Latn"),
                };
                let color = p
                    .bu_clr
                    .as_ref()
                    .or(base.bu_clr.as_ref())
                    .and_then(|c| self.color(c))
                    .unwrap_or(lead_fmt.look.color);
                let attrs = Attrs::new()
                    .family(family)
                    .weight(lead_fmt.weight)
                    .metrics(Metrics::new(size, size));
                let (glyphs, width) = if blip.is_some() {
                    (vec![], 1.25 * size)
                } else {
                    shape_line(self.fonts, &text, &attrs)
                };
                (text, glyphs, width, size, color, blip, family)
            });

            // Line 0 starts after the bullet, at marL + indent without one. Room on
            // its left is an em space as wide as the room, so wrapping sees it.
            let bullet_w = bullet.as_ref().map_or(0., |b| b.2);
            let room = match bullet {
                Some(_) if from_start => (indent + bullet_w).max(0.),
                Some(_) => bullet_w,
                None => indent,
            };
            let first_shift = if room < 0. {
                let part = match align {
                    _ if from_start => 1.,
                    Align::Center => 0.5,
                    _ => 0.,
                };
                (if rtl { -room } else { room }) * part
            } else {
                0.
            };
            let region_x = if rtl { bx } else { bx + margin };
            let region_w = (col_w - margin).max(0.);

            let mut spans = vec![];
            let mut eqs: Vec<MathLayout> = vec![];
            if rtl {
                spans.push(spacer("\u{200F}", lead_fmt.size, offset));
            }
            let spacer_at = (room > 0.).then(|| {
                spans.push(spacer(MATH_SLOT, room, offset));
                spans.len() - 1
            });
            let mut src = offset;
            for run in &para.runs {
                let range = src..src + run.text.len();
                src = range.end;
                let styles = [&run.style, p, cell, base];
                let link = run.hyperlink.as_ref();
                let f = self.format(styles, scale, link);
                if run.line_break {
                    spans.push(Span {
                        text: Cow::Borrowed("\n"),
                        src: range,
                        buf: 0,
                        attrs: attrs(Family::SansSerif, &f, f.size),
                        look: f.look,
                        link: None,
                        piece: Piece::Text,
                    });
                } else if let Some(node) = &run.equation {
                    let a = attrs(self.family(&styles, "Latn"), &f, f.size);
                    let eq = layout_omml(node, f.size, self.fonts, &a);
                    let w = eq.width.max(0.01);
                    spans.push(Span {
                        text: Cow::Borrowed(MATH_SLOT),
                        src: range,
                        buf: 0,
                        attrs: Attrs::new().metrics(Metrics::new(w, w)),
                        look: f.look,
                        link,
                        piece: Piece::Math(eqs.len()),
                    });
                    eqs.push(eq);
                } else {
                    let text = self
                        .field_text(run, hf.as_ref())
                        .map_or(Cow::Borrowed(run.text.as_str()), Cow::Owned);
                    self.push_text(&mut spans, text, range, styles, &f, link);
                }
            }
            let mut at = 0;
            for s in &mut spans {
                s.buf = at;
                at += s.text.len();
            }
            let defaults = attrs(self.family(&lead_styles, "Latn"), &lead_fmt, lead_fmt.size);
            let size = lead_fmt.size;
            let mut buffer = Buffer::new_empty(Metrics::new(size, size));
            buffer.set_size(stacked.is_none().then_some(region_w), None);
            buffer.set_wrap(if props.wrap == Some(false) || stacked.is_some() {
                Wrap::None
            } else {
                Wrap::WordOrGlyph
            });
            buffer.set_rich_text(
                spans
                    .iter()
                    .enumerate()
                    .map(|(i, s)| (s.text.as_ref(), s.attrs.clone().metadata(i))),
                &defaults,
                Shaping::Advanced,
                Some(align),
            );
            buffer.shape_until_scroll(self.fonts, false);
            let mut line_offsets = vec![0];
            for line in &buffer.lines {
                line_offsets.push(
                    line_offsets.last().unwrap() + line.text().len() + line.ending().as_str().len(),
                );
            }

            let mut last_natural = 0.;
            for (li, line) in buffer.layout_runs().enumerate() {
                let (mut above, mut below) = (0f32, 0f32);
                let mut measure = |above: &mut f32, below: &mut f32, id, size: f32, rise: f32| {
                    if let Some((a, d)) = extent(self.fonts, &mut metrics, id, size) {
                        *above = above.max(a + rise);
                        *below = below.max(d - rise);
                    }
                };
                for g in line.glyphs {
                    let span = &spans[g.metadata];
                    match span.piece {
                        Piece::Text => measure(
                            &mut above,
                            &mut below,
                            g.font_id,
                            g.font_size,
                            span.look.rise,
                        ),
                        Piece::Math(i) => {
                            above = above.max(eqs[i].ascent);
                            below = below.max(eqs[i].descent);
                        }
                        Piece::Spacer => {}
                    }
                }
                if li == 0 {
                    if let Some((_, glyphs, _, size, ..)) = &bullet {
                        for g in glyphs {
                            measure(&mut above, &mut below, g.font_id, g.font_size, 0.);
                        }
                        above = above.max(0.8 * size);
                    }
                }
                if above + below == 0. {
                    if let Some(id) = self.fonts.db().query(&fontdb::Query {
                        families: &[defaults.family],
                        weight: defaults.weight,
                        style: defaults.style,
                        stretch: defaults.stretch,
                    }) {
                        measure(&mut above, &mut below, id, size, 0.);
                    }
                }
                if above + below == 0. {
                    above = line.line_y - line.line_top;
                    below = line.line_height - above;
                }
                let natural = above + below;
                last_natural = natural;
                let line_spacing = p.line_spacing.as_ref().or(base.line_spacing.as_ref());
                let advance = spacing(line_spacing, natural, natural) * reduction;
                let before = if li > 0 {
                    0.
                } else if pi == 0 {
                    after
                } else {
                    let space = p.space_before.as_ref().or(base.space_before.as_ref());
                    after + spacing(space, natural, 0.)
                };
                let x0 = region_x + if li == 0 { first_shift } else { 0. };
                let mut paint = Painted::default();
                let mut spacer_x = None;
                for glyphs in line
                    .glyphs
                    .chunk_by(|a, b| a.metadata == b.metadata && a.font_id == b.font_id)
                    .filter(|_| draw)
                {
                    let g0 = &glyphs[0];
                    let span = &spans[g0.metadata];
                    let color = span.look.color;
                    match span.piece {
                        Piece::Spacer => {
                            if Some(g0.metadata) == spacer_at {
                                spacer_x = Some(x0 + g0.x);
                            }
                            continue;
                        }
                        Piece::Math(i) => {
                            let (ox, at) = (x0 + g0.x, span.src.start);
                            for r in &eqs[i].runs {
                                let base = r.glyphs.iter().map(|g| g.start).min().unwrap_or(0);
                                let line = (r.text.as_str(), base);
                                paint.missing.add(line, &r.glyphs, span.attrs.family, None);
                                paint.runs.push(ShapedTextRun {
                                    baseline: [ox + r.origin[0], r.origin[1]],
                                    glyphs: r.glyphs.clone(),
                                    font_id: r.font_id,
                                    size_pt: r.size_pt,
                                    color,
                                    bold: false,
                                    italic: false,
                                    underline: false,
                                    strike: false,
                                    source_byte_span: at..at,
                                    text: r.text.clone(),
                                });
                            }
                            for (path, w) in &eqs[i].strokes {
                                paint.over.push(stroke(
                                    translate(path.clone(), ox, 0.),
                                    color,
                                    *w,
                                    None,
                                ));
                            }
                            continue;
                        }
                        Piece::Text => {}
                    }
                    let look = &span.look;
                    (paint.missing).add((line.text, 0), glyphs, span.attrs.family, look.lang);
                    let start = glyphs.iter().map(|g| g.start).min().unwrap();
                    let end = glyphs.iter().map(|g| g.end).max().unwrap();
                    let into_span =
                        |n: usize| (line_offsets[line.line_i] + n).saturating_sub(span.buf);
                    let source = if span.text.len() == span.src.len() {
                        span.src.start + into_span(start)..span.src.start + into_span(end)
                    } else {
                        span.src.clone()
                    };
                    let run = ShapedTextRun {
                        baseline: [x0, -span.look.rise],
                        glyphs: glyphs.to_vec(),
                        font_id: g0.font_id,
                        size_pt: g0.font_size,
                        color,
                        bold: span.attrs.weight >= Weight::BOLD,
                        italic: span.attrs.style == Style::Italic,
                        underline: span.look.underline == Some("sng"),
                        strike: span.look.strike == Some("sngStrike"),
                        source_byte_span: source,
                        text: line.text[start..end].into(),
                    };
                    let left = x0 + glyphs.iter().map(|g| g.x).fold(f32::INFINITY, f32::min);
                    let right = x0 + glyphs.iter().map(|g| g.x + g.w).fold(left - x0, f32::max);
                    if let Some(c) = span.look.highlight {
                        paint.under.push(SceneOp::FillPath {
                            path: rect_path(left, -above, right - left, natural),
                            fill: SceneFill::Solid(c),
                            even_odd: false,
                        });
                    }
                    if span.look.outline.is_some() || span.look.effects.is_some() {
                        let path = glyph_outline(self.fonts, &run);
                        if let Some(e) = span.look.effects {
                            self.text_effects(&path, e, &mut paint.under);
                        }
                        if let Some((c, w)) = span.look.outline {
                            paint.over.push(stroke(path, c, w, None));
                        }
                    }
                    decorate(&mut paint.over, &span.look, &run);
                    if let Some(target) = span.link {
                        paint.links.push(LinkRegion {
                            rect_pt: [left, -above, right - left, advance],
                            transform,
                            target: target.clone(),
                        });
                    }
                    paint.runs.push(run);
                }
                if li == 0 && draw {
                    if let Some((text, glyphs, width, size, color, blip, family)) = &bullet {
                        let x = match spacer_x {
                            Some(x) if !from_start => x,
                            _ if rtl => bx + col_w - margin - indent - width,
                            _ => bx + margin + indent,
                        };
                        if let Some(part) = blip {
                            paint.under.push(SceneOp::DrawImage {
                                media_part: (*part).into(),
                                rect_pt: [x, -0.8 * size, *size, *size],
                                src_crop: None,
                                opacity: 1.,
                                effects: ImageEffects::default(),
                            });
                        }
                        let runs = glyphs.chunk_by(|a, b| a.font_id == b.font_id).map(|g| {
                            let start = g.iter().map(|g| g.start).min().unwrap();
                            let end = g.iter().map(|g| g.end).max().unwrap();
                            ShapedTextRun {
                                baseline: [x, 0.],
                                glyphs: g.to_vec(),
                                font_id: g[0].font_id,
                                size_pt: g[0].font_size,
                                color: *color,
                                bold: lead_fmt.weight >= Weight::BOLD,
                                italic: false,
                                underline: false,
                                strike: false,
                                source_byte_span: offset..offset,
                                text: text[start..end].into(),
                            }
                        });
                        paint.runs.splice(0..0, runs);
                        (paint.missing).add((text, 0), glyphs, *family, lead_fmt.lang);
                    }
                }
                lines.push(Line {
                    first: li == 0,
                    before,
                    above,
                    advance,
                    right: x0 - bx + line.line_w,
                    paint,
                });
            }
            after = spacing(
                p.space_after.as_ref().or(base.space_after.as_ref()),
                last_natural,
                0.,
            );
            offset = src + 1;
        }

        let mut paint = Painted::default();
        let (mut widest, mut height) = (0f32, 0f32);
        if let Some(from_right) = stacked {
            lines
                .iter()
                .for_each(|l| paint.missing.merge(&l.paint.missing));
            let (runs, w, h) = stack(lines, [bx, by, bw, bh], from_right);
            (paint.runs, widest, height) = (runs, w, h);
        } else {
            // Justified spreads spare height between paragraphs, distributed between lines.
            let total = lines.iter().map(|l| l.before + l.advance).sum::<f32>() + after;
            let gaps = match props.anchor {
                Some(TextAnchor::Justified) => lines.iter().filter(|l| l.first).count(),
                Some(TextAnchor::Distributed) => lines.len(),
                _ => 0,
            }
            .saturating_sub(1);
            let spread = if cols == 1 && gaps > 0 && total < bh {
                (bh - total) / gaps as f32
            } else {
                0.
            };
            let distributed = props.anchor == Some(TextAnchor::Distributed);
            let (mut col, mut y) = (0, 0f32);
            for (i, mut line) in lines.into_iter().enumerate() {
                let mut before = line.before;
                if i > 0 && (distributed || line.first) {
                    before += spread;
                }
                if col + 1 < cols && y > 0. && y + before + line.advance > bh {
                    (col, y, before) = (col + 1, 0., 0.);
                }
                y += before;
                let dx = col as f32 * (col_w + gap);
                line.paint.shift(dx, by + y + line.above);
                paint.append(line.paint);
                widest = widest.max(dx + line.right);
                y += line.advance;
                height = height.max(y);
            }
            height = height.max(y + after);
            let dy = match props.anchor {
                Some(TextAnchor::Center) => (bh - height) / 2.,
                Some(TextAnchor::Bottom) => bh - height,
                Some(TextAnchor::Distributed) if gaps == 0 => (bh - height) / 2.,
                _ => 0.,
            };
            paint.shift(0., dy);
            if let Some(preset) = props.wordart_warp.as_deref() {
                paint.runs = warp(std::mem::take(&mut paint.runs), preset, [bx, by, bw, bh]);
            }
        }
        TextLayout {
            box_pt: [bx, by, bw, bh],
            paint,
            measure: TextBoxMeasure {
                width_pt: widest,
                height_pt: height,
                overflow: props.autofit != Some(AutofitMode::Shape) && height > bh,
            },
            transform: None,
        }
    }

    pub(super) fn label(
        &mut self,
        shape_id: u32,
        text: &str,
        box_pt: [f32; 4],
        size: f32,
        color: Color,
    ) {
        if !self.has_fonts() {
            return;
        }
        let mut buffer = Buffer::new_empty(Metrics::new(size, size));
        buffer.set_wrap(Wrap::None);
        buffer.set_size(Some(box_pt[2]), None);
        buffer.set_text(text, &Attrs::new(), Shaping::Advanced, Some(Align::Center));
        buffer.shape_until_scroll(self.fonts, false);
        let mut runs = vec![];
        let mut width_pt = 0f32;
        for line in buffer.layout_runs() {
            width_pt = width_pt.max(line.line_w);
            let missing = &mut self.scene.missing_glyphs;
            missing.add((line.text, 0), line.glyphs, Family::SansSerif, None);
            for group in line.glyphs.chunk_by(|a, b| a.font_id == b.font_id) {
                let start = group.iter().map(|g| g.start).min().unwrap();
                let end = group.iter().map(|g| g.end).max().unwrap();
                runs.push(ShapedTextRun {
                    baseline: [box_pt[0], box_pt[1] + (box_pt[3] - size) / 2. + line.line_y],
                    glyphs: group.to_vec(),
                    font_id: group[0].font_id,
                    size_pt: size,
                    color,
                    bold: false,
                    italic: false,
                    underline: false,
                    strike: false,
                    source_byte_span: start..end,
                    text: line.text[start..end].into(),
                });
            }
        }
        self.scene.ops.push(SceneOp::DrawText {
            shape_id,
            box_pt,
            runs,
            measure: TextBoxMeasure {
                width_pt,
                height_pt: size,
                overflow: false,
            },
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn embedding_rights() {
        assert!(permits_subset(0));
        for flag in [2, 0x100, 0x200] {
            assert!(!permits_subset(flag));
        }
    }
    #[test]
    fn numbering() {
        assert_eq!(autonum("alphaLcParenR", 27, None), "aa)");
        assert_eq!(autonum("romanUcPeriod", 14, None), "XIV.");
        assert_eq!(autonum("arabicParenBoth", 4, None), "(4)");
    }

    #[test]
    fn han_script_follows_the_language_in_any_case() {
        let cases = [
            (Some("JA-jp"), "Jpan"),
            (Some("ko-KR"), "Hang"),
            (Some("zh-Hant"), "Hant"),
            (Some("ZH-tw"), "Hant"),
            (Some("zh-CN"), "Hans"),
            (Some("j"), "Hans"),
            (None, "Hans"),
        ];
        for (lang, want) in cases {
            assert_eq!(script('漢', lang), Some(want), "{lang:?}");
        }
    }

    #[test]
    fn inspecting_reports_decode_errors_of_known_families() {
        const FAMILY: &str = "Inspect Probe";
        const PRESENTATION: &str = "ppt/presentation.xml";
        const REL_FONT: &str =
            "http://schemas.openxmlformats.org/officeDocument/2006/relationships/font";
        let d = super::super::scene::tests::deck("", |w| {
            w.stage("ppt/fonts/font1.fntdata", b"not a font".to_vec());
            w.ensure_ct_override("ppt/fonts/font1.fntdata", "application/x-fontdata")
                .unwrap();
            let rid = w
                .ensure_rel(PRESENTATION, REL_FONT, "fonts/font1.fntdata", false)
                .unwrap();
            let mut xml = w.read_utf8(PRESENTATION).unwrap();
            let at = xml.find("<p:notesSz").unwrap();
            let end = at + xml[at..].find("/>").unwrap() + 2;
            let list = format!(
                r#"<p:embeddedFontLst><p:embeddedFont><p:font typeface="{FAMILY}"/><p:regular r:id="{rid}"/></p:embeddedFont></p:embeddedFontLst>"#
            );
            xml.insert_str(end, &list);
            w.stage(PRESENTATION, xml);
        });
        let unrecognized = Some(EmbeddedFontStatus::Unrecognized);
        let mut db = fontdb::Database::new();
        let found = load_and_inspect_embedded_fonts(&d, &mut db);
        assert_eq!(found.len(), 1);
        assert_eq!(
            (&found[0].0.status, &found[0].1),
            (&EmbeddedFontStatus::Unrecognized, &unrecognized)
        );
        db.push_face_info(fontdb::FaceInfo {
            id: fontdb::ID::dummy(),
            source: fontdb::Source::Binary(std::sync::Arc::new(Vec::<u8>::new())),
            index: 0,
            families: vec![(FAMILY.into(), fontdb::Language::English_UnitedStates)],
            post_script_name: String::new(),
            style: fontdb::Style::Normal,
            weight: fontdb::Weight::NORMAL,
            stretch: fontdb::Stretch::Normal,
            monospaced: false,
        });
        let found = load_and_inspect_embedded_fonts(&d, &mut db);
        let available = EmbeddedFontStatus::AlreadyAvailable;
        assert_eq!(
            (&found[0].0.status, &found[0].1),
            (&available, &unrecognized)
        );
        assert_eq!(load_embedded_fonts(&d, &mut db)[0].status, available);
    }
}
