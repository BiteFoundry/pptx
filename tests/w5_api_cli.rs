//! Stage 2C API and CLI surface: chart kinds, text, line and picture styling,
//! tables, slide options, exports, the read enrichments and the multi-file CLI
//! commands.
use bitefoundry_mcp::DEFAULT_MAX_OUTPUT_CHARS;
use bitefoundry_pptx::{
    media::sniff_image, xml_util::REL_DIAGRAM_DATA, AnimationClass, AnimationTrigger, BulletSpec,
    ColorSpec, CropRect, FillSpec, PptxDeck, ShapeKind, ShapeLock, ShapeNode, TextAlign,
    TextAnchor, TextBody, WorkingParts,
};
use pptx_cli::{api, ops::PathScope};
use serde_json::{json, Value};
use std::{fs, path::Path, process::Command};

const BIN: &str = env!("CARGO_BIN_EXE_pptx");

fn exec(root: &Path, name: &str, mut args: Value) -> pptx_cli::ops::Result<Value> {
    if args.get("path").is_none() {
        args["path"] = json!("a.pptx")
    }
    let scope = PathScope::new(Some(root))?;
    let out = api::execute(&scope, name, &args, DEFAULT_MAX_OUTPUT_CHARS)?;
    Ok(out.structured_content.unwrap())
}

fn call(root: &Path, name: &str, args: Value) -> Value {
    exec(root, name, args.clone()).unwrap_or_else(|e| panic!("{name} {args}: {e}"))
}

fn new_root() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    call(d.path(), "new", json!({}));
    d
}

fn open(root: &Path, name: &str) -> PptxDeck {
    PptxDeck::from_bytes(fs::read(root.join(name)).unwrap(), Default::default()).unwrap()
}

/// The newest top-level shape on slide 256.
fn last(root: &Path) -> ShapeNode {
    let shapes = open(root, "a.pptx").shapes(256).unwrap();
    shapes.into_iter().max_by_key(|s| s.id).unwrap()
}

fn shape(root: &Path, id: u32) -> ShapeNode {
    let shapes = open(root, "a.pptx").shapes(256).unwrap();
    shapes.into_iter().find(|s| s.id == id).unwrap()
}

fn text_of(s: &ShapeNode) -> TextBody {
    match &s.kind {
        ShapeKind::Shape { text: Some(t), .. } => (**t).clone(),
        other => panic!("no text: {other:?}"),
    }
}

fn rgb(r: u8, g: u8, b: u8) -> FillSpec {
    FillSpec::Solid(ColorSpec::Srgb([r, g, b], vec![]))
}

#[test]
fn chart_kinds_are_strict_and_bubble_round_trips() {
    let d = new_root();
    let root = d.path();
    let series = json!([{"name":"s","categories":["a","b"],"values":[1,2]}]);
    let bogus = exec(
        root,
        "chart",
        json!({"action":"upsert","slide_id":256,"kind":"bogus","series":series}),
    );
    let err = bogus.unwrap_err().to_string();
    assert!(err.contains("kind"), "{err}");
    assert!(open(root, "a.pptx").charts(256).unwrap().is_empty());
    for kind in ["waterfall", "radar"] {
        call(
            root,
            "chart",
            json!({"action":"upsert","slide_id":256,"kind":kind,"series":series}),
        );
    }
    call(
        root,
        "chart",
        json!({"action":"upsert","slide_id":256,"kind":"bubble","legend":"b","data_labels":true,
            "series":[{"name":"z","x_values":[1,2],"values":[3,4],"bubble_sizes":[5,6]}]}),
    );
    for bad in [
        json!({"action":"upsert","slide_id":256,"kind":"bubble","series":[{"name":"z","categories":["a"],"values":[1]}]}),
        json!({"action":"upsert","slide_id":256,"kind":"col","series":[{"name":"z","categories":["a"],"values":[1],"bubble_sizes":[2]}]}),
    ] {
        assert!(exec(root, "chart", bad).is_err());
    }
    let charts = call(root, "list-charts", json!({}))["charts"].clone();
    let kinds: Vec<_> = charts
        .as_array()
        .unwrap()
        .iter()
        .map(|c| &c["kind"])
        .collect();
    assert_eq!(
        kinds,
        [&json!("Waterfall"), &json!("Radar"), &json!("Bubble")]
    );
    let bubble = &charts[2];
    assert_eq!(bubble["series"][0]["x_values"], json!([1.0, 2.0]));
    assert_eq!(bubble["series"][0]["bubble_sizes"], json!([5.0, 6.0]));
    assert_eq!(bubble["legend"]["position"], "b");
    assert_eq!(bubble["data_labels"]["show_value"], true);
}

#[test]
fn text_formatting_sets_and_restyles() {
    let d = new_root();
    let root = d.path();
    call(
        root,
        "shape",
        json!({"action":"add","slide_id":256,"text":"one"}),
    );
    let id = last(root).id;
    call(
        root,
        "text",
        json!({"action":"set","slide_id":256,"shape_id":id,"text":"x\ny","italic":true,
            "underline":true,"strike":true,"align":"center","bullet":"number","level":2,"font":"Noto Sans"}),
    );
    let body = text_of(&shape(root, id));
    assert_eq!(body.paragraphs.len(), 2);
    for p in &body.paragraphs {
        assert_eq!(p.level, 2);
        assert_eq!(p.style.align, Some(TextAlign::Center));
        assert!(matches!(p.style.bullet, Some(BulletSpec::AutoNum { .. })));
        let s = &p.runs[0].style;
        assert_eq!(s.italic, Some(true));
        assert_eq!(s.underline.as_deref(), Some("sng"));
        assert_eq!(s.strike.as_deref(), Some("sngStrike"));
        assert_eq!(s.latin.as_deref(), Some("Noto Sans"));
    }
    // Without text, the existing runs keep their text and gain the new formatting.
    call(
        root,
        "text",
        json!({"action":"set","slide_id":256,"shape_id":id,"bold":true,"italic":false,"align":"right","bullet":"none"}),
    );
    let body = text_of(&shape(root, id));
    let p = &body.paragraphs[1];
    assert_eq!(p.runs[0].text, "y");
    assert_eq!(
        (p.runs[0].style.bold, p.runs[0].style.italic),
        (Some(true), Some(false))
    );
    assert_eq!((p.level, &p.style.align), (2, &Some(TextAlign::Right)));
    assert_eq!(p.style.bullet, Some(BulletSpec::None));
    assert_eq!(p.runs[0].style.latin.as_deref(), Some("Noto Sans"));
}

#[test]
fn svg_pictures_get_a_png_fallback_crop_and_effects() {
    let d = new_root();
    let root = d.path();
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 40 20"><rect width="40" height="20" fill="#e33"/></svg>"##;
    fs::write(root.join("art.svg"), svg).unwrap();
    call(
        root,
        "picture",
        json!({"slide_id":256,"picture_path":"art.svg","xfrm":{"ext_cx":4000000,"ext_cy":2000000},
            "crop":{"left":10000,"right":5000},"alt_title":"T","alt_desc":"D","grayscale":true,"opacity":0.5}),
    );
    let pic = last(root);
    let deck = open(root, "a.pptx");
    let ShapeKind::Picture {
        part_path,
        svg_part_path,
        crop,
        effects,
        ..
    } = &pic.kind
    else {
        panic!("{pic:?}")
    };
    let png = deck.package().read_part(part_path).unwrap();
    let info = sniff_image(&png).unwrap();
    assert_eq!(
        (info.mime, info.width, info.height),
        ("image/png", 1024, 512)
    );
    let stored = deck
        .package()
        .read_part(svg_part_path.as_ref().unwrap())
        .unwrap();
    assert_eq!(stored, svg);
    assert_eq!(
        *crop,
        Some(CropRect {
            left: 10000,
            top: 0,
            right: 5000,
            bottom: 0
        })
    );
    assert!(effects.grayscale);
    assert_eq!(effects.alpha_mod_fix, Some(50_000));
    assert_eq!(
        (pic.alt_title.as_deref(), pic.alt_desc.as_deref()),
        (Some("T"), Some("D"))
    );
    // Updating needs no new image.
    call(
        root,
        "picture",
        json!({"slide_id":256,"shape_id":pic.id,"grayscale":false,"opacity":1,"alt_desc":"E"}),
    );
    let pic = shape(root, pic.id);
    let ShapeKind::Picture {
        effects,
        svg_part_path,
        ..
    } = &pic.kind
    else {
        panic!()
    };
    assert!(!effects.grayscale && effects.alpha_mod_fix.is_none() && svg_part_path.is_some());
    assert_eq!(pic.alt_desc.as_deref(), Some("E"));
    assert!(exec(root, "picture", json!({"slide_id":256})).is_err());
}

#[test]
fn shape_lines_locks_and_media() {
    let d = new_root();
    let root = d.path();
    call(
        root,
        "shape",
        json!({"action":"add","slide_id":256,"text":"s","line_color":"FF0000","line_width_pt":2,
            "dash":"lg-dash-dot","head_end":"triangle","tail_end":"oval"}),
    );
    let s = last(root);
    let ShapeKind::Shape { line: Some(l), .. } = &s.kind else {
        panic!("{s:?}")
    };
    assert_eq!(
        (&l.fill, l.width_emu, l.dash.as_deref()),
        (&rgb(255, 0, 0), Some(25_400), Some("lgDashDot"))
    );
    assert_eq!(l.head.as_ref().unwrap().kind, "triangle");
    assert_eq!(l.tail.as_ref().unwrap().kind, "oval");
    assert!(exec(
        root,
        "shape",
        json!({"action":"update","slide_id":256,"shape_id":s.id,"dash":"wavy"})
    )
    .is_err());

    call(
        root,
        "shape",
        json!({"action":"lock","slide_id":256,"shape_id":s.id}),
    );
    let locks = shape(root, s.id).locks;
    assert!(locks.no_move && locks.no_resize && locks.no_rot && !locks.no_select);
    call(
        root,
        "shape",
        json!({"action":"lock","slide_id":256,"shape_id":s.id,"lock":false}),
    );
    assert_eq!(shape(root, s.id).locks, ShapeLock::default());

    call(
        root,
        "shape",
        json!({"action":"add","slide_id":256,"text":"t"}),
    );
    let other = last(root).id;
    call(
        root,
        "connector",
        json!({"slide_id":256,"start_id":s.id,"end_id":other,"color":"0000FF","dash":"sys-dash","tail_end":"arrow","line_width_pt":1.5}),
    );
    let ShapeKind::Connector { line: Some(l), .. } = last(root).kind else {
        panic!()
    };
    assert_eq!(
        (&l.fill, l.width_emu, l.dash.as_deref()),
        (&rgb(0, 0, 255), Some(19_050), Some("sysDash"))
    );
    assert_eq!(l.tail.unwrap().kind, "arrow");

    let mut mp4 = vec![0, 0, 0, 0x18];
    mp4.extend(b"ftypmp42\0\0\0\0mp42isom");
    mp4.extend([0; 64]);
    fs::write(root.join("clip.mp4"), mp4).unwrap();
    call(
        root,
        "shape",
        json!({"action":"media","slide_id":256,"media_path":"clip.mp4","xfrm":{"ext_cx":1600000,"ext_cy":900000}}),
    );
    let page = call(root, "get", json!({"slide_id":256}));
    let shapes = page["slides"][0]["shapes"].as_array().unwrap();
    let media = shapes.iter().find(|s| s.get("media").is_some()).unwrap();
    assert_eq!(media["kind"], "picture");
    assert_eq!(media["media"], json!({"kind":"video","mime":"video/mp4"}));
    let listed = call(root, "list-media", json!({}))["media"].clone();
    assert!(listed
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["mime"] == "video/mp4"));
    let locked = shapes.iter().find(|v| v["shape_id"] == s.id).unwrap();
    assert!(locked.get("locks").is_none());
}

#[test]
fn table_styles_sizes_and_cell_formatting() {
    let d = new_root();
    let root = d.path();
    call(
        root,
        "table",
        json!({"slide_id":256,"rows":[["a","b"],["c","d"]],"xfrm":{"ext_cx":4000000,"ext_cy":1000000}}),
    );
    let tid = open(root, "a.pptx").tables(256).unwrap()[0].0;
    let style_id = "{5C22544A-7EE6-4342-B048-85BDC9FD1C3A}";
    call(
        root,
        "table",
        json!({"action":"style","slide_id":256,"shape_id":tid,"style_id":style_id,"header_row":true,
            "band_rows":true,"row":0,"row_height_emu":600000}),
    );
    call(
        root,
        "table",
        json!({"action":"style","slide_id":256,"shape_id":tid,"col":1,"col_width_emu":2500000}),
    );
    call(
        root,
        "table",
        json!({"action":"set-cell","slide_id":256,"shape_id":tid,"row":1,"col":0,"text":"z","fill":"00FF00",
            "align":"right","valign":"middle","line_color":"0000FF","line_width_pt":1}),
    );
    let t = open(root, "a.pptx").tables(256).unwrap().remove(0).1;
    assert_eq!(t.style_id.as_deref(), Some(style_id));
    assert!(t.first_row && t.band_row);
    assert_eq!(
        (t.rows[0].height_emu, t.rows[1].height_emu),
        (600_000, 500_000)
    );
    assert_eq!(t.cols_emu, [2_000_000, 2_500_000]);
    let cell = &t.rows[1].cells[0];
    assert_eq!(cell.fill, rgb(0, 255, 0));
    assert_eq!(cell.anchor, Some(TextAnchor::Center));
    assert_eq!(cell.text.paragraphs[0].style.align, Some(TextAlign::Right));
    assert_eq!(cell.text.paragraphs[0].runs[0].text, "z");
    for side in ["lnL", "lnR", "lnT", "lnB"] {
        assert_eq!(cell.borders[side].fill, rgb(0, 0, 255));
        assert_eq!(cell.borders[side].width_emu, Some(12_700));
    }
    assert_ne!(t.rows[0].cells[0].fill, rgb(0, 255, 0));
    let out = json!({"action":"style","slide_id":256,"shape_id":tid,"row":5,"fill":"000000"});
    assert!(exec(root, "table", out).is_err());
}

#[test]
fn slide_size_footer_animation_master_and_comment_edit() {
    let d = new_root();
    let root = d.path();
    call(root, "slide", json!({"action":"size","preset":"4:3"}));
    let size = open(root, "a.pptx").summary().slide_size.clone();
    assert_eq!(
        (size.cx_emu, size.cy_emu, size.kind.as_deref()),
        (9_144_000, 6_858_000, Some("screen4x3"))
    );
    call(
        root,
        "slide",
        json!({"action":"size","preset":"10000000x5000000"}),
    );
    assert_eq!(open(root, "a.pptx").summary().slide_size.cx_emu, 10_000_000);
    assert!(exec(root, "slide", json!({"action":"size","preset":"10x10"})).is_err());

    call(
        root,
        "slide",
        json!({"action":"header-footer","slide_id":256,"footer":"Foot","slide_number":true}),
    );
    let hf = open(root, "a.pptx").header_footer(Some(256)).unwrap();
    assert!(hf.ftr && hf.sld_num);
    assert_eq!(hf.ftr_text.as_deref(), Some("Foot"));

    for text in ["a", "b"] {
        call(
            root,
            "shape",
            json!({"action":"add","slide_id":256,"text":text}),
        );
    }
    let b = last(root).id;
    let a = b - 1;
    call(
        root,
        "slide",
        json!({"action":"animation","slide_id":256,"shape_id":a}),
    );
    call(
        root,
        "slide",
        json!({"action":"animation","slide_id":256,"shape_id":b,"preset":"pulse","trigger":"after"}),
    );
    let anims = open(root, "a.pptx").slide_animations(256).unwrap();
    assert_eq!(anims.len(), 2);
    assert_eq!(
        (anims[0].target_shape_id, anims[0].class),
        (a, AnimationClass::Entrance)
    );
    assert_eq!(
        (anims[1].class, anims[1].trigger),
        (AnimationClass::Emphasis, AnimationTrigger::AfterPrev)
    );
    call(
        root,
        "slide",
        json!({"action":"animation","slide_id":256,"ctn_id":anims[1].ctn_id,"index":0}),
    );
    let anims = open(root, "a.pptx").slide_animations(256).unwrap();
    assert_eq!(anims[0].target_shape_id, b);
    call(
        root,
        "slide",
        json!({"action":"delete-animation","slide_id":256,"ctn_id":anims[1].ctn_id}),
    );
    assert_eq!(open(root, "a.pptx").slide_animations(256).unwrap().len(), 1);

    let layout = open(root, "a.pptx").layouts()[0].part_path.clone();
    call(
        root,
        "slide",
        json!({"action":"master","layout_part":layout,"name":"Renamed","fill":"112233"}),
    );
    let deck = open(root, "a.pptx");
    let renamed = deck
        .layouts()
        .iter()
        .find(|l| l.part_path == layout)
        .unwrap();
    assert_eq!(renamed.name.as_deref(), Some("Renamed"));

    call(
        root,
        "comment",
        json!({"action":"add","slide_id":256,"author":"A","text":"one"}),
    );
    let id = open(root, "a.pptx").comments(256).unwrap()[0].id.clone();
    call(
        root,
        "comment",
        json!({"action":"edit","slide_id":256,"id":id,"text":"two"}),
    );
    assert_eq!(open(root, "a.pptx").comments(256).unwrap()[0].text, "two");
}

#[test]
fn export_options_and_html_svg_dispatch() {
    let d = new_root();
    let root = d.path();
    call(root, "slide", json!({"action":"add"}));
    let hidden = open(root, "a.pptx").slides()[1].slide_id;
    call(
        root,
        "slide",
        json!({"action":"hidden","slide_id":hidden,"hidden":true}),
    );
    let pdf = call(
        root,
        "export",
        json!({"format":"pdf","output_path":"out.pdf","skip_hidden":true,"paper_size":"a4",
            "landscape":true,"layout":"handout3"}),
    );
    assert!(root.join("out.pdf").is_file(), "{pdf}");
    assert!(exec(
        root,
        "export",
        json!({"format":"pdf","output_path":"x.pdf","paper_size":"a3"})
    )
    .is_err());
    // Both formats pass validation and produce real self-contained output.
    let html_res = exec(
        root,
        "export",
        json!({"format":"html","output_path":"deck.html"}),
    )
    .expect("html export");
    assert!(html_res["slides"].as_u64().unwrap_or(0) >= 1);
    let html = fs::read_to_string(root.join("deck.html")).unwrap();
    assert!(html.to_ascii_lowercase().contains("<!doctype html>") && html.contains("<svg"));

    let svg_res =
        exec(root, "export", json!({"format":"svg","output_path":"svg"})).expect("svg export");
    let svg_files = svg_res["files"].as_array().unwrap();
    assert!(!svg_files.is_empty());
    let first_svg = fs::read_to_string(svg_files[0].as_str().unwrap()).unwrap();
    assert!(first_svg.contains("<svg"));
}

/// A deck whose slide holds SmartArt (10), an OLE object (11) and ink (12).
fn graphic_deck() -> Vec<u8> {
    const SLIDE: &str = "ppt/slides/slide1.xml";
    const XFRM: &str = r#"<p:xfrm><a:off x="0" y="0"/><a:ext cx="1000000" cy="1000000"/></p:xfrm>"#;
    let d = PptxDeck::blank().unwrap();
    let mut w = WorkingParts::new(d.package());
    let data = "ppt/diagrams/data1.xml";
    w.stage(
        data,
        r#"<dgm:dataModel xmlns:dgm="http://schemas.openxmlformats.org/drawingml/2006/diagram" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><dgm:ptLst><dgm:pt modelId="{0}" type="doc"/><dgm:pt modelId="{1}"><dgm:t><a:bodyPr/><a:p><a:r><a:t>Alpha</a:t></a:r></a:p></dgm:t></dgm:pt></dgm:ptLst><dgm:cxnLst><dgm:cxn modelId="{2}" srcId="{0}" destId="{1}"/></dgm:cxnLst></dgm:dataModel>"#,
    );
    w.ensure_ct_override(
        data,
        "application/vnd.openxmlformats-officedocument.drawingml.diagramData+xml",
    )
    .unwrap();
    let dm = w
        .ensure_rel(SLIDE, REL_DIAGRAM_DATA, "../diagrams/data1.xml", false)
        .unwrap();
    let frame = |id: u32, name: &str, uri: &str, body: &str| {
        format!(
            r#"<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="{id}" name="{name}"/><p:cNvGraphicFramePr/><p:nvPr/></p:nvGraphicFramePr>{XFRM}<a:graphic><a:graphicData uri="{uri}">{body}</a:graphicData></a:graphic></p:graphicFrame>"#
        )
    };
    let content = frame(
        10,
        "Diagram",
        "http://schemas.openxmlformats.org/drawingml/2006/diagram",
        &format!(
            r#"<dgm:relIds xmlns:dgm="http://schemas.openxmlformats.org/drawingml/2006/diagram" r:dm="{dm}" r:lo="{dm}" r:qs="{dm}" r:cs="{dm}"/>"#
        ),
    ) + &frame(
        11,
        "Object",
        "http://schemas.openxmlformats.org/presentationml/2006/ole",
        r#"<p:oleObj progId="Excel.Sheet.12" name="Sheet"/>"#,
    ) + r#"<p:contentPart xmlns:p14="http://schemas.microsoft.com/office/powerpoint/2010/main" p14:bwMode="auto"><p14:nvContentPartPr><p14:cNvPr id="12" name="Ink"/><p14:cNvContentPartPr/><p14:nvPr/></p14:nvContentPartPr><p14:xfrm><a:off x="0" y="0"/><a:ext cx="100" cy="100"/></p14:xfrm></p:contentPart>"#;
    let xml = w
        .read_utf8(SLIDE)
        .unwrap()
        .replace("</p:spTree>", &(content + "</p:spTree>"));
    w.stage(SLIDE, xml);
    let patch = w.into_patch_and_replay(false).unwrap().0;
    d.package().save_patched_to_bytes(&patch).unwrap()
}

#[test]
fn get_reports_transitions_animations_and_graphic_kinds() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    fs::write(root.join("a.pptx"), graphic_deck()).unwrap();
    call(
        root,
        "transition",
        json!({"slide_id":256,"transition":{"kind":"fade","duration_ms":300}}),
    );
    call(
        root,
        "slide",
        json!({"action":"animation","slide_id":256,"shape_id":10,"preset":"fade-out"}),
    );
    call(
        root,
        "shape",
        json!({"action":"smartart-text","slide_id":256,"shape_id":10,"model_id":"{1}","text":"Beta"}),
    );
    let page = call(root, "get", json!({"slide_id":256}));
    let slide = &page["slides"][0];
    assert_eq!(slide["transition"]["kind"], "fade");
    assert_eq!(slide["animations"][0]["target_shape_id"], 10);
    assert_eq!(slide["animations"][0]["class"], "Exit");
    let kinds: Vec<_> = slide["shapes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["smartart", "ole", "ink"]);
    assert_eq!(
        slide["shapes"][0]["nodes"],
        json!([{"model_id":"{1}","text":"Beta"}])
    );
    assert_eq!(slide["shapes"][1]["prog_id"], "Excel.Sheet.12");
    assert_eq!(slide["shapes"][2]["strokes"], 0);
    // A slide with neither keeps the compact shape.
    call(root, "slide", json!({"action":"add"}));
    let plain = call(root, "get", json!({}));
    let added = &plain["slides"][1];
    assert!(added.get("transition").is_none() && added.get("animations").is_none());
}

fn pptx(root: &Path, args: &[&str]) -> (bool, String) {
    let out = Command::new(BIN)
        .arg("--root")
        .arg(root)
        .arg("--json")
        .args(args)
        .output()
        .unwrap();
    let text = [out.stdout, out.stderr].concat();
    (
        out.status.success(),
        String::from_utf8_lossy(&text).into_owned(),
    )
}

fn ok(root: &Path, args: &[&str]) -> Value {
    let (success, text) = pptx(root, args);
    assert!(success, "{args:?}: {text}");
    serde_json::from_str(&text).unwrap()
}

fn fails(root: &Path, args: &[&str], needle: &str) {
    let (success, text) = pptx(root, args);
    assert!(!success, "{args:?} succeeded: {text}");
    assert!(text.contains(needle), "{args:?}: {text}");
}

#[test]
fn cli_merge_split_diff_properties_and_custom_shows() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    for name in ["a.pptx", "b.pptx"] {
        call(root, "new", json!({"path":name}));
    }
    call(root, "slide", json!({"action":"add"}));
    call(
        root,
        "shape",
        json!({"path":"b.pptx","action":"add","slide_id":256,"text":"from b"}),
    );

    let merged = ok(
        root,
        &[
            "merge",
            "a.pptx",
            "--source",
            "b.pptx",
            "--output-path",
            "m.pptx",
        ],
    );
    assert_eq!(merged["slide_count"], 3);
    assert_eq!(merged["added_slide_ids"].as_array().unwrap().len(), 1);
    fails(
        root,
        &[
            "merge",
            "a.pptx",
            "--source",
            "b.pptx",
            "--output-path",
            "m.pptx",
        ],
        "exists",
    );
    ok(
        root,
        &[
            "merge",
            "a.pptx",
            "--source",
            "b.pptx",
            "--output-path",
            "m.pptx",
            "--overwrite",
        ],
    );
    ok(
        root,
        &[
            "merge",
            "a.pptx",
            "--source",
            "b.pptx",
            "--slide-ids",
            "256",
            "--index",
            "0",
        ],
    );
    let a = open(root, "a.pptx");
    assert_eq!(a.slides().len(), 3);
    assert_eq!(a.slides()[0].title.as_deref(), None);
    assert!(a
        .shapes(a.slides()[0].slide_id)
        .unwrap()
        .iter()
        .any(|s| matches!(&s.kind, ShapeKind::Shape { text: Some(_), .. })));

    let split = ok(
        root,
        &["split", "m.pptx", "--every", "2", "--output-dir", "parts"],
    );
    assert_eq!(split["files"].as_array().unwrap().len(), 2);
    assert_eq!(open(root, "parts/part-001.pptx").slides().len(), 2);
    assert_eq!(open(root, "parts/part-002.pptx").slides().len(), 1);
    fails(
        root,
        &["split", "m.pptx", "--every", "2", "--output-dir", "parts"],
        "exists",
    );
    let ids: Vec<String> = open(root, "m.pptx")
        .slides()
        .iter()
        .map(|s| s.slide_id.to_string())
        .collect();
    let groups = format!("{};{},{}", ids[2], ids[0], ids[1]);
    ok(
        root,
        &[
            "split",
            "m.pptx",
            "--groups",
            &groups,
            "--output-dir",
            "parts",
            "--overwrite",
        ],
    );
    assert_eq!(open(root, "parts/part-002.pptx").slides().len(), 2);

    let diff = ok(root, &["diff", "a.pptx", "m.pptx"]);
    assert!(!diff["slides"].as_array().unwrap().is_empty());
    let detail = ok(root, &["diff", "a.pptx", "--other", "m.pptx", "--detail"]);
    assert_eq!(detail["slides"].as_array().unwrap().len(), 3);
    assert!(ok(root, &["diff", "a.pptx", "a.pptx"])["slides"]
        .as_array()
        .unwrap()
        .is_empty());

    let props = ok(
        root,
        &[
            "core-properties",
            "a.pptx",
            "--title",
            "T",
            "--creator",
            "C",
        ],
    );
    assert_eq!(
        (&props["title"], &props["creator"]),
        (&json!("T"), &json!("C"))
    );
    ok(root, &["core-properties", "a.pptx", "--subject", "S"]);
    let props = ok(root, &["core-properties", "a.pptx"]);
    assert_eq!(
        (&props["title"], &props["subject"]),
        (&json!("T"), &json!("S"))
    );
    assert!(props.get("saved").is_none());

    let first = a.slides()[0].slide_id.to_string();
    let shows = ok(
        root,
        &[
            "custom-show",
            "a.pptx",
            "--action",
            "upsert",
            "--name",
            "Short",
            "--slide-ids",
            &format!("[{first}]"),
        ],
    );
    let show = &shows["custom_shows"][0];
    assert_eq!(
        (&show["name"], &show["slide_ids"]),
        (&json!("Short"), &json!([a.slides()[0].slide_id]))
    );
    let listed = ok(root, &["custom-show", "a.pptx"]);
    assert_eq!(listed["custom_shows"].as_array().unwrap().len(), 1);
    let id = show["id"].to_string();
    let after = ok(
        root,
        &["custom-show", "a.pptx", "--action", "delete", "--id", &id],
    );
    assert!(after["custom_shows"].as_array().unwrap().is_empty());
}

#[test]
fn cli_package_commands_respect_root_and_read_only() {
    let outer = tempfile::tempdir().unwrap();
    let root = outer.path().join("root");
    fs::create_dir(&root).unwrap();
    call(outer.path(), "new", json!({"path":"x.pptx"}));
    call(&root, "new", json!({"path":"a.pptx"}));
    let root = root.as_path();
    for args in [
        &["merge", "a.pptx", "--source", "../x.pptx"][..],
        &["diff", "a.pptx", "--other", "../x.pptx"],
        &["diff", "a.pptx", "../x.pptx"],
        &["split", "a.pptx", "--every", "1", "--output-dir", "../out"],
        &[
            "merge",
            "a.pptx",
            "--source",
            "a.pptx",
            "--output-path",
            "../m.pptx",
        ],
    ] {
        fails(root, args, "outside --root");
    }
    assert!(!outer.path().join("out").exists() && !outer.path().join("m.pptx").exists());

    fn ro<'a>(args: &[&'a str]) -> Vec<&'a str> {
        [&["--read-only"][..], args].concat()
    }
    ok(root, &ro(&["diff", "a.pptx", "a.pptx"]));
    ok(root, &ro(&["core-properties", "a.pptx"]));
    ok(root, &ro(&["custom-show", "a.pptx", "--action", "list"]));
    for args in [
        &["merge", "a.pptx", "--source", "a.pptx"][..],
        &["split", "a.pptx", "--every", "1", "--output-dir", "parts"],
        &["core-properties", "a.pptx", "--title", "T"],
        &["custom-show", "a.pptx", "--action", "upsert", "--name", "S"],
    ] {
        fails(root, &ro(args), "read-only");
    }
    assert!(!root.join("parts").exists());
    let help = |args: &[&str]| {
        let out = Command::new(BIN).args(args).arg("--help").output().unwrap();
        String::from_utf8(out.stdout).unwrap()
    };
    let listed = |text: &str, name: &str| {
        text.lines()
            .any(|l| l.trim_start().starts_with(&format!("{name} ")))
    };
    let (full, limited) = (help(&[]), help(&["--read-only"]));
    for name in ["merge", "split", "diff", "core-properties", "custom-show"] {
        assert!(listed(&full, name), "{name}");
    }
    assert!(!listed(&limited, "merge") && !listed(&limited, "split"));
    assert!(listed(&limited, "diff") && listed(&limited, "core-properties"));
}
