//! Typography, script routing, embedded font containers, list numbering,
//! paragraph layout and Office Math layout, from slide XML to the scene.
use bitefoundry_pptx::{
    xml_util::{REL_HYPERLINK, REL_IMAGE},
    *,
};
use cosmic_text::{fontdb, Attrs, FontSystem};
use pptx_cli::render::{
    omml_layout::{layout_omml, MathLayout, MathRun, NARY_SCALE, SCRIPT_SCALE},
    text_layout::{
        autonum, decode_embedded_font, format_datetime, load_embedded_fonts, script, symbol_char,
        EmbeddedFontStatus, FontContainer,
    },
    *,
};

const SLIDE: &str = "ppt/slides/slide1.xml";
const PRESENTATION: &str = "ppt/presentation.xml";
const REL_FONT: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/font";
const OBFUSCATED: &str = "application/vnd.openxmlformats-officedocument.obfuscatedFont";
const FONTDATA: &str = "application/x-fontdata";
const FAMILY: &str = "W5 Embedded Probe";
const GUID: &str = "6C3E1B2A-9F4D-4E8B-A1C2-3D4E5F607182";
/// EOT flags (W3C EOT submission, 4.2).
const MTX: u32 = 0x4;
const XOR: u32 = 0x1000_0000;
/// The text area of [text_box], a 288 x 144 pt box, inside the default insets.
/// Text is laid out in the shape's own space.
const LEFT: f32 = 7.2;
const TOP: f32 = 3.6;
const WIDTH: f32 = 273.6;
const HEIGHT: f32 = 136.8;

fn deck(content: impl FnOnce(&mut WorkingParts<'_>) -> String) -> PptxDeck {
    let blank = PptxDeck::blank().unwrap();
    let mut parts = WorkingParts::new(blank.package());
    let shapes = content(&mut parts);
    let xml = parts
        .read_utf8(SLIDE)
        .unwrap()
        .replace("</p:spTree>", &format!("{shapes}</p:spTree>"));
    parts.stage(SLIDE, xml);
    let patch = parts.into_patch_and_replay(false).unwrap().0;
    let bytes = blank.package().save_patched_to_bytes(&patch).unwrap();
    PptxDeck::from_bytes(bytes, Default::default()).unwrap()
}

fn text_box(id: u32, body_pr: &str, paragraphs: &str) -> String {
    format!(
        r#"<p:sp><p:nvSpPr><p:cNvPr id="{id}" name="Text {id}"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="914400" y="914400"/><a:ext cx="3657600" cy="1828800"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr><p:txBody>{body_pr}<a:lstStyle/>{paragraphs}</p:txBody></p:sp>"#
    )
}

/// A run; `attrs` start with a space, `children` go inside its a:rPr.
fn run(attrs: &str, children: &str, text: &str) -> String {
    let lang = if attrs.contains("lang=") {
        ""
    } else {
        r#" lang="en-US""#
    };
    format!(r#"<a:r><a:rPr{lang}{attrs}>{children}</a:rPr><a:t>{text}</a:t></a:r>"#)
}

fn para(ppr: &str, runs: &str) -> String {
    format!("<a:p>{ppr}{runs}</a:p>")
}

fn plain(texts: &[&str]) -> String {
    texts.iter().map(|t| para("", &run("", "", t))).collect()
}

fn build(d: &PptxDeck) -> (SlideScene, FontSystem) {
    let mut fonts = FontSystem::new();
    let scene = SlideScene::build(d, 256, &mut fonts).unwrap();
    (scene, fonts)
}

/// What a shape painted under its glyphs, its glyphs, and what it painted over them.
struct Shown<'a> {
    under: &'a [SceneOp],
    runs: &'a [ShapedTextRun],
    measure: TextBoxMeasure,
    over: &'a [SceneOp],
}

fn shown(scene: &SlideScene, id: u32) -> Shown<'_> {
    let ops = &scene.ops[scene.shape_op_ranges[&id].clone()];
    let at = ops
        .iter()
        .position(|op| matches!(op, SceneOp::DrawText { .. }))
        .expect("the shape draws text");
    let SceneOp::DrawText { runs, measure, .. } = &ops[at] else {
        unreachable!()
    };
    Shown {
        under: &ops[..at],
        runs,
        measure: *measure,
        over: &ops[at + 1..],
    }
}

fn left(r: &ShapedTextRun) -> f32 {
    r.baseline[0] + r.glyphs.iter().map(|g| g.x).fold(f32::INFINITY, f32::min)
}

fn right(r: &ShapedTextRun) -> f32 {
    r.baseline[0]
        + r.glyphs
            .iter()
            .map(|g| g.x + g.w)
            .fold(f32::NEG_INFINITY, f32::max)
}

/// Bullets and numbers are generated: they show no source text.
fn is_label(r: &ShapedTextRun) -> bool {
    r.source_byte_span.is_empty()
}

/// Runs grouped by baseline, top to bottom, each line left to right.
fn lines<'a>(runs: impl IntoIterator<Item = &'a ShapedTextRun>) -> Vec<Vec<&'a ShapedTextRun>> {
    let mut out: Vec<Vec<&ShapedTextRun>> = vec![];
    for r in runs {
        match out
            .iter_mut()
            .find(|l| (l[0].baseline[1] - r.baseline[1]).abs() < 0.01)
        {
            Some(line) => line.push(r),
            None => out.push(vec![r]),
        }
    }
    for line in &mut out {
        line.sort_by(|a, b| left(a).total_cmp(&left(b)));
    }
    out.sort_by(|a, b| a[0].baseline[1].total_cmp(&b[0].baseline[1]));
    out
}

fn text_of(line: &[&ShapedTextRun]) -> String {
    line.iter().map(|r| r.text.as_str()).collect()
}

#[track_caller]
fn close(a: f32, b: f32, tolerance: f32) {
    assert!(
        (a - b).abs() <= tolerance,
        "{a} is not within {tolerance} of {b}"
    );
}

/// A stroked path: its commands, color, width and dash pattern.
type Stroke<'a> = (&'a [PathCmd], Color, f32, Option<&'a [f32]>);

fn strokes(ops: &[SceneOp]) -> Vec<Stroke<'_>> {
    ops.iter()
        .filter_map(|op| match op {
            SceneOp::StrokePath {
                path,
                color,
                width_pt,
                dash,
                ..
            } => Some((path.as_slice(), *color, *width_pt, dash.as_deref())),
            _ => None,
        })
        .collect()
}

/// The y of a horizontal two-point line.
fn flat(path: &[PathCmd]) -> Option<f32> {
    match *path {
        [PathCmd::MoveTo(_, a), PathCmd::LineTo(_, b)] if a == b => Some(a),
        _ => None,
    }
}

fn installed(fonts: &FontSystem, family: &str) -> bool {
    fonts
        .db()
        .faces()
        .any(|f| f.families.iter().any(|(name, _)| name == family))
}

fn family_of(fonts: &FontSystem, id: fontdb::ID) -> Vec<String> {
    fonts
        .db()
        .face(id)
        .map(|f| f.families.iter().map(|(n, _)| n.clone()).collect())
        .unwrap_or_default()
}

// --- Scripts and symbol fonts ---

#[test]
fn han_follows_the_run_language_and_other_scripts_their_blocks() {
    for (lang, want) in [
        (Some("ja-JP"), "Jpan"),
        (Some("zh-CN"), "Hans"),
        (Some("zh-TW"), "Hant"),
        (Some("zh-HK"), "Hant"),
        (Some("ko-KR"), "Hang"),
        (None, "Hans"),
    ] {
        assert_eq!(script('漢', lang), Some(want), "{lang:?}");
        // Fullwidth forms follow the language too.
        assert_eq!(script('Ａ', lang), Some(want), "{lang:?}");
    }
    assert_eq!(script('か', Some("zh-CN")), Some("Jpan"));
    for c in ['가', '\u{D7A3}', 'ᄀ', 'ㄱ'] {
        assert_eq!(script(c, Some("en-US")), Some("Hang"), "{c}");
    }
    assert_ne!(script('\u{D7A4}', None), Some("Hang"));
    for (c, want) in [
        ('ب', "Arab"),
        ('א', "Hebr"),
        ('ก', "Thai"),
        ('क', "Deva"),
        ('A', "Latn"),
    ] {
        assert_eq!(script(c, Some("ja-JP")), Some(want), "{c}");
    }
    for c in [' ', '7', ','] {
        assert_eq!(script(c, None), None, "{c:?} takes the script around it");
    }
}

#[test]
fn han_text_takes_the_theme_face_of_its_language() {
    let d = deck(|_| {
        let paragraphs = [("ja-JP", "漢字"), ("zh-CN", "漢字")]
            .map(|(lang, t)| para("", &run(&format!(r#" lang="{lang}""#), "", t)))
            .concat();
        text_box(10, "<a:bodyPr/>", &paragraphs)
    });
    let (scene, fonts) = build(&d);
    let shown = shown(&scene, 10);
    let lines = lines(shown.runs);
    assert_eq!(lines.len(), 2);
    // The blank theme's minor fonts: Jpan "Yu Gothic", Hans "Microsoft YaHei".
    if installed(&fonts, "Yu Gothic") && installed(&fonts, "Microsoft YaHei") {
        for (line, want) in lines.iter().zip(["Yu Gothic", "Microsoft YaHei"]) {
            let families = family_of(&fonts, line[0].font_id);
            assert!(
                families.iter().any(|f| f == want),
                "{families:?} for {want}"
            );
        }
    }
}

#[test]
fn right_to_left_paragraphs_start_at_the_right_edge_in_the_complex_script_face() {
    let arabic = run(
        r#" lang="ar-SA""#,
        r#"<a:cs typeface="Arial"/>"#,
        "مرحبا بالعالم",
    );
    let d = deck(|_| {
        text_box(10, "<a:bodyPr/>", &para(r#"<a:pPr rtl="1"/>"#, &arabic))
            + &text_box(11, "<a:bodyPr/>", &plain(&["Hello"]))
    });
    let (scene, fonts) = build(&d);
    let rtl = shown(&scene, 10);
    let end = rtl.runs.iter().map(right).fold(f32::NEG_INFINITY, f32::max);
    close(end, LEFT + WIDTH, 1.);
    let start = rtl.runs.iter().map(left).fold(f32::INFINITY, f32::min);
    assert!(start > LEFT + 20., "{start}");
    close(left(&shown(&scene, 11).runs[0]), LEFT, 0.5);
    if installed(&fonts, "Arial") {
        let families = family_of(&fonts, rtl.runs[0].font_id);
        assert!(families.iter().any(|f| f == "Arial"), "{families:?}");
    }
}

#[test]
fn symbol_font_codes_become_unicode() {
    for (font, code, want) in [
        (Some("Wingdings"), '\u{F0A7}', '▪'),
        (Some("Wingdings"), '§', '▪'),
        (Some("Wingdings"), '\u{F076}', '❖'),
        (Some("Wingdings"), 'v', '❖'),
        (Some("Wingdings"), '\u{F0D8}', '➢'),
        (Some("Wingdings"), '\u{F0FC}', '✓'),
        (Some("Wingdings"), '\u{F0A8}', '□'),
        (Some("Wingdings"), '\u{F081}', '①'),
        (Some("Symbol"), '\u{F0B7}', '•'),
        (Some("Symbol"), 'a', 'α'),
        (Some("Webdings"), '4', '▶'),
        // A private-use code in another font reads as Wingdings, then Symbol.
        (None, '\u{F0B7}', '•'),
        (Some("Arial"), '\u{F0A7}', '▪'),
    ] {
        assert_eq!(symbol_char(font, code), Some(want), "{font:?} {code:?}");
    }
    assert_eq!(symbol_char(Some("Arial"), 'a'), None);
    assert_eq!(symbol_char(Some("Wingdings"), '漢'), None);
}

// --- Embedded fonts ---

/// A TrueType font with only the tables a font database needs to name it.
fn probe_font(family: &str) -> Vec<u8> {
    let be = |v: u32| v.to_be_bytes();
    let name16: Vec<u8> = family.encode_utf16().flat_map(u16::to_be_bytes).collect();
    let mut name: Vec<u8> = [0u16, 3, 6 + 12 * 3]
        .iter()
        .flat_map(|v| v.to_be_bytes())
        .collect();
    for id in [1u16, 4, 6] {
        for v in [3u16, 1, 0x409, id, name16.len() as u16, 0] {
            name.extend(v.to_be_bytes());
        }
    }
    name.extend(&name16);
    let mut head = vec![0; 54];
    head[..4].copy_from_slice(&be(0x0001_0000));
    head[12..16].copy_from_slice(&be(0x5F0F_3CF5));
    head[18..20].copy_from_slice(&1000u16.to_be_bytes());
    let mut hhea = vec![0; 36];
    hhea[..4].copy_from_slice(&be(0x0001_0000));
    hhea[4..6].copy_from_slice(&800i16.to_be_bytes());
    hhea[6..8].copy_from_slice(&(-200i16).to_be_bytes());
    hhea[34..36].copy_from_slice(&1u16.to_be_bytes());
    let maxp = vec![0, 0, 0x50, 0, 0, 1];
    let tables = [
        (*b"head", head),
        (*b"hhea", hhea),
        (*b"maxp", maxp),
        (*b"name", name),
    ];
    let mut font = be(0x0001_0000).to_vec();
    for v in [4u16, 64, 2, 0] {
        font.extend(v.to_be_bytes());
    }
    let start = 12 + 16 * tables.len();
    let mut body: Vec<u8> = vec![];
    for (tag, data) in &tables {
        font.extend(tag);
        font.extend(be(0));
        font.extend(be((start + body.len()) as u32));
        font.extend(be(data.len() as u32));
        body.extend(data);
        body.resize(body.len().next_multiple_of(4), 0);
    }
    font.extend(body);
    font
}

/// ECMA-376 font obfuscation: the first 32 bytes masked with the GUID's bytes
/// read from the end of its string.
fn obfuscate(font: &[u8], guid: &str) -> Vec<u8> {
    let hex: Vec<u8> = guid.bytes().filter(u8::is_ascii_hexdigit).collect();
    let key: Vec<u8> = hex
        .chunks(2)
        .rev()
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect();
    let mut out = font.to_vec();
    for (i, b) in out.iter_mut().take(32).enumerate() {
        *b ^= key[i % 16];
    }
    out
}

/// An Embedded OpenType file around `font`.
fn eot(font: &[u8], flags: u32, version: u32) -> Vec<u8> {
    let data: Vec<u8> = if flags & XOR != 0 {
        font.iter().map(|b| b ^ 0x50).collect()
    } else {
        font.to_vec()
    };
    let mut h = vec![0u8; 80];
    h[4..8].copy_from_slice(&(data.len() as u32).to_le_bytes());
    h[8..12].copy_from_slice(&version.to_le_bytes());
    h[12..16].copy_from_slice(&flags.to_le_bytes());
    h[34..36].copy_from_slice(&0x504Cu16.to_le_bytes());
    let names = [
        FAMILY,
        "Regular",
        "Version 1.0",
        FAMILY,
        "https://example.org",
    ];
    let count = if version >= 0x0002_0001 { 5 } else { 4 };
    for name in &names[..count] {
        let utf16: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        h.extend([0, 0]);
        h.extend((utf16.len() as u16).to_le_bytes());
        h.extend(utf16);
    }
    if version >= 0x0002_0002 {
        // RootStringCheckSum, EUDCCodePage, Padding6, a 3-byte signature,
        // EUDCFlags and a 2-byte EUDC font.
        h.extend([0; 10]);
        h.extend(3u16.to_le_bytes());
        h.extend([1, 2, 3]);
        h.extend([0; 4]);
        h.extend(2u32.to_le_bytes());
        h.extend([9, 9]);
    }
    h.extend(&data);
    let size = h.len() as u32;
    h[..4].copy_from_slice(&size.to_le_bytes());
    h
}

fn font_part(content_type: &str, font_key: Option<&str>, bytes: Vec<u8>) -> EmbeddedFontData {
    EmbeddedFontData {
        content_type: Some(content_type.into()),
        font_key: font_key.map(Into::into),
        bytes,
    }
}

#[test]
fn embedded_font_containers_decode_or_say_why_not() {
    let font = probe_font(FAMILY);
    let sfnt = decode_embedded_font(&font_part("application/x-font-ttf", None, font.clone()));
    assert_eq!(sfnt, Ok((FontContainer::Sfnt, font.clone())));

    let masked = obfuscate(&font, GUID);
    assert_ne!(masked[..32], font[..32]);
    assert_eq!(masked[32..], font[32..]);
    let key = format!("{{{GUID}}}");
    let odttf = decode_embedded_font(&font_part(OBFUSCATED, Some(&key), masked.clone()));
    assert_eq!(odttf, Ok((FontContainer::Odttf, font.clone())));
    // The key also unmasks a part that is not labelled obfuscated.
    let odttf = decode_embedded_font(&font_part(FONTDATA, Some(GUID), masked.clone()));
    assert_eq!(odttf, Ok((FontContainer::Odttf, font.clone())));
    let wrong = decode_embedded_font(&font_part(
        OBFUSCATED,
        Some("00000000-0000-0000-0000-000000000000"),
        masked,
    ));
    assert_eq!(wrong, Err(EmbeddedFontStatus::Unrecognized));

    for version in [0x0001_0000, 0x0002_0001, 0x0002_0002] {
        for flags in [0, XOR] {
            let part = font_part(FONTDATA, None, eot(&font, flags, version));
            assert_eq!(
                decode_embedded_font(&part),
                Ok((FontContainer::Eot, font.clone())),
                "version {version:#x} flags {flags:#x}"
            );
        }
        let compressed = font_part(FONTDATA, None, eot(&font, MTX | XOR, version));
        assert_eq!(
            decode_embedded_font(&compressed),
            Err(EmbeddedFontStatus::UnsupportedMtx)
        );
    }
    let mut truncated = eot(&font, 0, 0x0002_0001);
    truncated.truncate(truncated.len() - 10);
    assert_eq!(
        decode_embedded_font(&font_part(FONTDATA, None, truncated)),
        Err(EmbeddedFontStatus::Unrecognized)
    );
    assert_eq!(
        decode_embedded_font(&font_part(FONTDATA, None, b"not a font at all".repeat(4))),
        Err(EmbeddedFontStatus::Unrecognized)
    );
}

#[test]
fn embedded_fonts_load_from_the_deck_and_report_mtx() {
    let font = probe_font(FAMILY);
    let d = deck(|w| {
        let parts = [
            (
                "regular",
                format!("fonts/{GUID}.odttf"),
                OBFUSCATED,
                obfuscate(&font, GUID),
            ),
            (
                "bold",
                "fonts/font2.fntdata".into(),
                FONTDATA,
                eot(&font, XOR, 0x0002_0002),
            ),
            (
                "italic",
                "fonts/font3.fntdata".into(),
                FONTDATA,
                eot(&font, MTX, 0x0002_0001),
            ),
        ];
        let mut list =
            format!(r#"<p:embeddedFontLst><p:embeddedFont><p:font typeface="{FAMILY}"/>"#);
        for (style, target, content_type, bytes) in parts {
            let path = format!("ppt/{target}");
            w.stage(&path, bytes);
            w.ensure_ct_override(&path, content_type).unwrap();
            let rid = w
                .ensure_rel(PRESENTATION, REL_FONT, &target, false)
                .unwrap();
            list += &format!(r#"<p:{style} r:id="{rid}"/>"#);
        }
        list += "</p:embeddedFont></p:embeddedFontLst>";
        let mut xml = w.read_utf8(PRESENTATION).unwrap();
        let at = xml.find("<p:notesSz").unwrap();
        let end = at + xml[at..].find("/>").unwrap() + 2;
        xml.insert_str(end, &list);
        w.stage(PRESENTATION, xml);
        text_box(10, "<a:bodyPr/>", &plain(&["Embedded"]))
    });
    let mut db = fontdb::Database::new();
    let report = load_embedded_fonts(&d, &mut db);
    let statuses: Vec<_> = report.iter().map(|r| r.status.clone()).collect();
    assert_eq!(
        statuses,
        [
            EmbeddedFontStatus::Loaded(FontContainer::Odttf),
            EmbeddedFontStatus::Loaded(FontContainer::Eot),
            EmbeddedFontStatus::UnsupportedMtx,
        ]
    );
    assert!(report.iter().all(|r| r.typeface == FAMILY));
    assert_eq!(report[2].part_path, "ppt/fonts/font3.fntdata");
    assert_eq!(
        db.faces()
            .filter(|f| f.families.iter().any(|(n, _)| n == FAMILY))
            .count(),
        2
    );
    // A family the database has is left alone.
    let again = load_embedded_fonts(&d, &mut db);
    assert!(again
        .iter()
        .all(|r| r.status == EmbeddedFontStatus::AlreadyAvailable));

    // Building a scene registers the deck's fonts with its font system.
    let (_, fonts) = build(&d);
    assert!(installed(&fonts, FAMILY));
}

// --- Lists ---

#[test]
fn all_41_autonumber_schemes() {
    let third = [
        ("alphaLcParenBoth", "(c)"),
        ("alphaUcParenBoth", "(C)"),
        ("alphaLcParenR", "c)"),
        ("alphaUcParenR", "C)"),
        ("alphaLcPeriod", "c."),
        ("alphaUcPeriod", "C."),
        ("arabicParenBoth", "(3)"),
        ("arabicParenR", "3)"),
        ("arabicPeriod", "3."),
        ("arabicPlain", "3"),
        ("romanLcParenBoth", "(iii)"),
        ("romanUcParenBoth", "(III)"),
        ("romanLcParenR", "iii)"),
        ("romanUcParenR", "III)"),
        ("romanLcPeriod", "iii."),
        ("romanUcPeriod", "III."),
        ("circleNumDbPlain", "③"),
        ("circleNumWdBlackPlain", "❸"),
        ("circleNumWdWhitePlain", "③"),
        ("arabicDbPeriod", "３．"),
        ("arabicDbPlain", "３"),
        ("ea1ChsPeriod", "三."),
        ("ea1ChsPlain", "三"),
        ("ea1ChtPeriod", "三."),
        ("ea1ChtPlain", "三"),
        ("ea1JpnChsDbPeriod", "三．"),
        ("ea1JpnKorPlain", "三"),
        ("ea1JpnKorPeriod", "三."),
        ("arabic1Minus", "ت-"),
        ("arabic2Minus", "ج-"),
        ("hebrew2Minus", "ג-"),
        ("thaiAlphaPeriod", "ค."),
        ("thaiAlphaParenR", "ค)"),
        ("thaiAlphaParenBoth", "(ค)"),
        ("thaiNumPeriod", "๓."),
        ("thaiNumParenR", "๓)"),
        ("thaiNumParenBoth", "(๓)"),
        ("hindiAlphaPeriod", "इ."),
        ("hindiAlpha1Period", "ग."),
        ("hindiNumPeriod", "३."),
        ("hindiNumParenR", "३)"),
    ];
    assert_eq!(third.len(), 41);
    for (scheme, want) in third {
        assert_eq!(autonum(scheme, 3, None), want, "{scheme}");
    }
    for (scheme, n, lang, want) in [
        ("circleNumDbPlain", 1, None, "①"),
        ("circleNumDbPlain", 21, None, "㉑"),
        ("circleNumWdBlackPlain", 1, None, "❶"),
        ("circleNumWdBlackPlain", 11, None, "⓫"),
        ("ea1ChsPlain", 1, None, "一"),
        ("ea1ChsPlain", 10, None, "十"),
        ("ea1JpnKorPlain", 1, Some("ko-KR"), "가"),
        ("ea1JpnKorPeriod", 3, Some("ko-KR"), "다."),
        ("romanLcPeriod", 1, None, "i."),
        ("romanUcPeriod", 1994, None, "MCMXCIV."),
        ("alphaUcPeriod", 1, None, "A."),
        ("alphaLcPeriod", 27, None, "aa."),
        ("arabicPeriod", 12, None, "12."),
        ("arabicDbPlain", 12, None, "１２"),
    ] {
        assert_eq!(autonum(scheme, n, lang), want, "{scheme} {n}");
    }
}

fn labels(runs: &[ShapedTextRun]) -> Vec<String> {
    lines(runs.iter().filter(|r| is_label(r)))
        .iter()
        .map(|l| text_of(l).trim().to_string())
        .collect()
}

#[test]
fn numbering_restarts_after_plain_paragraphs_and_at_any_start() {
    let numbered = |start: &str| {
        format!(
            r#"<a:pPr marL="342900" indent="-342900"><a:buAutoNum type="arabicPeriod"{start}/></a:pPr>"#
        )
    };
    let paragraphs = [
        numbered(""),
        numbered(""),
        "<a:pPr><a:buNone/></a:pPr>".into(),
        numbered(""),
        numbered(r#" startAt="5""#),
        numbered(r#" startAt="5""#),
        numbered(r#" startAt="2""#),
    ]
    .iter()
    .enumerate()
    .map(|(i, ppr)| para(ppr, &run(r#" sz="1000""#, "", &format!("item {i}"))))
    .collect::<String>();
    let d = deck(|_| text_box(10, "<a:bodyPr/>", &paragraphs));
    let (scene, _) = build(&d);
    assert_eq!(
        labels(shown(&scene, 10).runs),
        ["1.", "2.", "1.", "5.", "6.", "2."]
    );
}

#[test]
fn bullets_take_their_colour_size_symbol_and_picture() {
    let bullet = |extra: &str| format!(r#"<a:pPr marL="342900" indent="-342900">{extra}</a:pPr>"#);
    let d = deck(|w| {
        let mut png = tiny_skia::Pixmap::new(2, 2).unwrap();
        png.fill(tiny_skia::Color::from_rgba8(0, 0, 255, 255));
        w.stage("ppt/media/bullet.png", png.encode_png().unwrap());
        let rid = w
            .ensure_rel(SLIDE, REL_IMAGE, "../media/bullet.png", false)
            .unwrap();
        let paragraphs = [
            bullet(r#"<a:buClr><a:srgbClr val="FF0000"/></a:buClr><a:buSzPct val="50000"/><a:buFont typeface="Wingdings"/><a:buChar char="§"/>"#),
            bullet(r#"<a:buSzPts val="2400"/><a:buFont typeface="Symbol"/><a:buChar char="&#xF0B7;"/>"#),
            bullet(&format!(r#"<a:buBlip><a:blip r:embed="{rid}"/></a:buBlip>"#)),
        ]
        .iter()
        .map(|ppr| para(ppr, &run("", "", "Item")))
        .collect::<String>();
        text_box(10, "<a:bodyPr/>", &paragraphs)
    });
    let (scene, _) = build(&d);
    let shown = shown(&scene, 10);
    let bullets: Vec<_> = shown.runs.iter().filter(|r| is_label(r)).collect();
    let square = bullets.iter().find(|r| r.text.starts_with('▪')).unwrap();
    assert_eq!(square.color, [255, 0, 0, 255]);
    close(square.size_pt, 9., 0.01);
    let dot = bullets.iter().find(|r| r.text.starts_with('•')).unwrap();
    close(dot.size_pt, 24., 0.01);
    let picture = shown.under.iter().find_map(|op| match op {
        SceneOp::DrawImage {
            media_part,
            rect_pt,
            ..
        } => Some((media_part.as_str(), *rect_pt)),
        _ => None,
    });
    let (part, rect) = picture.expect("a picture bullet");
    assert_eq!(part, "ppt/media/bullet.png");
    close(rect[0], LEFT, 0.5);
    close(rect[2], 18., 0.01);
}

// --- Paragraph layout ---

#[test]
fn hanging_indent_aligns_wrapped_lines_under_the_first() {
    let long =
        "Hanging indent wraps this sentence onto a second line so that both lines can be compared";
    let d = deck(|_| {
        text_box(
            10,
            "<a:bodyPr/>",
            &para(
                r#"<a:pPr marL="457200" indent="-457200"><a:buFont typeface="Arial"/><a:buChar char="•"/></a:pPr>"#,
                &run("", "", long),
            ),
        ) + &text_box(
            11,
            "<a:bodyPr/>",
            &para(r#"<a:pPr indent="457200"/>"#, &run("", "", long)),
        )
    });
    let (scene, _) = build(&d);
    let hanging = shown(&scene, 10);
    let bullet = hanging.runs.iter().find(|r| is_label(r)).unwrap();
    close(left(bullet), LEFT, 0.5);
    let text = lines(hanging.runs.iter().filter(|r| !is_label(r)));
    assert!(text.len() >= 2);
    close(left(text[0][0]), LEFT + 36., 0.5);
    close(left(text[1][0]), LEFT + 36., 0.5);
    assert_eq!(bullet.baseline[1], text[0][0].baseline[1]);

    // A first-line indent moves line 0 only, and narrows it.
    let indented = lines(shown(&scene, 11).runs.iter());
    assert!(indented.len() >= 2);
    close(left(indented[0][0]), LEFT + 36., 0.5);
    close(left(indented[1][0]), LEFT, 0.5);
    for line in &indented {
        assert!(right(line.last().unwrap()) <= LEFT + WIDTH + 0.5);
    }
}

fn first_baselines(scene: &SlideScene, id: u32) -> Vec<f32> {
    lines(shown(scene, id).runs.iter())
        .iter()
        .map(|l| l[0].baseline[1])
        .collect()
}

#[test]
fn spacing_before_the_first_paragraph_and_extra_leading_are_not_above_it() {
    let before = r#"<a:pPr><a:spcBef><a:spcPts val="2400"/></a:spcBef></a:pPr>"#;
    let double = r#"<a:pPr><a:lnSpc><a:spcPct val="200000"/></a:lnSpc></a:pPr>"#;
    let two = |ppr: &str| {
        [
            para(ppr, &run("", "", "First")),
            para(ppr, &run("", "", "Second")),
        ]
        .concat()
    };
    let d = deck(|_| {
        [
            text_box(10, "<a:bodyPr/>", &two(before)),
            text_box(11, "<a:bodyPr/>", &two("")),
            text_box(12, "<a:bodyPr/>", &two(double)),
        ]
        .concat()
    });
    let (scene, _) = build(&d);
    let [spaced, normal, doubled] = [10, 11, 12].map(|id| first_baselines(&scene, id));
    // PowerPoint skips spcBef on the first paragraph.
    close(spaced[0], normal[0], 0.01);
    close(spaced[1] - normal[1], 24., 0.01);
    // Extra line spacing goes below the baseline.
    close(doubled[0], normal[0], 0.01);
    close(doubled[1] - doubled[0], 2. * (normal[1] - normal[0]), 0.1);
}

#[test]
fn empty_paragraphs_are_as_tall_as_their_end_mark() {
    let gap = |size: u32| {
        format!(r#"<a:p><a:endParaRPr lang="en-US" sz="{size}"/></a:p>"#) + &plain(&["After"])
    };
    let d = deck(|_| {
        text_box(10, "<a:bodyPr/>", &gap(4000)) + &text_box(11, "<a:bodyPr/>", &gap(1000))
    });
    let (scene, _) = build(&d);
    let (tall, short) = (
        first_baselines(&scene, 10)[0],
        first_baselines(&scene, 11)[0],
    );
    assert!(tall - short > 25., "{tall} vs {short}");
}

#[test]
fn fields_show_the_slide_number_and_date() {
    let field = |kind: &str, cached: &str| {
        format!(
            r#"<a:p><a:fld id="{{B6F15528-21DE-4FAA-801E-634DDDAF4B2B}}" type="{kind}"><a:rPr lang="en-US"/><a:t>{cached}</a:t></a:fld></a:p>"#
        )
    };
    let d = deck(|w| {
        let xml = w.read_utf8(PRESENTATION).unwrap().replacen(
            "<p:presentation",
            r#"<p:presentation firstSlideNum="5""#,
            1,
        );
        w.stage(PRESENTATION, xml);
        text_box(10, "<a:bodyPr/>", &field("slidenum", "‹#›"))
            + &text_box(11, "<a:bodyPr/>", &field("datetime4", "Cached date"))
    });
    let now = || {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        format_datetime("datetime4", secs)
    };
    let today = now();
    let (scene, _) = build(&d);
    let number: String = shown(&scene, 10)
        .runs
        .iter()
        .map(|r| r.text.as_str())
        .collect();
    assert_eq!(number, "5");
    let date: String = shown(&scene, 11)
        .runs
        .iter()
        .map(|r| r.text.as_str())
        .collect();
    assert!(date == today || date == now(), "{date}");

    assert_eq!(format_datetime("datetime1", 0), "1/1/1970");
    let t = 1_700_000_000; // 2023-11-14 22:13:20 UTC, a Tuesday
    assert_eq!(
        format_datetime("datetime2", t),
        "Tuesday, November 14, 2023"
    );
    assert_eq!(format_datetime("datetime4", t), "November 14, 2023");
    assert_eq!(format_datetime("datetime5", t), "14-Nov-23");
    assert_eq!(format_datetime("datetime8", t), "11/14/2023 10:13 PM");
    assert_eq!(format_datetime("datetime11", t), "22:13:20");
}

#[test]
fn links_take_the_theme_hyperlink_colour_over_the_placeholder_text_colour() {
    let d = deck(|w| {
        let rid = w
            .ensure_rel(SLIDE, REL_HYPERLINK, "https://example.org/", true)
            .unwrap();
        let link = format!(r#"<a:hlinkClick r:id="{rid}"/>"#);
        let runs = [
            run("", &link, "link"),
            run("", "", " plain"),
            run(
                "",
                &format!(r#"<a:solidFill><a:srgbClr val="00B050"/></a:solidFill>{link}"#),
                " green",
            ),
        ]
        .concat();
        format!(
            r#"<p:sp><p:nvSpPr><p:cNvPr id="20" name="Subtitle"/><p:cNvSpPr><a:spLocks noGrp="1"/></p:cNvSpPr><p:nvPr><p:ph type="subTitle" idx="1"/></p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p>{runs}</a:p></p:txBody></p:sp>"#
        )
    });
    let theme = WorkingParts::new(d.package())
        .read_utf8("ppt/theme/theme1.xml")
        .unwrap();
    let hlink = &theme[theme.find("<a:hlink>").unwrap()..];
    let at = hlink.find("val=\"").unwrap() + 5;
    let rgb = u32::from_str_radix(&hlink[at..at + 6], 16).unwrap();
    let hlink_color = [(rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8, 255];

    let (scene, _) = build(&d);
    let runs = shown(&scene, 20).runs;
    let find = |t: &str| runs.iter().find(|r| r.text.trim() == t).unwrap();
    let (link, other, green) = (find("link"), find("plain"), find("green"));
    assert_eq!(link.color, hlink_color);
    assert!(link.underline);
    assert_ne!(other.color, hlink_color);
    assert!(!other.underline);
    assert_eq!(green.color, [0, 0xB0, 0x50, 255]);
    assert_eq!(scene.links.len(), 2);
}

// --- Character formatting ---

#[test]
fn highlight_scripts_capitals_and_letter_spacing() {
    let d = deck(|_| {
        [
            text_box(
                10,
                "<a:bodyPr/>",
                &para(
                    "",
                    &[
                        run(r#" sz="2000""#, "", "Base"),
                        run(r#" sz="2000" baseline="30000""#, "", "up"),
                        run(r#" sz="2000" baseline="-25000""#, "", "down"),
                    ]
                    .concat(),
                ),
            ),
            text_box(
                11,
                "<a:bodyPr/>",
                &para(
                    "",
                    &[
                        run(r#" cap="small""#, "", "Hello"),
                        run(r#" cap="all""#, "", " world"),
                    ]
                    .concat(),
                ),
            ),
            text_box(
                12,
                "<a:bodyPr/>",
                &para(
                    "",
                    &run(
                        "",
                        r#"<a:highlight><a:srgbClr val="FFFF00"/></a:highlight>"#,
                        "marked",
                    ),
                ),
            ),
            text_box(
                13,
                "<a:bodyPr/>",
                &para("", &run(r#" spc="1000""#, "", "spaced")),
            ),
            text_box(14, "<a:bodyPr/>", &plain(&["spaced"])),
        ]
        .concat()
    });
    let (scene, _) = build(&d);
    let runs = shown(&scene, 10).runs;
    let find = |t: &str| runs.iter().find(|r| r.text == t).unwrap();
    let (base, up, down) = (find("Base"), find("up"), find("down"));
    close(base.size_pt, 20., 0.01);
    close(up.size_pt, 13., 0.01);
    close(down.size_pt, 13., 0.01);
    close(base.baseline[1] - up.baseline[1], 6., 0.01);
    close(down.baseline[1] - base.baseline[1], 5., 0.01);

    let caps = shown(&scene, 11).runs;
    let shown_text: String = caps.iter().map(|r| r.text.as_str()).collect();
    assert_eq!(shown_text, "HELLO WORLD");
    let small = caps.iter().find(|r| r.text == "ELLO").unwrap();
    close(small.size_pt, 14.4, 0.01);
    assert!(caps.iter().any(|r| r.text == "H" && r.size_pt == 18.));

    let marked = shown(&scene, 12);
    let fill = marked.under.iter().find_map(|op| match op {
        SceneOp::FillPath {
            path,
            fill: SceneFill::Solid([255, 255, 0, 255]),
            ..
        } => Some(path),
        _ => None,
    });
    let xs: Vec<f32> = fill
        .expect("a highlight")
        .iter()
        .filter_map(|c| match c {
            PathCmd::MoveTo(x, _) | PathCmd::LineTo(x, _) => Some(*x),
            _ => None,
        })
        .collect();
    let run = &marked.runs[0];
    close(
        xs.iter().copied().fold(f32::INFINITY, f32::min),
        left(run),
        0.01,
    );
    close(
        xs.iter().copied().fold(f32::NEG_INFINITY, f32::max),
        right(run),
        0.01,
    );

    let wide = right(&shown(&scene, 13).runs[0]) - LEFT;
    let narrow = right(&shown(&scene, 14).runs[0]) - LEFT;
    assert!(wide - narrow > 45., "{wide} vs {narrow}");
}

#[test]
fn every_underline_style_and_the_double_strike() {
    let styles = [
        "none",
        "words",
        "sng",
        "dbl",
        "heavy",
        "dotted",
        "dottedHeavy",
        "dash",
        "dashHeavy",
        "dashLong",
        "dashLongHeavy",
        "dotDash",
        "dotDashHeavy",
        "dotDotDash",
        "dotDotDashHeavy",
        "wavy",
        "wavyHeavy",
        "wavyDbl",
    ];
    let d = deck(|_| {
        let mut shapes: String = styles
            .iter()
            .zip(10..)
            .map(|(u, id)| {
                text_box(
                    id,
                    "<a:bodyPr/>",
                    &para("", &run(&format!(r#" u="{u}""#), "", "ab cd")),
                )
            })
            .collect();
        shapes += &text_box(
            40,
            "<a:bodyPr/>",
            &para("", &run(r#" strike="dblStrike""#, "", "struck")),
        );
        shapes += &text_box(
            41,
            "<a:bodyPr/>",
            &para("", &run(r#" strike="sngStrike""#, "", "struck")),
        );
        shapes
    });
    let (scene, _) = build(&d);
    let thin = 1.; // 18 pt / 18
    for (u, id) in styles.iter().zip(10..) {
        let shown = shown(&scene, id);
        let run = &shown.runs[0];
        let lines = strokes(shown.over);
        match *u {
            "none" => assert!(lines.is_empty() && !run.underline, "{u}"),
            "sng" => assert!(lines.is_empty() && run.underline, "{u}"),
            "words" => {
                assert_eq!(lines.len(), 2, "{u}");
                let ys: Vec<_> = lines.iter().map(|l| flat(l.0).unwrap()).collect();
                assert_eq!(ys[0], ys[1]);
                assert!(ys[0] > run.baseline[1]);
            }
            "dbl" => {
                assert_eq!(lines.len(), 2, "{u}");
                let (a, b) = (flat(lines[0].0).unwrap(), flat(lines[1].0).unwrap());
                close(b - a, 2. * thin, 0.01);
                assert!(a > run.baseline[1]);
            }
            _ => {
                assert!(!run.underline, "{u} is drawn as paths");
                let wavy = u.starts_with("wavy");
                assert_eq!(lines.len(), if *u == "wavyDbl" { 2 } else { 1 }, "{u}");
                let (path, color, width, dash) = lines[0];
                assert_eq!(color, run.color);
                close(
                    width,
                    if u.contains("eavy") { 2. * thin } else { thin },
                    0.01,
                );
                assert_eq!(
                    wavy,
                    path.iter().any(|c| matches!(c, PathCmd::QuadTo(..))),
                    "{u}"
                );
                let dashed = u.starts_with("dot") || u.starts_with("dash");
                assert_eq!(dash.is_some(), dashed, "{u}");
            }
        }
    }
    let double = shown(&scene, 40);
    let lines = strokes(double.over);
    assert_eq!(lines.len(), 2);
    assert!(lines
        .iter()
        .all(|l| flat(l.0).unwrap() < double.runs[0].baseline[1]));
    assert!(!double.runs[0].strike);
    let single = shown(&scene, 41);
    assert!(single.runs[0].strike && strokes(single.over).is_empty());
}

#[test]
fn outlined_and_shadowed_text() {
    let d = deck(|_| {
        text_box(
            10,
            "<a:bodyPr/>",
            &para(
                "",
                &run(
                    "",
                    r#"<a:ln w="25400"><a:solidFill><a:srgbClr val="FF0000"/></a:solidFill></a:ln><a:effectLst><a:outerShdw blurRad="38100" dist="38100" dir="2700000"><a:srgbClr val="000000"/></a:outerShdw><a:glow rad="63500"><a:srgbClr val="00FF00"/></a:glow></a:effectLst>"#,
                    "Outline",
                ),
            ),
        )
    });
    let (scene, _) = build(&d);
    let shown = shown(&scene, 10);
    let outline = strokes(shown.over);
    let (path, color, width, _) = outline[0];
    assert_eq!(color, [255, 0, 0, 255]);
    close(width, 2., 0.01);
    let effects: Vec<_> = shown
        .under
        .iter()
        .filter_map(|op| match op {
            SceneOp::EffectLayer { path, effect } => Some((path, effect)),
            _ => None,
        })
        .collect();
    assert_eq!(effects.len(), 2);
    let SceneEffect::OuterShadow {
        offset, blur_pt, ..
    } = effects[0].1
    else {
        panic!("{:?}", effects[0].1)
    };
    // 3 pt at 45 degrees.
    close(offset[0], 2.12, 0.01);
    close(offset[1], 2.12, 0.01);
    close(*blur_pt, 3., 0.01);
    assert!(
        matches!(effects[1].1, SceneEffect::Glow { radius_pt, .. } if (*radius_pt - 5.).abs() < 0.01)
    );
    // Glyph outlines need a font with outlines on this host.
    if shown.runs[0].glyphs.iter().any(|g| g.glyph_id != 0) {
        assert!(path.len() > 4);
        assert_eq!(effects[0].0.as_slice(), path);
    }
}

// --- Body layout ---

#[test]
fn columns_vertical_text_and_rotation() {
    let many: Vec<String> = (1..=10).map(|i| format!("Line {i}")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    let d = deck(|_| {
        [
            text_box(
                10,
                r#"<a:bodyPr numCol="2" spcCol="182880"/>"#,
                &plain(&many),
            ),
            text_box(11, r#"<a:bodyPr vert="vert"/>"#, &plain(&["Down"])),
            text_box(12, r#"<a:bodyPr vert="vert270"/>"#, &plain(&["Up"])),
            text_box(
                13,
                r#"<a:bodyPr vert="eaVert"/>"#,
                &para("", &run(r#" lang="ja-JP""#, "", "縦書き")),
            ),
            text_box(14, r#"<a:bodyPr rot="5400000"/>"#, &plain(&["Turned"])),
        ]
        .concat()
    });
    let (scene, _) = build(&d);
    let columns = lines(shown(&scene, 10).runs.iter());
    let column_w = (WIDTH - 14.4) / 2.;
    let second: Vec<_> = columns
        .iter()
        .flatten()
        .filter(|r| left(r) > LEFT + column_w)
        .collect();
    assert!(!second.is_empty());
    for r in &second {
        close(left(r), LEFT + column_w + 14.4, 0.5);
    }
    assert_eq!(
        second
            .iter()
            .map(|r| r.baseline[1])
            .fold(f32::INFINITY, f32::min),
        columns[0][0].baseline[1]
    );
    assert!(columns.iter().all(|l| l[0].baseline[1] < TOP + HEIGHT));
    let texts: String = columns.iter().flatten().map(|r| r.text.as_str()).collect();
    assert!(texts.contains("Line 10"));

    let turned = |id: u32| {
        shown(&scene, id)
            .under
            .iter()
            .find_map(|op| match op {
                SceneOp::PushTransform(m) if m[1] != 0. => Some(*m),
                _ => None,
            })
            .expect("a text rotation")
    };
    for (id, sin) in [(11, 1.), (12, -1.), (14, 1.)] {
        let m = turned(id);
        close(m[0], 0., 1e-5);
        close(m[1], sin, 1e-5);
        close(m[2], -sin, 1e-5);
        // About the box center.
        close(m[0] * 144. + m[2] * 72. + m[4], 144., 0.01);
        close(m[1] * 144. + m[3] * 72. + m[5], 72., 0.01);
    }
    // Text along the box's height: 144 - 7.2 wide, upright glyphs need no transform.
    let down = lines(shown(&scene, 11).runs.iter());
    close(left(down[0][0]), 144. - (HEIGHT + 3.6 * 2.) / 2. + 3.6, 0.5);

    let stacked = shown(&scene, 13);
    assert_eq!(stacked.runs.len(), 3);
    assert!(stacked
        .under
        .iter()
        .all(|op| !matches!(op, SceneOp::PushTransform(m) if m[1] != 0.)));
    let x = left(&stacked.runs[0]);
    let mid = |r: &ShapedTextRun| r.baseline[0] + r.glyphs[0].x + r.glyphs[0].w / 2.;
    let cx = mid(&stacked.runs[0]);
    assert!(
        x > LEFT + WIDTH - 2. * 18.,
        "the first column is on the right: {x}"
    );
    for pair in stacked.runs.windows(2) {
        close(mid(&pair[1]), cx, 0.5);
        close(pair[1].baseline[1] - pair[0].baseline[1], 18., 0.01);
    }
}

#[test]
fn autofit_shrinks_to_fit_and_shape_autofit_reports_its_height() {
    let many: Vec<String> = (1..=12).map(|i| format!("Line {i}")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    let d = deck(|_| {
        [
            text_box(10, "<a:bodyPr><a:normAutofit/></a:bodyPr>", &plain(&many)),
            text_box(11, "<a:bodyPr/>", &plain(&many)),
            text_box(12, "<a:bodyPr><a:spAutoFit/></a:bodyPr>", &plain(&many)),
            text_box(
                13,
                r#"<a:bodyPr><a:normAutofit fontScale="50000"/></a:bodyPr>"#,
                &plain(&["Short"]),
            ),
        ]
        .concat()
    });
    let (scene, _) = build(&d);
    let overflowing: Vec<u32> = scene.overflows.iter().map(|o| o.shape_id).collect();
    assert_eq!(overflowing, [11]);

    let fitted = shown(&scene, 10);
    assert!(!fitted.measure.overflow);
    assert!(fitted.measure.height_pt <= HEIGHT);
    let size = fitted.runs[0].size_pt;
    assert!((18. * 0.25..18.).contains(&size), "{size}");
    assert!(fitted.runs.iter().all(|r| r.size_pt == size));
    // Not shrunk further than needed.
    assert!(
        fitted.measure.height_pt > 0.8 * HEIGHT,
        "{}",
        fitted.measure.height_pt
    );
    assert_eq!(lines(fitted.runs.iter()).len(), 12);

    let natural = shown(&scene, 11).measure;
    assert!(natural.overflow && natural.height_pt > HEIGHT);
    let grown = shown(&scene, 12).measure;
    assert!(!grown.overflow);
    close(grown.height_pt, natural.height_pt, 0.01);

    close(shown(&scene, 13).runs[0].size_pt, 9., 0.01);
}

#[test]
fn justified_and_distributed_anchors_spread_lines() {
    let d = deck(|_| {
        [
            text_box(10, r#"<a:bodyPr anchor="dist"/>"#, &plain(&["A", "B", "C"])),
            text_box(11, r#"<a:bodyPr anchor="just"/>"#, &plain(&["A", "B"])),
            text_box(12, "<a:bodyPr/>", &plain(&["A", "B", "C"])),
        ]
        .concat()
    });
    let (scene, _) = build(&d);
    let [dist, just, top] = [10, 11, 12].map(|id| first_baselines(&scene, id));
    close(dist[0], top[0], 0.01);
    close(just[0], top[0], 0.01);
    let bottom = TOP + HEIGHT;
    assert!((bottom - 10.0..bottom).contains(&dist[2]), "{dist:?}");
    assert!((bottom - 10.0..bottom).contains(&just[1]), "{just:?}");
    close(dist[1] - dist[0], dist[2] - dist[1], 0.01);
    assert!(top[2] < bottom - 40.);
}

#[test]
fn wordart_arch_moves_each_glyph_along_the_curve() {
    let d = deck(|_| {
        text_box(
            10,
            r#"<a:bodyPr wrap="none"><a:prstTxWarp prst="textArchUp"><a:avLst/></a:prstTxWarp></a:bodyPr>"#,
            &para(r#"<a:pPr algn="ctr"/>"#, &run("", "", "ARCHED TEXT")),
        )
    });
    let (scene, _) = build(&d);
    let runs = shown(&scene, 10).runs;
    assert!(runs.iter().all(|r| r.glyphs.len() == 1));
    assert_eq!(runs.len(), "ARCHED TEXT".len());
    let ys: Vec<f32> = runs.iter().map(|r| r.baseline[1]).collect();
    let middle = ys[ys.len() / 2];
    assert!(
        middle < ys[0] - 3. && middle < ys[ys.len() - 1] - 3.,
        "{ys:?}"
    );
    let text: String = runs.iter().map(|r| r.text.as_str()).collect();
    assert_eq!(text, "ARCHED TEXT");
}

// --- Office Math ---

fn node(s: &str) -> Box<OmmlNode> {
    Box::new(OmmlNode::Run(s.into()))
}

fn math(eq: &OmmlNode, fonts: &mut FontSystem) -> MathLayout {
    layout_omml(eq, 20., fonts, &Attrs::new())
}

fn math_run<'a>(eq: &'a MathLayout, text: &str) -> &'a MathRun {
    eq.runs.iter().find(|r| r.text == text).unwrap_or_else(|| {
        let texts: Vec<_> = eq.runs.iter().map(|r| &r.text).collect();
        panic!("no {text} in {texts:?}")
    })
}

fn width(r: &MathRun) -> f32 {
    r.glyphs.iter().map(|g| g.x + g.w).fold(0., f32::max)
}

fn center(r: &MathRun) -> f32 {
    r.origin[0] + width(r) / 2.
}

fn y_range(path: &[PathCmd]) -> (f32, f32) {
    let ys = path.iter().flat_map(|c| match *c {
        PathCmd::MoveTo(_, y) | PathCmd::LineTo(_, y) => vec![y],
        PathCmd::QuadTo(_, a, _, b) => vec![a, b],
        PathCmd::CubicTo(_, a, _, b, _, c) => vec![a, b, c],
        PathCmd::Close => vec![],
    });
    ys.fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), y| {
        (lo.min(y), hi.max(y))
    })
}

#[test]
fn fraction_numerator_bar_denominator() {
    let mut fonts = FontSystem::new();
    let eq = math(
        &OmmlNode::Fraction {
            num: node("ab"),
            den: node("c"),
        },
        &mut fonts,
    );
    let [(bar, pen)] = eq.strokes.as_slice() else {
        panic!("{:?}", eq.strokes)
    };
    let &[PathCmd::MoveTo(x0, y), PathCmd::LineTo(x1, y1)] = bar.as_slice() else {
        panic!("{bar:?}")
    };
    assert_eq!(y, y1);
    assert!(*pen > 0.);
    let (num, den) = (math_run(&eq, "ab"), math_run(&eq, "c"));
    assert!(
        num.origin[1] < y && y < den.origin[1],
        "{} {y} {}",
        num.origin[1],
        den.origin[1]
    );
    assert!(y < 0., "the bar sits on the math axis above the baseline");
    let middle = (x0 + x1) / 2.;
    close(center(num), middle, 0.5);
    close(center(den), middle, 0.5);
    assert!(x1 - x0 >= width(num));
    assert!(eq.ascent > -num.origin[1] && eq.descent > den.origin[1]);
}

#[test]
fn scripts_are_smaller_and_raised_or_lowered() {
    let mut fonts = FontSystem::new();
    let eq = math(
        &OmmlNode::SubSup {
            base: node("x"),
            sub: node("i"),
            sup: node("2"),
        },
        &mut fonts,
    );
    let (x, i, two) = (math_run(&eq, "x"), math_run(&eq, "i"), math_run(&eq, "2"));
    close(x.size_pt, 20., 0.01);
    close(two.size_pt, 20. * SCRIPT_SCALE, 0.01);
    close(i.size_pt, 20. * SCRIPT_SCALE, 0.01);
    assert_eq!(x.origin[1], 0.);
    assert!(two.origin[1] < -5. && i.origin[1] > 3.);
    for s in [i, two] {
        assert!(s.origin[0] >= x.origin[0] + width(x));
    }
    let sup = math(
        &OmmlNode::Sup {
            base: node("x"),
            sup: node("2"),
        },
        &mut fonts,
    );
    assert!(math_run(&sup, "2").origin[1] < 0.);
    let sub = math(
        &OmmlNode::Sub {
            base: node("x"),
            sub: node("2"),
        },
        &mut fonts,
    );
    assert!(math_run(&sub, "2").origin[1] > 0.);
}

#[test]
fn radical_hook_overbar_and_degree() {
    let mut fonts = FontSystem::new();
    let eq = math(
        &OmmlNode::Radical {
            degree: None,
            base: node("x"),
        },
        &mut fonts,
    );
    let x = math_run(&eq, "x");
    let [(path, _)] = eq.strokes.as_slice() else {
        panic!("{:?}", eq.strokes)
    };
    assert!(path.len() >= 5, "{path:?}");
    let &[.., PathCmd::LineTo(bar_start, top), PathCmd::LineTo(bar_end, top_end)] = path.as_slice()
    else {
        panic!("{path:?}")
    };
    assert_eq!(top, top_end, "a horizontal overbar");
    assert!(top < -15.);
    assert!(bar_start <= x.origin[0] && bar_end >= x.origin[0] + width(x));
    let (_, lowest) = y_range(path);
    assert!(lowest > 0., "the hook reaches below the baseline");
    close(eq.ascent, -top + 0.06 * 20., 0.01);

    let eq = math(
        &OmmlNode::Radical {
            degree: Some(node("3")),
            base: node("x"),
        },
        &mut fonts,
    );
    let (three, x) = (math_run(&eq, "3"), math_run(&eq, "x"));
    close(three.size_pt, 10., 0.01);
    assert!(three.origin[0] + width(three) <= x.origin[0]);
    assert!(three.origin[1] < 0.);
}

#[test]
fn delimiters_stretch_and_matrices_align() {
    let mut fonts = FontSystem::new();
    let fraction = OmmlNode::Fraction {
        num: node("a"),
        den: node("b"),
    };
    let eq = math(
        &OmmlNode::Delim {
            open: "(".into(),
            close: ")".into(),
            items: vec![fraction, OmmlNode::Run("c".into())],
        },
        &mut fonts,
    );
    let (a, b) = (math_run(&eq, "a"), math_run(&eq, "b"));
    let (open, _) = &eq.strokes[0];
    assert!(matches!(
        open.as_slice(),
        [PathCmd::MoveTo(..), PathCmd::QuadTo(..)]
    ));
    let (top, bottom) = y_range(open);
    assert!(
        top < a.origin[1] - 10. && bottom > b.origin[1],
        "{top} {bottom}"
    );
    let separator = eq.strokes.iter().any(|(p, _)| {
        matches!(*p.as_slice(), [PathCmd::MoveTo(x0, _), PathCmd::LineTo(x1, _)] if x0 == x1)
    });
    assert!(separator);
    let (close_paren, _) = eq.strokes.last().unwrap();
    assert_eq!(y_range(close_paren), (top, bottom));

    let cell = |s: &str| OmmlNode::Run(s.into());
    let eq = math(
        &OmmlNode::Matrix(vec![
            vec![cell("1"), cell("22")],
            vec![cell("333"), cell("4")],
        ]),
        &mut fonts,
    );
    let [one, two, three, four] = ["1", "22", "333", "4"].map(|t| math_run(&eq, t));
    close(center(one), center(three), 0.5);
    close(center(two), center(four), 0.5);
    assert!(two.origin[0] > three.origin[0] + width(three));
    assert_eq!(one.origin[1], two.origin[1]);
    assert_eq!(three.origin[1], four.origin[1]);
    assert!(three.origin[1] > one.origin[1] + 10.);
    // Centered on the math axis, a quarter em above the baseline.
    close(eq.ascent - eq.descent, 10., 0.01);
}

#[test]
fn nary_operators_are_enlarged_with_limits() {
    let mut fonts = FontSystem::new();
    let eq = math(
        &OmmlNode::Nary {
            op: "∑".into(),
            sub: Some(node("i")),
            sup: Some(node("n")),
            base: node("x"),
        },
        &mut fonts,
    );
    let (op, i, n, x) = (
        math_run(&eq, "∑"),
        math_run(&eq, "i"),
        math_run(&eq, "n"),
        math_run(&eq, "x"),
    );
    close(op.size_pt, 20. * NARY_SCALE, 0.01);
    close(n.size_pt, 20. * SCRIPT_SCALE, 0.01);
    assert!(n.origin[1] < op.origin[1] - 10. && i.origin[1] > op.origin[1]);
    close(center(n), center(op), 0.5);
    close(center(i), center(op), 0.5);
    assert!(x.origin[0] >= op.origin[0] + width(op));
    assert_eq!(x.origin[1], 0.);

    let eq = math(
        &OmmlNode::Nary {
            op: "∫".into(),
            sub: Some(node("0")),
            sup: Some(node("1")),
            base: node("x"),
        },
        &mut fonts,
    );
    let (op, sup, sub) = (math_run(&eq, "∫"), math_run(&eq, "1"), math_run(&eq, "0"));
    assert!(
        sup.origin[0] >= op.origin[0] + 0.5 * width(op),
        "integral limits sit beside it"
    );
    assert!(sub.origin[0] > op.origin[0] && sup.origin[1] < sub.origin[1]);
}

#[test]
fn equations_in_slide_text_are_laid_out_in_two_dimensions() {
    let equation = r#"<mc:AlternateContent xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006"><mc:Choice xmlns:a14="http://schemas.microsoft.com/office/drawing/2010/main" Requires="a14"><a14:m><m:oMathPara xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><m:oMath><m:f><m:num><m:r><m:t>1</m:t></m:r></m:num><m:den><m:r><m:t>2</m:t></m:r></m:den></m:f></m:oMath></m:oMathPara></a14:m></mc:Choice><mc:Fallback><a:r><a:rPr lang="en-US"/><a:t>1/2</a:t></a:r></mc:Fallback></mc:AlternateContent>"#;
    let d = deck(|_| {
        text_box(
            10,
            "<a:bodyPr/>",
            &para("", &(run("", "", "Half: ") + equation)),
        )
    });
    let (scene, _) = build(&d);
    let shown = shown(&scene, 10);
    let find = |t: &str| shown.runs.iter().find(|r| r.text == t).unwrap();
    let (label, one, two) = (find("Half: "), find("1"), find("2"));
    let bar = strokes(shown.over)
        .iter()
        .find_map(|l| flat(l.0))
        .expect("a fraction bar");
    assert!(one.baseline[1] < bar && bar < two.baseline[1]);
    assert!(bar < label.baseline[1]);
    assert!(right(label) <= left(one).min(left(two)) + 0.5);
    close(center_x(one), center_x(two), 0.5);
}

fn center_x(r: &ShapedTextRun) -> f32 {
    (left(r) + right(r)) / 2.
}
