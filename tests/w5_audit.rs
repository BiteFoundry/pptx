//! The audit's fidelity checks and the refined content checks, on synthetic
//! decks built from the blank template.
use bitefoundry_pptx::{
    xml_util::{NS_DML, REL_HYPERLINK, REL_IMAGE},
    *,
};
use pptx_cli::{
    audit::{AuditReport, Finding, SlideAudit},
    ops::chart_workbook,
};
use std::io::Cursor;

const SLIDE: &str = "ppt/slides/slide1.xml";
const PRESENTATION: &str = "ppt/presentation.xml";
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const DGM: &str = "http://schemas.openxmlformats.org/drawingml/2006/diagram";
const DSP: &str = "http://schemas.microsoft.com/office/drawing/2008/diagram";
const P14: &str = "http://schemas.microsoft.com/office/powerpoint/2010/main";
const FONTDATA: &str = "application/x-fontdata";
/// EOT flag for MicroType Express compression (W3C EOT submission, 4.2).
const MTX: u32 = 0x4;
/// `x, y, cx, cy` in EMU.
type Frame = (i64, i64, i64, i64);
const BOX: Frame = (914400, 914400, 3657600, 914400);
const WHITE: &str = r#"<a:solidFill><a:srgbClr val="FFFFFF"/></a:solidFill>"#;

/// A blank deck with `build`'s shapes on its slide; `build` may add parts.
fn deck(build: impl FnOnce(&mut WorkingParts<'_>) -> String) -> PptxDeck {
    let blank = PptxDeck::blank().unwrap();
    let mut w = WorkingParts::new(blank.package());
    let shapes = build(&mut w);
    let xml = w
        .read_utf8(SLIDE)
        .unwrap()
        .replace("</p:spTree>", &format!("{shapes}</p:spTree>"));
    w.stage(SLIDE, xml);
    let patch = w.into_patch_and_replay(false).unwrap().0;
    let bytes = blank.package().save_patched_to_bytes(&patch).unwrap();
    PptxDeck::from_bytes(bytes, Default::default()).unwrap()
}

fn edited(d: &PptxDeck, edit: PptxEdit) -> PptxDeck {
    let patch = d.apply_edits(&[edit], &Default::default()).unwrap().0;
    let bytes = d.package().save_patched_to_bytes(&patch).unwrap();
    PptxDeck::from_bytes(bytes, Default::default()).unwrap()
}

/// The report, with its summary checked against its findings.
fn audit(d: &PptxDeck) -> AuditReport {
    let report = SlideAudit::run(d).unwrap();
    let info = report
        .findings
        .iter()
        .filter(|f| f.severity == "info")
        .count();
    assert_eq!(report.summary.info, info);
    assert_eq!(report.summary.warnings, report.findings.len() - info);
    assert_eq!(report.checks_run.len(), 7);
    report
}

/// The findings of `check`, in report order.
fn found<'a>(report: &'a AuditReport, check: &str) -> Vec<&'a Finding> {
    report
        .findings
        .iter()
        .filter(|f| f.check == check)
        .collect()
}

/// The shapes `check` flags, in report order; None for slide or deck findings.
fn flagged(d: &PptxDeck, check: &str) -> Vec<Option<u32>> {
    found(&audit(d), check).iter().map(|f| f.shape_id).collect()
}

fn ids(ids: &[u32]) -> Vec<Option<u32>> {
    ids.iter().copied().map(Some).collect()
}

/// A rectangle; `xfrm` attributes start with a space, `props` follow the
/// geometry and `rest` (`p:style`, `p:txBody`) follows `p:spPr`.
fn sp(id: u32, (x, y, cx, cy): Frame, xfrm: &str, props: &str, rest: &str) -> String {
    format!(
        r#"<p:sp><p:nvSpPr><p:cNvPr id="{id}" name="Shape {id}"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm{xfrm}><a:off x="{x}" y="{y}"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom>{props}</p:spPr>{rest}</p:sp>"#
    )
}

fn body(paragraphs: &str) -> String {
    format!("<p:txBody><a:bodyPr/><a:lstStyle/>{paragraphs}</p:txBody>")
}

/// A one-run paragraph; `attrs` start with a space, `children` go in a:rPr.
fn para(attrs: &str, children: &str, text: &str) -> String {
    let lang = if attrs.contains("lang=") {
        ""
    } else {
        r#" lang="en-US""#
    };
    format!(r#"<a:p><a:r><a:rPr{lang}{attrs}>{children}</a:rPr><a:t>{text}</a:t></a:r></a:p>"#)
}

fn solid(rgb: &str) -> String {
    format!(r#"<a:solidFill><a:srgbClr val="{rgb}"/></a:solidFill>"#)
}

/// `p:style` with line and fill matrix indices, the fill color and the
/// `a:fontRef` scheme color.
fn style(ln: u32, fill: u32, fill_rgb: &str, font: &str) -> String {
    format!(
        r#"<p:style><a:lnRef idx="{ln}"><a:srgbClr val="000000"/></a:lnRef><a:fillRef idx="{fill}"><a:srgbClr val="{fill_rgb}"/></a:fillRef><a:effectRef idx="0"><a:schemeClr val="accent1"/></a:effectRef><a:fontRef idx="minor"><a:schemeClr val="{font}"/></a:fontRef></p:style>"#
    )
}

fn frame(id: u32, uri: &str, data: &str) -> String {
    format!(
        r#"<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="{id}" name="Frame {id}"/><p:cNvGraphicFramePr/><p:nvPr/></p:nvGraphicFramePr><p:xfrm><a:off x="914400" y="914400"/><a:ext cx="1828800" cy="914400"/></p:xfrm><a:graphic><a:graphicData uri="{uri}">{data}</a:graphicData></a:graphic></p:graphicFrame>"#
    )
}

fn pic(id: u32, rid: &str, (x, y, cx, cy): Frame, xfrm: &str) -> String {
    format!(
        r#"<p:pic><p:nvPicPr><p:cNvPr id="{id}" name="Picture {id}" descr="Picture"/><p:cNvPicPr/><p:nvPr/></p:nvPicPr><p:blipFill><a:blip r:embed="{rid}"/><a:stretch><a:fillRect/></a:stretch></p:blipFill><p:spPr><a:xfrm{xfrm}><a:off x="{x}" y="{y}"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr></p:pic>"#
    )
}

fn png() -> Vec<u8> {
    let mut out = Cursor::new(vec![]);
    image::RgbaImage::new(2, 2)
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    out.into_inner()
}

fn image(w: &mut WorkingParts<'_>, name: &str, bytes: Vec<u8>) -> String {
    w.stage(&format!("ppt/media/{name}"), bytes);
    w.ensure_rel(SLIDE, REL_IMAGE, &format!("../media/{name}"), false)
        .unwrap()
}

fn ole(id: u32, preview: &str) -> String {
    frame(
        id,
        "http://schemas.openxmlformats.org/presentationml/2006/ole",
        &format!(r#"<p:oleObj progId="Package"><p:embed/>{preview}</p:oleObj>"#),
    )
}

/// A diagram of one node reading `node`, with a drawing of one shape reading
/// `drawn` when given. Drawings carry their `dataModelExt` so that several
/// diagrams on a slide each find their own.
fn smart_art(w: &mut WorkingParts<'_>, id: u32, node: &str, drawn: Option<&str>) -> String {
    let ext = drawn.map_or(String::new(), |text| {
        let name = format!("drawing{id}.xml");
        w.stage(&format!("ppt/diagrams/{name}"), format!(r#"<dsp:drawing xmlns:dsp="{DSP}" xmlns:a="{NS_DML}"><dsp:spTree><dsp:nvGrpSpPr><dsp:cNvPr id="0" name=""/><dsp:cNvGrpSpPr/></dsp:nvGrpSpPr><dsp:grpSpPr/><dsp:sp modelId="N"><dsp:nvSpPr><dsp:cNvPr id="0" name=""/><dsp:cNvSpPr/></dsp:nvSpPr><dsp:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="914400" cy="457200"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom>{}</dsp:spPr><dsp:txBody><a:bodyPr/><a:lstStyle/>{}</dsp:txBody></dsp:sp></dsp:spTree></dsp:drawing>"#, solid("4472C4"), para("", "", text)));
        let rid = w
            .ensure_rel(
                SLIDE,
                "http://schemas.microsoft.com/office/2007/relationships/diagramDrawing",
                &format!("../diagrams/{name}"),
                false,
            )
            .unwrap();
        format!(r#"<dgm:extLst><a:ext uri="{DSP}"><dsp:dataModelExt xmlns:dsp="{DSP}" relId="{rid}" minVer="{DGM}"/></a:ext></dgm:extLst>"#)
    });
    let name = format!("data{id}.xml");
    w.stage(&format!("ppt/diagrams/{name}"), format!(r#"<dgm:dataModel xmlns:dgm="{DGM}" xmlns:a="{NS_DML}"><dgm:ptLst><dgm:pt modelId="doc" type="doc"><dgm:prSet/><dgm:spPr/><dgm:t><a:bodyPr/><a:lstStyle/><a:p><a:endParaRPr lang="en-US"/></a:p></dgm:t></dgm:pt><dgm:pt modelId="N"><dgm:prSet/><dgm:spPr/><dgm:t><a:bodyPr/><a:lstStyle/>{}</dgm:t></dgm:pt></dgm:ptLst><dgm:cxnLst><dgm:cxn modelId="c1" srcId="doc" destId="N" srcOrd="0" destOrd="0"/></dgm:cxnLst><dgm:bg/><dgm:whole/>{ext}</dgm:dataModel>"#, para("", "", node)));
    let dm = w
        .ensure_rel(
            SLIDE,
            &format!("{REL}/diagramData"),
            &format!("../diagrams/{name}"),
            false,
        )
        .unwrap();
    frame(
        id,
        DGM,
        &format!(r#"<dgm:relIds xmlns:dgm="{DGM}" r:dm="{dm}" r:lo="" r:qs="" r:cs=""/>"#),
    )
}

/// A table in the default built-in style (Medium Style 2, Accent 1) with a
/// header row; each row is a list of cell paragraphs, a None cell continues
/// the merge of the one before.
fn table(id: u32, rows: &[&[Option<String>]]) -> String {
    let cols = rows[0].len();
    let grid = r#"<a:gridCol w="2743200"/>"#.repeat(cols);
    let mut xml = String::new();
    for row in rows {
        xml += r#"<a:tr h="370840">"#;
        for (c, cell) in row.iter().enumerate() {
            let span = row.get(c + 1).is_some_and(Option::is_none);
            let (attr, text) = match cell {
                Some(p) if span => (r#" gridSpan="2""#, p.clone()),
                Some(p) => ("", p.clone()),
                None => (r#" hMerge="1""#, para("", WHITE, "Merged")),
            };
            xml += &format!(
                r#"<a:tc{attr}><a:txBody><a:bodyPr/><a:lstStyle/>{text}</a:txBody><a:tcPr/></a:tc>"#
            );
        }
        xml += "</a:tr>";
    }
    format!(
        r#"<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="{id}" name="Table {id}" descr="Table"/><p:cNvGraphicFramePr/><p:nvPr/></p:nvGraphicFramePr><p:xfrm><a:off x="228600" y="1371600"/><a:ext cx="{}" cy="{}"/></p:xfrm><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/table"><a:tbl><a:tblPr firstRow="1" bandRow="1"><a:tableStyleId>{{5C22544A-7EE6-4342-B048-85BDC9FD1C3A}}</a:tableStyleId></a:tblPr><a:tblGrid>{grid}</a:tblGrid>{xml}</a:tbl></a:graphicData></a:graphic></p:graphicFrame>"#,
        2743200 * cols,
        370840 * rows.len()
    )
}

// --- Fidelity checks ---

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
    let tables = [
        (*b"head", head),
        (*b"hhea", hhea),
        (*b"maxp", vec![0, 0, 0x50, 0, 0, 1]),
        (*b"name", name),
    ];
    let mut font = be(0x0001_0000).to_vec();
    for v in [4u16, 64, 2, 0] {
        font.extend(v.to_be_bytes());
    }
    let start = 12 + 16 * tables.len();
    let mut data: Vec<u8> = vec![];
    for (tag, table) in &tables {
        font.extend(tag);
        font.extend(be(0));
        font.extend(be((start + data.len()) as u32));
        font.extend(be(table.len() as u32));
        data.extend(table);
        data.resize(data.len().next_multiple_of(4), 0);
    }
    font.extend(data);
    font
}

/// A version 2.1 Embedded OpenType file around `family`'s probe font.
fn eot(family: &str, flags: u32) -> Vec<u8> {
    let font = probe_font(family);
    let mut h = vec![0u8; 80];
    h[4..8].copy_from_slice(&(font.len() as u32).to_le_bytes());
    h[8..12].copy_from_slice(&0x0002_0001u32.to_le_bytes());
    h[12..16].copy_from_slice(&flags.to_le_bytes());
    h[34..36].copy_from_slice(&0x504Cu16.to_le_bytes());
    for name in [family, "Regular", "Version 1.0", family, ""] {
        let utf16: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        h.extend([0, 0]);
        h.extend((utf16.len() as u16).to_le_bytes());
        h.extend(utf16);
    }
    h.extend(&font);
    let size = h.len() as u32;
    h[..4].copy_from_slice(&size.to_le_bytes());
    h
}

#[test]
fn unsupported_embedded_font_names_each_compressed_part_once() {
    let d = deck(|w| {
        let mut list = "<p:embeddedFontLst>".to_owned();
        for (n, family, flags) in [(1, "W5 Audit Packed", MTX), (2, "W5 Audit Plain", 0)] {
            let target = format!("fonts/font{n}.fntdata");
            let path = format!("ppt/{target}");
            w.stage(&path, eot(family, flags));
            w.ensure_ct_override(&path, FONTDATA).unwrap();
            let rid = w
                .ensure_rel(PRESENTATION, &format!("{REL}/font"), &target, false)
                .unwrap();
            // The packed face is listed twice, as regular and bold.
            list += &format!(
                r#"<p:embeddedFont><p:font typeface="{family}"/><p:regular r:id="{rid}"/><p:bold r:id="{rid}"/></p:embeddedFont>"#
            );
        }
        list += "</p:embeddedFontLst>";
        let mut xml = w.read_utf8(PRESENTATION).unwrap();
        let at = xml.find("<p:notesSz").unwrap();
        xml.insert_str(at + xml[at..].find("/>").unwrap() + 2, &list);
        w.stage(PRESENTATION, xml);
        let face = r#"<a:latin typeface="W5 Audit Plain"/>"#;
        sp(2, BOX, "", "", &body(&para("", face, "Plain")))
    });
    let report = audit(&d);
    assert!(report
        .fidelity_checks_run
        .iter()
        .any(|c| c == "unsupported_embedded_font"));
    let fonts = found(&report, "unsupported_embedded_font");
    assert_eq!(fonts.len(), 1, "{fonts:?}");
    let f = fonts[0];
    assert_eq!((f.slide_id, f.slide_index, f.shape_id), (256, 0, None));
    assert_eq!(f.severity, "info");
    for part in [
        "W5 Audit Packed",
        "ppt/fonts/font1.fntdata",
        "MicroType Express",
    ] {
        assert!(f.message.contains(part), "{}", f.message);
    }
    // The uncompressed EOT loads, so the text set in it has its font.
    assert!(report
        .findings
        .iter()
        .all(|f| !f.message.contains("W5 Audit Plain")));
}

#[test]
fn missing_font_reports_each_absent_face_once_by_script() {
    let missing = r#"<a:latin typeface="Nonexistent Audit Font XYZ"/>"#;
    let d = deck(|_| {
        let korean = r#"<a:latin typeface="Nonexistent Latin Only"/><a:ea typeface="Nonexistent Hangul Face"/>"#;
        let blank = r#"<a:latin typeface="Nonexistent Blank Face"/>"#;
        [
            sp(2, BOX, "", "", &body(&para("", missing, "Missing"))),
            sp(
                3,
                (914400, 2743200, 3657600, 914400),
                "",
                "",
                &body(&para("", missing, "Again")),
            ),
            // Hangul asks for the East Asian face, not the Latin one.
            sp(
                4,
                (914400, 4572000, 3657600, 914400),
                "",
                "",
                &body(&para(r#" lang="ko-KR""#, korean, "안녕하세요")),
            ),
            // Blank text and the stock theme faces ask for nothing reported.
            sp(
                5,
                (5486400, 914400, 3657600, 914400),
                "",
                "",
                &body(&(para("", blank, "   ") + &para("", "", "Theme"))),
            ),
        ]
        .concat()
    });
    let report = audit(&d);
    let missing = found(&report, "missing_font");
    assert!(missing.iter().all(|f| f.severity == "info"));
    let named = |face: &str| -> Vec<Option<u32>> {
        missing
            .iter()
            .filter(|f| f.message.contains(&format!("\"{face}\"")))
            .map(|f| f.shape_id)
            .collect()
    };
    assert_eq!(named("Nonexistent Audit Font XYZ"), ids(&[2]));
    assert_eq!(named("Nonexistent Hangul Face"), ids(&[4]));
    for face in [
        "Nonexistent Latin Only",
        "Nonexistent Blank Face",
        "Calibri",
    ] {
        assert!(named(face).is_empty(), "{face}");
    }
}

#[test]
fn broken_link_flags_dangling_targets_and_unsafe_addresses() {
    let d = deck(|w| {
        let slide = format!("{REL}/slide");
        let mut rel = |kind: &str, target: &str, external: bool| {
            w.ensure_rel(SLIDE, kind, target, external).unwrap()
        };
        let gone = rel(&slide, "slide9.xml", false);
        let layout = rel(&slide, "../slideLayouts/slideLayout2.xml", false);
        let script = rel(REL_HYPERLINK, "javascript:alert(1)", true);
        let empty = rel(REL_HYPERLINK, "", true);
        let itself = rel(&slide, "slide1.xml", false);
        let web = rel(REL_HYPERLINK, "https://example.com", true);
        let jump =
            |rid: &str| format!(r#"<a:hlinkClick r:id="{rid}" action="ppaction://hlinksldjump"/>"#);
        let click = |rid: &str| format!(r#"<a:hlinkClick r:id="{rid}"/>"#);
        // A link on the shape itself, in its p:cNvPr.
        let linked = |id: u32, link: &str| {
            sp(id, BOX, "", "", "").replacen("/>", &format!(">{link}</p:cNvPr>"), 1)
        };
        let run = |id: u32, link: &str| sp(id, BOX, "", "", &body(&para("", link, "Link")));
        [
            run(2, &jump(&gone)),
            linked(3, &click("rId99")),
            run(4, &click(&script)),
            run(5, &click(&empty)),
            linked(6, &jump(&layout)),
            run(7, &jump(&itself)),
            run(8, &click(&web)),
            linked(9, r#"<a:hlinkClick r:id="" action="ppaction://hlinkshowjump?jump=nextslide"/>"#),
            // A link inside a group names its own shape.
            format!(
                r#"<p:grpSp><p:nvGrpSpPr><p:cNvPr id="10" name="Group"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/>{}</p:grpSp>"#,
                run(11, &click("rId98"))
            ),
        ]
        .concat()
    });
    let report = audit(&d);
    let links = found(&report, "broken_link");
    let shapes: Vec<_> = links.iter().map(|f| f.shape_id).collect();
    assert_eq!(shapes, ids(&[2, 3, 4, 5, 6, 11]), "{links:?}");
    assert!(links.iter().all(|f| f.severity == "warning"));
    assert!(links[0].message.contains("ppt/slides/slide9.xml"));
    assert!(links[1].message.contains("rId99"));
    assert!(links[4].message.contains("not a slide"));
}

#[test]
fn fallback_element_flags_what_draws_as_a_card_or_nothing() {
    let d = deck(|w| {
        let good = image(w, "image1.png", png());
        let gone = w
            .ensure_rel(SLIDE, REL_IMAGE, "../media/gone.png", false)
            .unwrap();
        let bad = image(w, "bad.png", b"not an image".to_vec());
        let chart = w
            .ensure_rel(
                SLIDE,
                &format!("{REL}/chart"),
                "../charts/chart404.xml",
                false,
            )
            .unwrap();
        let chart = format!(
            r#"<c:chart xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" r:id="{chart}"/>"#
        );
        [
            pic(2, &good, BOX, ""),
            pic(3, &gone, BOX, ""),
            pic(4, &bad, BOX, ""),
            smart_art(w, 5, "Bare", None),
            smart_art(w, 6, "Drawn", Some("Drawn")),
            smart_art(w, 7, "Also drawn", Some("Also drawn")),
            ole(8, ""),
            ole(9, &pic(0, &good, BOX, "")),
            frame(10, "urn:w5-audit:unknown", ""),
            frame(
                11,
                "http://schemas.openxmlformats.org/drawingml/2006/chart",
                &chart,
            ),
        ]
        .concat()
    });
    let report = audit(&d);
    let cards = found(&report, "fallback_element");
    let shapes: Vec<_> = cards.iter().map(|f| f.shape_id).collect();
    assert_eq!(shapes, ids(&[3, 4, 5, 8, 10, 11]), "{cards:?}");
    assert!(cards.iter().all(|f| f.severity == "info"));
    assert!(cards[0].message.contains("ppt/media/gone.png"));
}

// --- Refined checks ---

#[test]
fn empty_slide_counts_every_drawn_element() {
    let empty = |d: &PptxDeck| flagged(d, "empty_slide") == [None];
    assert!(empty(&PptxDeck::blank().unwrap()));
    // No fill, no outline (or a zero-width one) and no text draws nothing.
    let bare =
        r#"<a:noFill/><a:ln w="0"><a:solidFill><a:srgbClr val="000000"/></a:solidFill></a:ln>"#;
    assert!(empty(&deck(|_| sp(2, BOX, "", bare, ""))));
    assert!(empty(&deck(|_| sp(2, BOX, "", "", ""))));
    let outline =
        r#"<a:noFill/><a:ln w="12700"><a:solidFill><a:srgbClr val="000000"/></a:solidFill></a:ln>"#;
    let drawn = [
        deck(|_| sp(2, BOX, "", &solid("1F3864"), "")),
        deck(|_| sp(2, BOX, "", "", &style(0, 1, "1F3864", "lt1"))),
        deck(|_| sp(2, BOX, "", outline, "")),
        deck(|_| sp(2, BOX, "", "<a:noFill/>", &style(1, 0, "1F3864", "lt1"))),
        deck(|_| {
            r#"<p:cxnSp><p:nvCxnSpPr><p:cNvPr id="2" name="Connector"/><p:cNvCxnSpPr/><p:nvPr/></p:nvCxnSpPr><p:spPr><a:xfrm><a:off x="914400" y="914400"/><a:ext cx="914400" cy="0"/></a:xfrm><a:prstGeom prst="line"><a:avLst/></a:prstGeom></p:spPr></p:cxnSp>"#.into()
        }),
        deck(|w| {
            let ink = w
                .ensure_rel(
                    SLIDE,
                    "http://schemas.microsoft.com/office/2011/relationships/inkAction",
                    "../ink/ink1.xml",
                    false,
                )
                .unwrap();
            w.stage("ppt/ink/ink1.xml", r##"<inkml:ink xmlns:inkml="http://www.w3.org/2003/InkML"><inkml:trace>1000 2000, 1010 2020, 1030 2030</inkml:trace></inkml:ink>"##);
            format!(
                r#"<p:contentPart xmlns:p14="{P14}" p14:bwMode="auto" r:id="{ink}"><p14:nvContentPartPr><p14:cNvPr id="2" name="Ink"/><p14:cNvContentPartPr/><p14:nvPr/></p14:nvContentPartPr><p14:xfrm><a:off x="914400" y="914400"/><a:ext cx="10800" cy="14400"/></p14:xfrm></p:contentPart>"#
            )
        }),
        deck(|w| smart_art(w, 2, "Only a diagram", Some("Only a diagram"))),
        deck(|_| ole(2, "")),
    ];
    for (i, d) in drawn.iter().enumerate() {
        assert!(flagged(d, "empty_slide").is_empty(), "case {i}");
    }
}

#[test]
fn low_contrast_reads_style_refs_table_styles_and_cards() {
    let row = |cells: &[(&str, &str)]| -> Vec<Option<String>> {
        cells
            .iter()
            .map(|(fill, text)| Some(para("", fill, text)))
            .collect()
    };
    let header = row(&[(WHITE, "Region"), (WHITE, "Total")]);
    let plain = row(&[("", "North"), ("", "12")]);
    let pale = vec![Some(para("", WHITE, "Pale total")), None];
    let top = |x: i64| (x, 228600, 2743200, 914400);
    let d = deck(|_| {
        [
            // fillRef paints the shape dark; fontRef makes its text white.
            sp(
                2,
                top(228600),
                "",
                "",
                &(style(0, 1, "1F3864", "lt1") + &body(&para("", "", "Styled"))),
            ),
            // fontRef's white on no fill is white on the white slide.
            sp(
                3,
                top(3276600),
                "",
                "",
                &(style(0, 0, "1F3864", "lt1") + &body(&para("", "", "Ghost"))),
            ),
            sp(
                4,
                top(6324600),
                "",
                "",
                &body(&para(r#" sz="1200""#, &solid("CCCCCC"), "Faint")),
            ),
            sp(5, top(9372600), "", "", &body(&para("", "", "Plain"))),
            table(6, &[&header, &plain, &pale]),
            // A dark card, white text on it, and the same text off it.
            sp(7, (0, 3429000, 6096000, 3429000), "", &solid("1F3864"), ""),
            sp(
                8,
                (457200, 4114800, 4572000, 914400),
                "",
                "",
                &body(&para("", WHITE, "On card")),
            ),
            sp(
                9,
                (6553200, 4114800, 4572000, 914400),
                "",
                "",
                &body(&para("", WHITE, "Off card")),
            ),
        ]
        .concat()
    });
    let report = audit(&d);
    let low = found(&report, "low_contrast");
    let shapes: Vec<_> = low.iter().map(|f| f.shape_id).collect();
    assert_eq!(shapes, ids(&[3, 4, 6, 9]), "{low:?}");
    // Light gray 12 pt on white: 1.61:1 against the 4.5:1 small text needs.
    let faint = low[1].contrast_ratio.unwrap();
    assert!((1.55..1.65).contains(&faint), "{faint}");
    assert!(low[1].message.contains("4.5:1"));
}

#[test]
fn shape_off_slide_uses_the_transformed_box() {
    let d = deck(|w| {
        let img = image(w, "image1.png", png());
        let bar = (1000000, 3000000, 10000000, 500000);
        let tall = (9000000, 2500000, 4000000, 1000000);
        let bleed = (-12700, -12700, 12217400, 6883400);
        [
            // A wide bar inside the margins pokes out once turned 45 degrees.
            sp(2, bar, r#" rot="2700000""#, "", ""),
            sp(3, bar, "", "", ""),
            // A frame past the right edge fits once turned 90 degrees.
            sp(4, tall, r#" rot="5400000""#, "", ""),
            sp(5, tall, "", "", ""),
            sp(6, (100000, 100000, 2000000, 1000000), r#" flipH="1" flipV="1""#, "", ""),
            // A group scaled 2x: one child stays inside, one runs past the edge.
            format!(
                r#"<p:grpSp><p:nvGrpSpPr><p:cNvPr id="7" name="Group"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr><a:xfrm><a:off x="10000000" y="5000000"/><a:ext cx="2000000" cy="1000000"/><a:chOff x="0" y="0"/><a:chExt cx="1000000" cy="500000"/></a:xfrm></p:grpSpPr>{}{}</p:grpSp>"#,
                sp(8, (0, 0, 500000, 250000), "", "", ""),
                sp(9, (1050000, 0, 100000, 250000), "", "", ""),
            ),
            // A full-bleed background picture is exempt, until turned.
            pic(10, &img, bleed, ""),
            pic(11, &img, bleed, r#" rot="5400000""#),
        ]
        .concat()
    });
    assert_eq!(flagged(&d, "shape_off_slide"), ids(&[2, 5, 9, 11]));
}

/// A bar chart added to `d`, and its shape ID.
fn with_chart(d: &PptxDeck, title: &str, series: &str, category: &str) -> (PptxDeck, u32) {
    let data = vec![ChartSeriesData {
        name: series.into(),
        categories: vec![category.into(), "Q2".into()],
        values: vec![Some(1.), Some(2.)],
        ..Default::default()
    }];
    let payload = ChartEditPayload {
        kind: Some(ChartKind::Col),
        title: Some(title.into()),
        workbook_bytes: Some(chart_workbook(d, None, ChartKind::Col, &data).unwrap()),
        series: Some(data),
        ..Default::default()
    };
    let before: Vec<u32> = d.shapes(256).unwrap().iter().map(|s| s.id).collect();
    let next = edited(
        d,
        PptxEdit::UpsertChart {
            slide_id: 256,
            shape_id: None,
            xfrm: Some(Transform2D {
                ext_cx: 3657600,
                ext_cy: 2743200,
                ..Default::default()
            }),
            payload: Box::new(payload),
        },
    );
    let id = next
        .shapes(256)
        .unwrap()
        .iter()
        .map(|s| s.id)
        .find(|id| !before.contains(id))
        .unwrap();
    (next, id)
}

#[test]
fn unreplaced_token_reads_diagrams_charts_fields_tables_and_notes() {
    let field = r#"<a:p><a:fld id="{B6F15528-21DE-4FAA-801E-634DDDAF4B2B}" type="footer"><a:rPr lang="en-US"/><a:t>{{footer}}</a:t></a:fld></a:p>"#;
    let d = deck(|w| {
        [
            // Both the model and its drawing hold the token: one finding.
            smart_art(w, 2, "Dear {{name}}", Some("Dear {{name}}")),
            smart_art(w, 3, "Final", Some("Final")),
            smart_art(w, 4, "Final", Some("Dear {{drawn}}")),
            sp(5, BOX, "", "", &body(field)),
            table(
                6,
                &[
                    &[Some(para("", "", "Name"))],
                    &[Some(para("", "", "{{cell}}"))],
                ],
            ),
            sp(7, BOX, "", "", &body(&para("", "", "Ready"))),
        ]
        .concat()
    });
    let (d, title) = with_chart(&d, "{{title}}", "Sales", "Q1");
    let (d, series) = with_chart(&d, "Revenue", "{{series}}", "Q1");
    let (d, category) = with_chart(&d, "Revenue", "Sales", "{{category}}");
    let (d, _) = with_chart(&d, "Revenue", "Sales", "Q1");
    let note = TextParagraph {
        runs: vec![TextRun {
            text: "Speaker {{note}}".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let d = edited(
        &d,
        PptxEdit::SetNotes {
            slide_id: 256,
            body: TextBody {
                paragraphs: vec![note],
                ..Default::default()
            },
        },
    );
    let mut want = ids(&[2, 4, 5, 6, title, series, category]);
    want.push(None);
    assert_eq!(flagged(&d, "unreplaced_token"), want);
}
