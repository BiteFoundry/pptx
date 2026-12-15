use bitefoundry_pptx::{
    xml_util::{NS_DML, REL_IMAGE, REL_TABLE_STYLES},
    *,
};
use cosmic_text::{
    skrifa::{raw::TableProvider, FontRef, MetadataProvider},
    FontSystem, SwashCache,
};
use pptx_cli::{audit::SlideAudit, ops::chart_workbook, render::*};
use std::{collections::HashSet, sync::Arc};

const SLIDE: &str = "ppt/slides/slide1.xml";
fn patch(deck: &PptxDeck, patch: &PackagePatch) -> PptxDeck {
    PptxDeck::from_bytes(
        deck.package().save_patched_to_bytes(patch).unwrap(),
        Default::default(),
    )
    .unwrap()
}

fn synthetic(content: &str, configure: impl FnOnce(&mut WorkingParts<'_>)) -> PptxDeck {
    let d = PptxDeck::blank().unwrap();
    let mut parts = WorkingParts::new(d.package());
    let xml = parts
        .read_utf8(SLIDE)
        .unwrap()
        .replace("</p:spTree>", &format!("{content}</p:spTree>"));
    parts.stage(SLIDE, xml);
    configure(&mut parts);
    patch(&d, &parts.into_patch_and_replay(false).unwrap().0)
}

fn render(d: &PptxDeck, fonts: &mut FontSystem) -> Vec<u8> {
    render_slide_rgba(
        d,
        256,
        960,
        540,
        fonts,
        &mut SwashCache::new(),
        &mut MediaCache::new(),
    )
    .unwrap()
}

fn pixel(data: &[u8], x: usize, y: usize) -> [u8; 4] {
    let start = 4 * (y * 960 + x);
    data[start..start + 4].try_into().unwrap()
}

fn runs(scene: &SlideScene) -> impl Iterator<Item = &ShapedTextRun> {
    scene.ops.iter().flat_map(|op| match op {
        SceneOp::DrawText { runs, .. } => runs.as_slice(),
        _ => &[],
    })
}

fn has_hangul_font(fonts: &FontSystem) -> bool {
    fonts.db().faces().any(|face| {
        fonts
            .db()
            .with_face_data(face.id, |bytes, index| {
                FontRef::from_index(bytes, index)
                    .ok()
                    .and_then(|f| f.charmap().map('매'))
                    .is_some()
            })
            .unwrap_or(false)
    })
}

#[test]
fn korean_glyphs_bounds_and_links() {
    let d = PptxDeck::open("tests/fixtures/deck_kr.pptx").unwrap();
    let mut fonts = FontSystem::new();
    let host_has_hangul = has_hangul_font(&fonts);
    let mut media = MediaCache::new();
    let mut swash = SwashCache::new();
    for slide in d.slides() {
        let id = slide.slide_id;
        let scene = SlideScene::build(&d, id, &mut fonts).unwrap();
        assert_eq!(scene.hit_bounds.len(), if id == 256 { 2 } else { 1 });
        assert!(scene.hit_bounds[0].is_text);
        let run = runs(&scene)
            .find(|r| r.text.contains(['매', '다']))
            .unwrap();
        assert!(!run.glyphs.is_empty(), "{run:?}");
        if host_has_hangul {
            assert!(run.glyphs.iter().any(|g| g.glyph_id != 0), "{run:?}");
        }
        let rgba = render_slide_rgba(&d, id, 960, 540, &mut fonts, &mut swash, &mut media).unwrap();
        assert_eq!(rgba.len(), 960 * 540 * 4);
        let colors: HashSet<_> = rgba[..960 * 140 * 4].as_chunks::<4>().0.iter().collect();
        if host_has_hangul {
            assert!(colors.len() > 8);
        } else {
            assert!(!colors.is_empty());
        }
    }
    // The original fixture has no link relationships.
    let action = HyperlinkAction::External("https://example.org/".into());
    let edit = PptxEdit::SetHyperlink {
        slide_id: 256,
        shape_id: 100000,
        paragraph: 0,
        run: 0,
        action: Some(action.clone()),
    };
    let linked = patch(&d, &d.apply_edits(&[edit], &Default::default()).unwrap().0);
    let scene = build_slide_scene(&linked, 256, &mut fonts).unwrap();
    assert!(!scene.links.is_empty());
    assert!(scene.links.iter().all(|l| l.target == action
        && l.rect_pt[2] > 0.
        && l.transform == scene.hit_bounds[0].transform));
}

#[test]
fn os_font_embedding_permission() {
    let fonts = FontSystem::new();
    if let Some(face) = fonts.db().faces().next() {
        fonts
            .db()
            .with_face_data(face.id, |bytes, i| {
                let f = FontRef::from_index(bytes, i).unwrap();
                let allowed = f.os2().is_ok_and(|os| os.fs_type() & 0x0302 == 0);
                assert_eq!(font_is_pdf_embeddable(bytes, i), allowed);
            })
            .unwrap();
    }
    assert!(!font_is_pdf_embeddable(&[], 0));
}

fn shape(id: u32, geom: &str, props: &str) -> String {
    format!(
        r#"<p:sp><p:nvSpPr><p:cNvPr id="{id}" name="item"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr>
    <p:spPr><a:xfrm><a:off x="{}" y="127000"/><a:ext cx="1016000" cy="762000"/></a:xfrm>
    <a:prstGeom prst="{geom}"/>{props}</p:spPr></p:sp>"#,
        (id - 2) * 1270000
    )
}

#[test]
fn layout_guides_and_decorative_blips_are_separate_from_slide_hits() {
    let mut fonts = FontSystem::new();
    let blank = PptxDeck::blank().unwrap();
    let scene = SlideScene::build(&blank, 256, &mut fonts).unwrap();
    assert_eq!(scene.placeholder_guides.len(), 2);
    assert_eq!(scene.placeholder_guides[0].kind, "ctrTitle");
    assert!(scene.placeholder_guides[0].rect_pt[2] > 0.);
    let layout = blank
        .slide_resolved(256)
        .unwrap()
        .slide
        .layout_part
        .unwrap();
    let slide = shape(2, "rect", "").replace(
        "<p:nvPr/>",
        r#"<p:nvPr><p:ph type="ctrTitle" idx="0"/></p:nvPr>"#,
    );
    let deck = synthetic(&slide, |w| {
        let mut png = tiny_skia::Pixmap::new(2, 2).unwrap();
        png.fill(tiny_skia::Color::from_rgba8(255, 0, 0, 255));
        w.stage("ppt/media/decoration.png", png.encode_png().unwrap());
        let rid = w
            .ensure_rel(&layout, REL_IMAGE, "../media/decoration.png", false)
            .unwrap();
        let decoration = shape(
            3,
            "ellipse",
            &format!(r#"<a:blipFill><a:blip r:embed="{rid}"/></a:blipFill>"#),
        );
        let xml = w
            .read_utf8(&layout)
            .unwrap()
            .replace("</p:spTree>", &format!("{decoration}</p:spTree>"));
        w.stage(&layout, xml);
    });
    let scene = SlideScene::build(&deck, 256, &mut fonts).unwrap();
    assert_eq!(scene.placeholder_guides.len(), 1);
    assert_eq!(scene.placeholder_guides[0].idx, Some(1));
    assert_eq!(scene.hit_bounds.len(), 1);
    assert_eq!(scene.hit_bounds[0].shape_id, 2);
    assert!(scene.links.is_empty());
    assert!(scene
        .ops
        .iter()
        .any(|op| matches!(op, SceneOp::PushClipPath(_))));
    let pixels = render(&deck, &mut fonts);
    assert_eq!(pixel(&pixels, 140, 40), [255, 0, 0, 255]);
    assert_eq!(pixel(&pixels, 101, 11), [255; 4]);
}

fn text_shape(id: u32, props: &str, style: &str, text: &str) -> String {
    shape(id, "rect", props).replace(
        "</p:sp>",
        &format!(
            "{style}<p:txBody><a:bodyPr/><a:p><a:r><a:t>{text}</a:t></a:r></a:p></p:txBody></p:sp>"
        ),
    )
}

#[test]
fn layout_decorations_never_take_slide_placeholder_styles() {
    let mut fonts = FontSystem::new();
    let blank = PptxDeck::blank().unwrap();
    let layout = blank
        .slide_resolved(256)
        .unwrap()
        .slide
        .layout_part
        .unwrap();
    // Shape IDs are per part: the layout's text box shares the title's ID 2.
    let title = text_shape(2, "", "", "Title").replace(
        "<p:nvPr/>",
        r#"<p:nvPr><p:ph type="ctrTitle" idx="0"/></p:nvPr>"#,
    );
    let deck = synthetic(&title, |w| {
        let xml = w.read_utf8(&layout).unwrap().replace(
            "</p:spTree>",
            &format!("{}</p:spTree>", text_shape(2, "", "", "Footer")),
        );
        w.stage(&layout, xml);
    });
    let scene = SlideScene::build(&deck, 256, &mut fonts).unwrap();
    // Shaping may split a word into runs.
    let size = |text: &str| {
        runs(&scene)
            .find(|r| !r.text.is_empty() && text.starts_with(r.text.as_str()))
            .unwrap()
            .size_pt
    };
    assert!(
        size("Footer") < size("Title"),
        "{} {}",
        size("Footer"),
        size("Title")
    );
    assert_eq!(scene.shape_op_ranges.len(), 1);
    let ops = scene.shape_op_ranges[&2].clone();
    assert!(scene.ops[ops].iter().any(|op| matches!(
        op,
        SceneOp::DrawText { runs, .. } if runs.iter().any(|r| r.text.starts_with("Ti"))
    )));
}

#[test]
fn style_font_ref_and_flipped_text() {
    let style = r#"<p:style><a:lnRef idx="0"><a:schemeClr val="accent1"/></a:lnRef><a:fillRef idx="1"><a:schemeClr val="accent1"/></a:fillRef><a:effectRef idx="0"><a:schemeClr val="accent1"/></a:effectRef><a:fontRef idx="minor"><a:schemeClr val="lt1"/></a:fontRef></p:style>"#;
    let xml = text_shape(2, "", style, "Light").replace("<a:xfrm>", r#"<a:xfrm flipH="1">"#);
    let deck = synthetic(&xml, |_| {});
    let scene = SlideScene::build(&deck, 256, &mut FontSystem::new()).unwrap();
    let run = runs(&scene).find(|r| r.text == "Light").unwrap();
    assert_eq!(run.color, [255; 4]);
    let mut matrix = None;
    let mut fill_matrix = None;
    for op in &scene.ops {
        match op {
            SceneOp::PushTransform(m) => matrix = Some(*m),
            SceneOp::FillPath { .. } if fill_matrix.is_none() => fill_matrix = matrix,
            SceneOp::DrawText { .. } => break,
            _ => {}
        }
    }
    assert!(fill_matrix.unwrap()[0] < 0., "geometry mirrors");
    assert!(matrix.unwrap()[0] > 0., "text stays readable");
}

#[test]
fn patterns_shadows_gradient_lines_and_svg_pictures() {
    let pattern = r#"<a:pattFill prst="dkVert"><a:fgClr><a:srgbClr val="FF0000"/></a:fgClr><a:bgClr><a:srgbClr val="0000FF"/></a:bgClr></a:pattFill>"#;
    let shadow = r#"<a:solidFill><a:srgbClr val="00FF00"/></a:solidFill><a:effectLst><a:outerShdw dist="190500" dir="2700000"><a:srgbClr val="000000"/></a:outerShdw></a:effectLst>"#;
    let line = r#"<a:noFill/><a:ln w="38100"><a:gradFill><a:gsLst><a:gs pos="0"><a:srgbClr val="FF0000"/></a:gs><a:gs pos="100000"><a:srgbClr val="0000FF"/></a:gs></a:gsLst><a:lin ang="0"/></a:gradFill></a:ln>"#;
    let xml = [
        shape(2, "rect", pattern),
        shape(3, "rect", shadow),
        shape(4, "rect", line),
    ]
    .concat();
    let base = synthetic(&xml, |_| {});
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10" fill="#ff00ff"/></svg>"##;
    let mut fallback = tiny_skia::Pixmap::new(2, 2).unwrap();
    fallback.fill(tiny_skia::Color::WHITE);
    let edit = PptxEdit::AddPicture {
        slide_id: 256,
        bytes: fallback.encode_png().unwrap(),
        svg_bytes: Some(svg.to_vec()),
        xfrm: Transform2D {
            off_x: 3 * 1270000,
            off_y: 127000,
            ext_cx: 1016000,
            ext_cy: 762000,
            ..Default::default()
        },
        alt_desc: None,
        alt_title: None,
        crop: None,
        effects: Default::default(),
    };
    let deck = patch(
        &base,
        &base.apply_edits(&[edit], &Default::default()).unwrap().0,
    );
    let mut fonts = FontSystem::new();
    let scene = SlideScene::build(&deck, 256, &mut fonts).unwrap();
    for kind in ["PatternFill", "EffectLayer", "GradientStroke", "DrawSvg"] {
        assert!(
            scene
                .ops
                .iter()
                .any(|op| format!("{op:?}").starts_with(kind)),
            "{kind}"
        );
    }
    let px = render(&deck, &mut fonts);
    let p = pixel(&px, 40, 40);
    assert!(p == [255, 0, 0, 255] || p == [0, 0, 255, 255], "{p:?}");
    assert_eq!(pixel(&px, 185, 75), [0, 0, 0, 255]);
    let (left, right) = (pixel(&px, 200, 40), pixel(&px, 280, 40));
    assert!(
        left[0] > left[2] && right[2] > right[0],
        "{left:?} {right:?}"
    );
    assert_eq!(pixel(&px, 340, 40), [255, 0, 255, 255]);
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("media.pdf");
    let pdf = pptx_cli::export::export_pdf(&deck, &out, &Default::default()).unwrap();
    assert_eq!(pdf.pages, 1);
    assert!(std::fs::read(&out).unwrap().starts_with(b"%PDF"));
}

#[test]
fn crlf_offsets_point_into_original_utf8() {
    let xml = shape(2, "rect", "").replace(
        "</p:sp>",
        "<p:txBody><a:bodyPr/><a:p><a:r><a:t>한&#13;&#10;글</a:t></a:r></a:p></p:txBody></p:sp>",
    );
    let deck = synthetic(&xml, |_| {});
    let scene = SlideScene::build(&deck, 256, &mut FontSystem::new()).unwrap();
    let last = runs(&scene).find(|r| r.text == "글").unwrap();
    assert_eq!(last.source_byte_span, 5..8);
}

#[test]
fn pdf_skips_empty_frame_and_draws_missing_media() {
    let xml = shape(
        2,
        "ellipse",
        r#"<a:blipFill><a:blip r:embed="missing"/></a:blipFill>"#,
    ) + r#"<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="3" name="empty"/></p:nvGraphicFramePr>
        <p:xfrm><a:off x="0" y="0"/><a:ext cx="0" cy="0"/></p:xfrm><a:graphic><a:graphicData uri="other"/></a:graphic></p:graphicFrame>"#;
    let deck = synthetic(&xml, |_| {});
    let scene = SlideScene::build(&deck, 256, &mut FontSystem::new()).unwrap();
    assert!(scene
        .ops
        .iter()
        .any(|op| matches!(op, SceneOp::PushClip([_, _, 0., 0.]))));
    assert!(scene
        .ops
        .iter()
        .any(|op| matches!(op,SceneOp::DrawImage{media_part,..} if media_part.is_empty())));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fallback.pdf");
    pptx_cli::export::export_pdf(&deck, &path, &Default::default()).unwrap();
    assert!(std::fs::read(path).unwrap().starts_with(b"%PDF-"));
}

#[test]
fn groups_gradients_connectors_and_merged_table() {
    let stops = r#"<a:gsLst><a:gs pos="0"><a:srgbClr val="FF0000"/></a:gs><a:gs pos="100000"><a:srgbClr val="0000FF"/></a:gs></a:gsLst>"#;
    let mut xml = shape(
        2,
        "roundRect",
        &format!(r#"<a:gradFill>{stops}<a:lin ang="0"/></a:gradFill>"#),
    );
    let star = shape(
        3,
        "star5",
        &format!(r#"<a:gradFill>{stops}<a:path path="circle"/></a:gradFill>"#),
    );
    let arrow = shape(
        4,
        "rightArrow",
        r#"<a:solidFill><a:schemeClr val="accent1"/></a:solidFill>"#,
    );
    xml += &format!(
        r#"
    <p:grpSp><p:nvGrpSpPr><p:cNvPr id="5" name="outer"/></p:nvGrpSpPr>
    <p:grpSpPr><a:xfrm rot="5400000" flipH="1"><a:off x="2540000" y="1270000"/><a:ext cx="3810000" cy="1270000"/>
    <a:chOff x="0" y="0"/><a:chExt cx="3810000" cy="1270000"/></a:xfrm></p:grpSpPr>
    <p:grpSp><p:nvGrpSpPr><p:cNvPr id="6" name="inner"/></p:nvGrpSpPr>
    <p:grpSpPr><a:xfrm flipV="1"><a:off x="0" y="0"/><a:ext cx="3810000" cy="1270000"/>
    <a:chOff x="0" y="0"/><a:chExt cx="3810000" cy="1270000"/></a:xfrm></p:grpSpPr>
    {star}{arrow}</p:grpSp></p:grpSp>
    <p:cxnSp><p:nvCxnSpPr><p:cNvPr id="7" name="connector"/></p:nvCxnSpPr>
    <p:spPr><a:xfrm><a:off x="127000" y="1905000"/><a:ext cx="1270000" cy="1270000"/></a:xfrm>
    <a:prstGeom prst="bentConnector3"/><a:ln w="25400"><a:solidFill><a:srgbClr val="000000"/></a:solidFill>
    <a:headEnd type="diamond"/><a:tailEnd type="triangle"/></a:ln></p:spPr></p:cxnSp>
    <p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="8" name="table"/></p:nvGraphicFramePr>
    <p:xfrm><a:off x="127000" y="3810000"/><a:ext cx="2540000" cy="762000"/></p:xfrm>
    <a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/table">
    <a:tbl><a:tblPr firstRow="1"><a:tableStyleId>test</a:tableStyleId></a:tblPr>
    <a:tblGrid><a:gridCol w="1270000"/><a:gridCol w="1270000"/></a:tblGrid>
    <a:tr h="762000"><a:tc gridSpan="2"><a:txBody><a:p><a:r><a:t>Merged</a:t></a:r></a:p></a:txBody></a:tc>
    <a:tc hMerge="1"/></a:tr></a:tbl></a:graphicData></a:graphic></p:graphicFrame>"#
    );
    let d = synthetic(&xml, |p| {
        p.ensure_rel(
            "ppt/presentation.xml",
            REL_TABLE_STYLES,
            "tableStyles.xml",
            false,
        )
        .unwrap();
        p.stage("ppt/tableStyles.xml",format!(r#"<a:tblStyleLst xmlns:a="{NS_DML}"><a:tblStyle styleId="test">
        <a:wholeTbl><a:tcStyle><a:fill><a:solidFill><a:srgbClr val="FFAABB"/></a:solidFill></a:fill></a:tcStyle></a:wholeTbl>
        <a:firstRow><a:tcTxStyle b="on"/><a:tcStyle><a:fill><a:solidFill><a:srgbClr val="00CC99"/></a:solidFill></a:fill></a:tcStyle></a:firstRow>
        </a:tblStyle></a:tblStyleLst>"#));
    });
    let mut fonts = FontSystem::new();
    let scene = SlideScene::build(&d, 256, &mut fonts).unwrap();
    assert_eq!(
        scene
            .hit_bounds
            .iter()
            .map(|v| v.shape_id)
            .collect::<Vec<_>>(),
        [2, 5, 6, 3, 4, 7, 8]
    );
    let [a, b, c, e, x, y] = scene.hit_bounds[3].transform;
    for (v, expected) in [a, b, c, e, x, y]
        .into_iter()
        .zip([0., -1., 1., 0., 310., 200.])
    {
        assert!((v - expected).abs() < 0.01, "{v} vs {expected}");
    }
    assert_eq!(scene.table_cells.len(), 1);
    let cell = &scene.table_cells[0];
    assert_eq!((cell.shape_id, cell.row, cell.col), (8, 0, 0));
    assert_eq!(cell.rect_pt, [0., 0., 200., 60.]);
    assert_eq!(cell.transform, scene.hit_bounds.last().unwrap().transform);
    assert!(runs(&scene).any(|r| r.text == "Merged" && r.bold));
    assert!(scene.ops.iter().any(|op| matches!(
        op,
        SceneOp::FillPath {
            fill: SceneFill::RadialGradient { .. },
            ..
        }
    )));
    assert_eq!(
        scene
            .ops
            .iter()
            .filter(|op| matches!(
                op,
                SceneOp::FillPath {
                    fill: SceneFill::Solid([0, 0, 0, 255]),
                    ..
                }
            ))
            .count(),
        2
    );
    let rgba = render(&d, &mut fonts);
    assert!(pixel(&rgba, 15, 40)[0] > pixel(&rgba, 65, 40)[0]);
    assert_ne!(pixel(&rgba, 340, 160), [255; 4]);
    assert_eq!(pixel(&rgba, 190, 340), [0, 204, 153, 255]);
}

#[test]
fn image_crop_decode_limits_and_cache_epochs() {
    let mut png = tiny_skia::Pixmap::new(8, 4).unwrap();
    for (i, pixel) in png.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
        pixel.copy_from_slice(if i % 8 < 4 {
            &[255, 0, 0, 255]
        } else {
            &[0, 0, 255, 255]
        });
    }
    let mut xml = String::new();
    for i in 0..4 {
        xml += &format!(
            r#"<p:pic><p:nvPicPr><p:cNvPr id="{}" name="image"/></p:nvPicPr>
            <p:blipFill><a:blip r:embed="image{i}"/><a:srcRect l="50000"/></p:blipFill>
            <p:spPr><a:xfrm><a:off x="{}" y="0"/><a:ext cx="1270000" cy="1270000"/></a:xfrm><a:prstGeom prst="ellipse"/></p:spPr></p:pic>"#,
            i + 2,
            i * 1270000
        );
    }
    let d = synthetic(&xml, |w| {
        let mut xml = w.read_utf8(SLIDE).unwrap();
        let big = tiny_skia::Pixmap::new(8193, 1)
            .unwrap()
            .encode_png()
            .unwrap();
        for (i, bytes) in [
            png.encode_png().unwrap(),
            big,
            b"broken".to_vec(),
            b"<svg/>".to_vec(),
        ]
        .into_iter()
        .enumerate()
        {
            let id = w
                .ensure_rel(SLIDE, REL_IMAGE, &format!("../media/img{i}.png"), false)
                .unwrap();
            w.stage(&format!("ppt/media/img{i}.png"), bytes);
            xml = xml.replace(&format!("image{i}"), &id);
        }
        w.stage(SLIDE, xml);
    });
    let mut cache = MediaCache::new();
    let key = "ppt/media/img0.png";
    let first = cache.get(&d, 1, key).clone();
    assert_eq!(first.pixmap.unwrap().width(), 8);
    assert!(Arc::ptr_eq(
        &first.raw_bytes,
        &cache.get(&d, 1, key).raw_bytes
    ));
    assert!(!Arc::ptr_eq(
        &first.raw_bytes,
        &cache.get(&d, 2, key).raw_bytes
    ));
    for i in 1..4 {
        assert!(cache
            .get(&d, 1, &format!("ppt/media/img{i}.png"))
            .pixmap
            .is_none());
    }
    let current = cache.get(&d, 2, key).raw_bytes.clone();
    for epoch in 3..=66 {
        cache.get(&d, epoch, key);
    }
    assert!(!Arc::ptr_eq(&current, &cache.get(&d, 2, key).raw_bytes));
    let pixels = render(&d, &mut FontSystem::new());
    assert_eq!(pixel(&pixels, 25, 30), [0, 0, 255, 255]);
    assert_eq!(pixel(&pixels, 1, 1), [255; 4]);
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("images.pdf");
    assert_eq!(
        pptx_cli::export::export_pdf(&d, &output, &Default::default())
            .unwrap()
            .pages,
        1
    );
    for x in [120, 220, 320] {
        assert_eq!(pixel(&pixels, x, 30), [233, 238, 244, 255]);
    }
}

#[test]
fn chart_families_are_vector_scenes() {
    use ChartGrouping::*;
    use ChartKind::*;
    let deck = PptxDeck::blank().unwrap();
    let mut edits = vec![];
    for (i, (kind, grouping)) in [
        (Col, Clustered),
        (Bar, Stacked),
        (Line, Standard),
        (Area, PercentStacked),
        (Pie, Standard),
        (Doughnut, Standard),
        (Scatter, Standard),
    ]
    .into_iter()
    .enumerate()
    {
        let series: Vec<_> = ["East", "West"]
            .into_iter()
            .map(|s| ChartSeriesData {
                name: s.into(),
                categories: vec!["Jan".into(), "Feb".into(), "Mar".into()],
                values: if s == "East" {
                    vec![Some(2.), Some(8.), Some(4.)]
                } else {
                    vec![Some(6.), Some(3.), Some(5.)]
                },
                x_values: vec![Some(0.), Some(2.), Some(7.)],
                color: None,
                ..Default::default()
            })
            .collect();
        edits.push(PptxEdit::UpsertChart {
            slide_id: 256,
            shape_id: None,
            xfrm: Some(Transform2D {
                off_x: (i % 4) as i64 * 240 * 12700,
                off_y: (i / 4) as i64 * 240 * 12700,
                ext_cx: 240 * 12700,
                ext_cy: 220 * 12700,
                ..Default::default()
            }),
            payload: Box::new(ChartEditPayload {
                kind: Some(kind),
                grouping: Some(grouping),
                title: Some(format!("{kind:?}")),
                workbook_bytes: Some(chart_workbook(&deck, None, kind, &series).unwrap()),
                series: Some(series),
                ..Default::default()
            }),
        });
    }
    let d = patch(
        &deck,
        &deck.apply_edits(&edits, &Default::default()).unwrap().0,
    );
    let mut fonts = FontSystem::new();
    let scene = SlideScene::build(&d, 256, &mut fonts).unwrap();
    assert_eq!(scene.hit_bounds.len(), 7);
    let part = d
        .charts(256)
        .unwrap()
        .into_iter()
        .find(|c| c.kind == Line)
        .unwrap()
        .part_path;
    let mut parts = WorkingParts::new(d.package());
    let xml = parts
        .read_utf8(&part)
        .unwrap()
        .replace("lineChart", "surfaceChart");
    parts.stage(&part, xml);
    let unsupported = patch(&d, &parts.into_patch_and_replay(false).unwrap().0);
    let fallback = SlideScene::build(&unsupported, 256, &mut fonts).unwrap();
    assert!(runs(&fallback).any(|r| r.text == "surfaceChart"));
    assert!(!scene
        .ops
        .iter()
        .any(|op| matches!(op, SceneOp::DrawImage { .. })));
    let pixels = render(&d, &mut fonts);
    for (i, name) in ["Col", "Bar", "Line", "Area", "Pie", "Doughnut", "Scatter"]
        .into_iter()
        .enumerate()
    {
        assert!(runs(&scene).any(|r| r.text == name), "{name}");
        let (x, y) = (i % 4 * 240, i / 4 * 240);
        assert!(
            (y + 30..y + 180).any(|v| (x..x + 240).any(|u| {
                let [r, g, b, _] = pixel(&pixels, u, v);
                r < g && b.saturating_sub(r) > 85
            })),
            "{name}"
        );
    }
}

#[test]
fn exact_autofit_and_numbering() {
    let mut xml = String::new();
    for (i, fit) in [
        "<a:noAutofit/>",
        r#"<a:normAutofit fontScale="50000" lnSpcReduction="20000"/>"#,
        "<a:spAutoFit/>",
        r#"<a:normAutofit fontScale="50000"/>"#,
        r#"<a:normAutofit fontScale="50000" lnSpcReduction="20000"/>"#,
    ]
    .into_iter()
    .enumerate()
    {
        xml += &format!(
            r#"<p:sp><p:nvSpPr><p:cNvPr id="{}" name="fit"/></p:nvSpPr>
        <p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="5080000" cy="{}"/></a:xfrm></p:spPr>
        <p:txBody><a:bodyPr tIns="0" bIns="0">{fit}</a:bodyPr><a:p><a:r><a:rPr sz="4000"/><a:t>Size</a:t></a:r></a:p></p:txBody></p:sp>"#,
            i + 2,
            if i >= 3 { 12700 } else { 381000 }
        );
    }
    xml += r#"<p:sp><p:nvSpPr><p:cNvPr id="7" name="list"><a:hlinkClick action="ppaction://hlinkshowjump?jump=nextslide"/></p:cNvPr></p:nvSpPr>
        <p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="5080000" cy="5080000"/></a:xfrm></p:spPr>
        <p:txBody><a:bodyPr anchor="ctr"/><a:lstStyle><a:lvl1pPr><a:buChar char="-"/></a:lvl1pPr>
        <a:lvl2pPr><a:buChar char="*"/></a:lvl2pPr></a:lstStyle><a:p><a:pPr><a:buAutoNum type="romanUcPeriod" startAt="4"/></a:pPr><a:r><a:t>item</a:t></a:r></a:p>
        <a:p><a:pPr lvl="1"/><a:r><a:t>child</a:t></a:r></a:p>
        <a:p><a:pPr><a:buAutoNum type="romanUcPeriod"/></a:pPr><a:r><a:t>item</a:t></a:r></a:p>
        <a:p><a:pPr><a:buNone/></a:pPr><a:r><a:t>plain</a:t></a:r></a:p></p:txBody></p:sp>"#;
    let d = synthetic(&xml, |_| {});
    let s = SlideScene::build(&d, 256, &mut FontSystem::new()).unwrap();
    assert_eq!(
        runs(&s).take(5).map(|r| r.size_pt).collect::<Vec<_>>(),
        [40., 20., 40., 20., 20.]
    );
    assert_eq!(
        s.overflows.iter().map(|o| o.shape_id).collect::<Vec<_>>(),
        [2, 5, 6]
    );
    assert!(
        (s.overflows[0].content_height_pt / 2. - s.overflows[1].content_height_pt).abs() < 0.01
    );
    assert!(
        (s.overflows[1].content_height_pt * 0.8 - s.overflows[2].content_height_pt).abs() < 0.01
    );
    assert!(
        matches!(&s.links[0].target,HyperlinkAction::Builtin(target) if target.ends_with("nextslide"))
    );
    let list: String = runs(&s).skip(5).map(|r| r.text.as_str()).collect();
    assert_eq!(list, "IV. item* childV. itemplain");
    let audit = SlideAudit::run(&d).unwrap();
    assert_eq!(
        audit
            .findings
            .iter()
            .filter(|f| f.check == "text_overflow")
            .map(|f| f.shape_id)
            .collect::<Vec<_>>(),
        [Some(2), Some(5), Some(6)]
    );
}

#[test]
fn backgrounds_and_transformed_clipping() {
    use bitefoundry_pixel_ui::PixelSurface;
    let deck = synthetic("", |p| {
        let mut pix = tiny_skia::Pixmap::new(2, 2).unwrap();
        pix.fill(tiny_skia::Color::from_rgba8(20, 60, 125, 255));
        p.stage("ppt/media/bg.png", pix.encode_png().unwrap());
        let rel_id = p
            .ensure_rel(SLIDE, REL_IMAGE, "../media/bg.png", false)
            .unwrap();
        shapes::set_slide_background(p, SLIDE, &FillSpec::Blip { rel_id, crop: None }).unwrap();
    });
    let mut fonts = FontSystem::new();
    let pixels = render(&deck, &mut fonts);
    assert_eq!(pixel(&pixels, 400, 320), [20, 60, 125, 255]);
    let edit = PptxEdit::SetSlideBackground {
        slide_id: 256,
        fill: FillSpec::Gradient {
            stops: vec![
                (0, ColorSpec::Srgb([255, 0, 0], vec![])),
                (100000, ColorSpec::Srgb([0, 0, 255], vec![])),
            ],
            angle_60k: Some(0),
            path: None,
        },
    };
    let d = patch(
        &deck,
        &deck.apply_edits(&[edit], &Default::default()).unwrap().0,
    );
    let mut scene = SlideScene::build(&d, 256, &mut fonts).unwrap();
    scene.ops.extend([
        SceneOp::PushClip([0., 0., 180., 100.]),
        SceneOp::PushTransform([0., 1., -1., 0., 140., 20.]),
        SceneOp::PushClip([0., 0., 120., 60.]),
        SceneOp::FillPath {
            path: geom_paths::preset_geom_path("rect", &[], 180., 180.).outline(),
            fill: SceneFill::Solid([0, 255, 0, 255]),
            even_odd: false,
        },
        SceneOp::PopClip,
        SceneOp::PopTransform,
        SceneOp::PopClip,
    ]);
    let mut data = vec![0; 960 * 540 * 4];
    render_scene_to_surface(
        &scene,
        &d,
        1,
        &mut MediaCache::new(),
        &mut fonts,
        &mut SwashCache::new(),
        &mut PixelSurface::new(&mut data, 960, 540),
        [60., 30., 480., 270.],
    );
    assert_eq!(pixel(&data, 20, 20), [0; 4]);
    assert_eq!(pixel(&data, 120, 60), [0, 255, 0, 255]);
    assert_eq!(pixel(&data, 120, 90)[1], 0);
    assert!(pixel(&data, 80, 80)[0] > pixel(&data, 500, 80)[0]);
}

#[test]
fn empty_and_rotated_clips_do_not_leak() {
    use bitefoundry_pixel_ui::PixelSurface;
    let deck = PptxDeck::blank().unwrap();
    let mut fonts = FontSystem::new();
    let mut scene = SlideScene::build(&deck, 256, &mut fonts).unwrap();
    let rect = geom_paths::preset_geom_path("rect", &[], 960., 540.).outline();
    scene.ops.extend([
        // Disjoint nested clips form an empty clip: red fill must not paint anywhere.
        SceneOp::PushClip([10., 10., 40., 40.]),
        SceneOp::PushClip([100., 10., 40., 40.]),
        SceneOp::FillPath {
            path: rect.clone(),
            fill: SceneFill::Solid([255, 0, 0, 255]),
            even_odd: false,
        },
        SceneOp::PopClip,
        SceneOp::PopClip,
        // 45-degree rotated 100x100 clip centered near (300, 200): center is inside,
        // axis-aligned bounding-box corner (300 - 65, 200 - 65) is outside the diamond.
        SceneOp::PushTransform([
            std::f32::consts::FRAC_1_SQRT_2,
            std::f32::consts::FRAC_1_SQRT_2,
            -std::f32::consts::FRAC_1_SQRT_2,
            std::f32::consts::FRAC_1_SQRT_2,
            300.,
            200.,
        ]),
        SceneOp::PushClip([-50., -50., 100., 100.]),
        SceneOp::FillPath {
            path: geom_paths::preset_geom_path("rect", &[], 200., 200.).outline(),
            fill: SceneFill::Solid([0, 200, 0, 255]),
            even_odd: false,
        },
        SceneOp::PopClip,
        SceneOp::PopTransform,
    ]);
    let mut data = vec![0; 960 * 540 * 4];
    render_scene_to_surface(
        &scene,
        &deck,
        deck.package().revision(),
        &mut MediaCache::new(),
        &mut fonts,
        &mut SwashCache::new(),
        &mut PixelSurface::new(&mut data, 960, 540),
        [0., 0., 960., 540.],
    );
    assert_ne!(pixel(&data, 20, 20), [255, 0, 0, 255]);
    assert_ne!(pixel(&data, 120, 20), [255, 0, 0, 255]);
    // Inside the rotated rect (x,y) = (10,10) in local coords -> ~(300, 214).
    assert_eq!(pixel(&data, 300, 214), [0, 200, 0, 255]);
    // Outside the rotated rect inside its AABB corner -> must not be green.
    assert_ne!(pixel(&data, 240, 140), [0, 200, 0, 255]);
}

#[test]
fn custom_paths_and_presets() {
    use geom_paths::*;
    let outline = CustomPath {
        w: Some(10),
        h: Some(20),
        xml_cmds: r#"<a:moveTo><a:pt x="1" y="2"/></a:moveTo><a:lnTo><a:pt x="3" y="4"/></a:lnTo><a:quadBezTo><a:pt x="5" y="6"/><a:pt x="7" y="8"/></a:quadBezTo><a:close/>"#.into(),
        ..Default::default()
    };
    let shade = CustomPath {
        fill: Some("darken".into()),
        stroke: Some(false),
        ..outline.clone()
    };
    let rect = CustomTextRect {
        l: "l".into(),
        t: "vc".into(),
        r: "r".into(),
        b: "b".into(),
    };
    let g = custom_geom_paths(&[outline, shade], Some(&rect), 100., 100.);
    assert_eq!(
        g.paths[0].cmds,
        [
            PathCmd::MoveTo(10., 10.),
            PathCmd::LineTo(30., 20.),
            PathCmd::QuadTo(50., 30., 70., 40.),
            PathCmd::Close
        ]
    );
    assert_eq!(
        (g.paths[1].fill_mode, g.paths[1].stroke),
        (PathFillMode::Darken, false)
    );
    assert_eq!(g.text_rect, Some([0., 50., 100., 50.]));
    for name in [
        "ellipse",
        "triangle",
        "rtTriangle",
        "diamond",
        "parallelogram",
        "trapezoid",
        "pentagon",
        "hexagon",
        "octagon",
        "chevron",
        "homePlate",
        "plus",
        "star5",
        "leftRightArrow",
        "upDownArrow",
        "curvedConnector5",
        "wedgeRoundRectCallout",
    ] {
        let path = preset_geom_path(name, &[], 120., 70.).outline();
        assert_ne!(path, preset_geom_path("rect", &[], 120., 70.).outline());
        assert!(to_tiny_skia_path(&path).is_some());
    }
}
