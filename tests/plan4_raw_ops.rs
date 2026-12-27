//! Raw package ops of the MCP tools: `raw` and `validate` in `pptx_inspect`, `raw_set` and `add_part` in
//! `pptx_edit`. Every call runs over stdio and HTTP `/mcp` unless it saves.
use axum::{body::Body, http::Request, Router};
use base64::{engine::general_purpose::STANDARD, Engine};
use bitefoundry_pptx::{blank, xml_util::REL_VBA_PROJECT, PackagePatch, PptxDeck, WorkingParts};
use http_body_util::BodyExt;
use pptx_cli::{ops::PathScope, serve};
use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
};
use tempfile::{tempdir, TempDir};
use tower::ServiceExt;

const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
const SLIDE: &str = "ppt/slides/slide1.xml";
const SLIDE_RELS: &str = "ppt/slides/_rels/slide1.xml.rels";
const MAIN: &str = "ppt/presentation.xml";
const TREE: &str = "/p:sld/p:cSld/p:spTree";
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const PIC: &str = r#"<p:pic><p:nvPicPr><p:cNvPr id="77" name="raw"/><p:cNvPicPr/><p:nvPr/></p:nvPicPr><p:blipFill><a:blip/><a:stretch><a:fillRect/></a:stretch></p:blipFill><p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="914400" cy="914400"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr></p:pic>"#;

fn blank_dir() -> TempDir {
    let d = tempdir().unwrap();
    fs::write(
        d.path().join("a.pptx"),
        blank::blank_presentation_bytes().unwrap(),
    )
    .unwrap();
    d
}

fn app(root: &Path, read_only: bool) -> Router {
    serve::router(PathScope::new(Some(root)).unwrap(), read_only)
}

fn tool(name: &str, args: Value) -> Value {
    json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}})
}

async fn http(app: &Router, msg: &Value) -> String {
    let req = Request::post("/mcp")
        .header("host", "127.0.0.1:8080")
        .header("content-type", "application/json")
        .body(Body::from(msg.to_string()))
        .unwrap();
    let r = app.clone().oneshot(req).await.unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let bytes = r.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn stdio(root: &Path, read_only: bool, msg: &Value) -> String {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_pptx"));
    cmd.arg("mcp").arg("--root").arg(root);
    if read_only {
        cmd.arg("--read-only");
    }
    let mut child = (cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()).unwrap();
    writeln!(child.stdin.take().unwrap(), "{msg}").unwrap();
    let o = child.wait_with_output().unwrap();
    assert!(o.status.success(), "{o:?}");
    String::from_utf8(o.stdout).unwrap()
}

/// The reply both transports give, byte for byte.
async fn both(root: &Path, read_only: bool, msg: Value) -> Value {
    let reply = http(&app(root, read_only), &msg).await;
    assert_eq!(stdio(root, read_only, &msg).trim_end(), reply.trim_end());
    serde_json::from_str(&reply).unwrap()
}

async fn inspect(root: &Path, args: Value) -> Value {
    let reply = both(root, false, tool("pptx_inspect", args)).await;
    assert_ne!(reply["result"]["isError"], true, "{reply}");
    reply["result"]["structuredContent"].clone()
}

/// Edits a.pptx, with `extra` root fields.
async fn edit_with(root: &Path, path: &str, ops: Value, extra: Value) -> Value {
    let mut args = json!({"path":path,"ops":ops});
    args.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    let reply = http(&app(root, false), &tool("pptx_edit", args)).await;
    let reply: Value = serde_json::from_str(&reply).unwrap();
    reply["result"].clone()
}

/// Edits `path` over HTTP and stdio from the same start: the same reply and the same file.
async fn edit_both(root: &Path, path: &str, ops: Value, extra: Value) -> Value {
    let out = root.join(extra["output_path"].as_str().unwrap_or(path));
    let before = fs::read(root.join(path)).unwrap();
    let mut args = json!({"path":path,"ops":ops});
    args.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    let msg = tool("pptx_edit", args);
    let reply = http(&app(root, false), &msg).await;
    let written = fs::read(&out).ok();
    let _ = fs::remove_file(&out);
    fs::write(root.join(path), before).unwrap();
    assert_eq!(stdio(root, false, &msg).trim_end(), reply.trim_end());
    assert!(fs::read(&out).ok() == written);
    let reply: Value = serde_json::from_str(&reply).unwrap();
    reply["result"].clone()
}

async fn saved(root: &Path, ops: Value) -> Value {
    let result = edit_with(root, "a.pptx", ops, json!({})).await;
    assert_ne!(result["isError"], true, "{result}");
    let report = inspect(root, json!({"op":"validate","path":"a.pptx"})).await;
    assert_eq!(report, json!({"valid":true,"errors":[]}));
    result["structuredContent"].clone()
}

/// The batch fails at op `at` for `reason` and a.pptx stays as it is.
async fn refused(root: &Path, ops: Value, at: usize, reason: &str) {
    let before = fs::read(root.join("a.pptx")).unwrap();
    let result = edit_with(root, "a.pptx", ops, json!({})).await;
    let error = &result["structuredContent"]["error"];
    assert_eq!(result["isError"], true, "{result}");
    assert_eq!(error["op_index"], at, "{result}");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains(reason), "{reason}: {message}");
    assert_eq!(fs::read(root.join("a.pptx")).unwrap(), before);
}

fn add(part: &str, bytes: &str) -> Value {
    json!({"op":"add_part","params":{"parent_part":SLIDE,"part_path":part,"content_type":"image/png",
        "rel_type":format!("{REL}/image"),"bytes_base64":bytes}})
}

fn append(part: &str, xpath: &str, xml: &str) -> Value {
    json!({"op":"raw_set","params":{"part_path":part,"xpath":xpath,"action":"append","xml_fragment":xml}})
}

fn embed(from: usize) -> Value {
    json!({"op":"raw_set","params":{"part_path":SLIDE,"xpath":"//p:pic[1]/p:blipFill/a:blip",
        "action":"set_attr","attr_name":"r:embed","attr_value_from_op":from}})
}

/// A raw op that breaks nothing.
fn hidden_raw() -> Value {
    json!({"op":"raw_set","params":{"part_path":SLIDE,"xpath":"/p:sld","action":"set_attr",
        "attr_name":"show","attr_value":"0"}})
}

fn hidden(on: bool) -> Value {
    json!({"op":"slide","action":"hidden","params":{"slide_id":256,"hidden":on}})
}

fn image(len: usize) -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x02\0\0\0\x03".to_vec();
    b.resize(len, 0);
    b
}

fn part(root: &Path, name: &str) -> Option<Vec<u8>> {
    let deck = PptxDeck::open(root.join("a.pptx")).unwrap();
    deck.package().read_part(name).ok()
}

/// Rewrites a part of a.pptx, whatever that breaks.
fn patch(root: &Path, name: &str, change: impl Fn(String) -> String) {
    let path = root.join("a.pptx");
    let deck = PptxDeck::open(&path).unwrap();
    let mut patch = PackagePatch::default();
    let xml = deck.package().read_part_xml_utf8(name).unwrap();
    patch.replace(name, change(xml));
    fs::write(path, deck.package().save_patched_to_bytes(&patch).unwrap()).unwrap();
}

#[tokio::test]
async fn raw_reads_parts_elements_and_pages() {
    let d = blank_dir();
    let root = d.path();
    let raw = |params: Value| inspect(root, json!({"op":"raw","path":"a.pptx","params":params}));
    let ids = raw(json!({"part_path":MAIN,"xpath":"//p:sldId[@id='256']"})).await;
    assert_eq!(ids["matches"], 1);
    assert!(ids["xml"].as_str().unwrap().starts_with("<p:sldId "));
    assert_eq!(ids["next_offset"], Value::Null);

    let whole = raw(json!({"part_path":SLIDE})).await;
    let text = whole["xml"].as_str().unwrap();
    assert_eq!(text.as_bytes(), part(root, SLIDE).unwrap());
    assert_eq!(whole["total_chars"], text.chars().count());
    let page = raw(json!({"part_path":SLIDE,"offset":10,"limit":20})).await;
    assert_eq!(page["xml"], text[10..30]);
    assert_eq!(page["next_offset"], 30);

    // Without a limit the output budget sets the page.
    let app = serve::router_with_budget(PathScope::new(Some(root)).unwrap(), true, 300);
    let (mut joined, mut offset) = (String::new(), json!(0));
    while !offset.is_null() {
        let params = json!({"part_path":SLIDE,"offset":offset});
        let args = json!({"op":"raw","path":"a.pptx","params":params});
        let reply = http(&app, &tool("pptx_inspect", args)).await;
        let reply: Value = serde_json::from_str(&reply).unwrap();
        let page = &reply["result"]["structuredContent"];
        assert!(page.to_string().chars().count() <= 300);
        joined += page["xml"].as_str().unwrap();
        offset = page["next_offset"].clone();
    }
    assert_eq!(joined, text);

    for (path, params, reason) in [
        (
            "a.pptx",
            json!({"part_path":"ppt/none.xml"}),
            "ppt/none.xml",
        ),
        ("a.pptx", json!({}), "part_path"),
        ("../a.pptx", json!({"part_path":SLIDE}), "outside --root"),
    ] {
        let args = json!({"op":"raw","path":path,"params":params});
        let reply = both(root, false, tool("pptx_inspect", args)).await;
        assert_eq!(reply["result"]["isError"], true);
        assert!(reply.to_string().contains(reason), "{reply}");
    }
}

#[tokio::test]
async fn validate_names_part_and_code_even_when_the_deck_does_not_open() {
    let d = blank_dir();
    let root = d.path();
    let check = || inspect(root, json!({"op":"validate","path":"a.pptx"}));
    let clean = json!({"valid":true,"errors":[]});
    assert_eq!(check().await, clean);
    // PowerPoint writes built-in actions with an empty relationship ID.
    let next = r#"<p:sp><p:nvSpPr><p:cNvPr id="9" name="Next"><a:hlinkClick r:id="" action="ppaction://hlinkshowjump?jump=nextslide"/></p:cNvPr><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr/></p:sp>"#;
    saved(root, json!([append(SLIDE, TREE, next)])).await;

    let codes = |report: &Value| -> Vec<(String, String)> {
        assert_eq!(report["valid"], false);
        assert_eq!(report.as_object().unwrap().len(), 2, "{report}");
        let errors = report["errors"].as_array().unwrap().iter();
        let text = |v: &Value| v.as_str().unwrap().to_owned();
        errors
            .inspect(|e| assert!(!text(&e["message"]).is_empty()))
            .map(|e| (text(&e["part"]), text(&e["code"])))
            .collect()
    };
    let pair = |part: &str, code: &str| (part.to_owned(), code.to_owned());
    patch(root, SLIDE_RELS, |xml| {
        let rel =
            format!(r#"<Relationship Id="rId9" Type="{REL}/image" Target="../media/gone.png"/>"#);
        xml.replace("</Relationships>", &(rel + "</Relationships>"))
    });
    assert_eq!(
        codes(&check().await),
        [pair(SLIDE_RELS, "missing_target_part")]
    );
    // The audit finds the same with the same checker.
    let audit = inspect(root, json!({"op":"audit","path":"a.pptx"})).await;
    let found = &audit["package_findings"][0];
    assert_eq!(found["check"], "broken_part_ref");
    assert_eq!(found["kind"], "missing_target_part");
    assert_eq!(found["rels_part"], SLIDE_RELS);

    let bytes = fs::read(root.join("a.pptx")).unwrap();
    fs::write(root.join("a.pptx"), &bytes[..bytes.len() / 2]).unwrap();
    assert_eq!(codes(&check().await), [pair("", "invalid_zip")]);
}

#[tokio::test]
async fn the_help_example_puts_its_png_on_a_blank_deck() {
    let d = blank_dir();
    let root = d.path();
    for op in ["add_part", "raw_set"] {
        let help = both(root, true, tool("pptx_help", json!({"op":op}))).await;
        let spec = &help["result"]["structuredContent"]["specs"][0];
        let ops = spec["full_request_example"]["ops"].clone();
        let bytes = STANDARD
            .decode(ops[0]["params"]["bytes_base64"].as_str().unwrap())
            .unwrap();
        assert_eq!(bytes, STANDARD.decode(PNG).unwrap());
        assert_eq!(ops[2]["params"]["attr_value_from_op"], 0);
        fs::write(
            root.join("a.pptx"),
            blank::blank_presentation_bytes().unwrap(),
        )
        .unwrap();
        let out = saved(root, ops).await;
        let part_path = "ppt/media/image9.png";
        assert_eq!(
            out["added_parts"],
            json!([{"op_index":0,"parent_part":SLIDE,"part_path":part_path,"r_id":"rId2"}])
        );
        assert_eq!(part(root, part_path).unwrap(), bytes);
        // A picture that is there already keeps its image.
        fs::write(
            root.join("a.pptx"),
            blank::blank_presentation_bytes().unwrap(),
        )
        .unwrap();
        saved(
            root,
            json!([
                add("ppt/media/raw.png", PNG),
                append(SLIDE, TREE, PIC),
                embed(0)
            ]),
        )
        .await;
        saved(root, spec["full_request_example"]["ops"].clone()).await;
        let slide = String::from_utf8(part(root, SLIDE).unwrap()).unwrap();
        let images: Vec<_> = slide.split("r:embed=\"").skip(1).map(|s| &s[..4]).collect();
        assert_eq!(images, ["rId2", "rId3"]);
    }
}

#[tokio::test]
async fn raw_ops_and_normal_edits_are_one_atomic_batch() {
    let d = blank_dir();
    let root = d.path();
    let batch = vec![
        hidden(true),
        add("ppt/media/raw.png", PNG),
        append(SLIDE, TREE, PIC),
        embed(1),
        json!({"op":"shape","action":"add","params":{"slide_id":256,"text":"after"}}),
        json!({"op":"shape","action":"move","params":{"slide_id":256,"shape_id":77,"xfrm":{"off_x":500}}}),
        json!({"op":"align","action":"left","params":{"slide_id":256,"shape_ids":[77,78]}}),
        hidden(false),
    ];
    for (last, reason) in [
        (
            json!({"op":"shape","action":"delete","params":{"slide_id":256,"shape_id":999}}),
            "999",
        ),
        (append(SLIDE, "//a:nothing", "<p:x/>"), "matches no element"),
        (append(SLIDE, TREE, "<p:x>"), "slide1.xml"),
        (embed(0), "attr_value_from_op 0 is not an earlier add_part"),
        (embed(8), "attr_value_from_op 8 is not an earlier add_part"),
    ] {
        let mut ops = batch.clone();
        ops.push(last);
        refused(root, json!(ops), 8, reason).await;
    }
    // A failure in the middle is not blamed on the last op.
    let mut ops = batch.clone();
    ops[2] = append(SLIDE, "//a:nothing", PIC);
    refused(root, json!(ops), 2, "matches no element").await;

    // `align` made two edits, but attr_value_from_op counts ops.
    let mut ops = batch;
    ops.extend([add("ppt/media/raw2.png", PNG), embed(8)]);
    let out = saved(root, json!(ops)).await;
    assert_eq!(out["added_parts"][0]["op_index"], 1);
    assert_eq!(out["added_parts"][1]["op_index"], 8);
    assert_eq!(out["added_parts"][1]["r_id"], "rId3");
    let deck = PptxDeck::open(root.join("a.pptx")).unwrap();
    let shapes = deck.shapes(256).unwrap();
    assert_eq!(shapes.iter().map(|s| s.id).collect::<Vec<_>>(), [77, 78]);
    assert!(!deck.slides()[0].hidden);
    let blip = deck.raw_xml(SLIDE, Some("//a:blip"), None, None).unwrap();
    assert!(blip.xml.contains(r#"r:embed="rId3""#), "{}", blip.xml);
}

/// The slide list may name the new slide before the ID of its relationship is known.
#[tokio::test]
async fn an_added_slide_part_joins_the_slide_list_in_the_same_batch() {
    let d = blank_dir();
    let root = d.path();
    let slide = STANDARD.encode(part(root, SLIDE).unwrap());
    let out = saved(root, json!([
        {"op":"add_part","params":{"parent_part":MAIN,"part_path":"ppt/slides/slide7.xml",
            "content_type":"application/vnd.openxmlformats-officedocument.presentationml.slide+xml",
            "rel_type":format!("{REL}/slide"),"bytes_base64":slide}},
        append(MAIN, "/p:presentation/p:sldIdLst", r#"<p:sldId id="900"/>"#),
        {"op":"raw_set","params":{"part_path":MAIN,"xpath":"//p:sldId[@id='900']",
            "action":"set_attr","attr_name":"r:id","attr_value_from_op":0}},
        {"op":"add_part","params":{"parent_part":"ppt/slides/slide7.xml",
            "part_path":"ppt/media/x.png","content_type":"image/png",
            "rel_type":format!("{REL}/image"),"bytes_base64":PNG}},
        {"op":"shape","action":"add","params":{"slide_id":900,"text":"new"}}
    ]))
    .await;
    assert_eq!(out["slide_count"], 2);
    assert_eq!(out["added_parts"][1]["op_index"], 3);
}

#[tokio::test]
async fn bad_part_bytes_are_refused_before_saving() {
    let d = blank_dir();
    let root = d.path();
    for text in ["not base64!", "iVBORw0KGgo"] {
        refused(
            root,
            json!([hidden(true), add("ppt/media/a.png", text)]),
            1,
            "bytes_base64",
        )
        .await;
    }
    let mut tags = add("ppt/tags/tag1.xml", &STANDARD.encode("<root><item></root>"));
    tags["params"]["content_type"] =
        json!("application/vnd.openxmlformats-officedocument.presentationml.tags+xml");
    refused(root, json!([hidden(true), tags]), 1, "at byte offset").await;
}

#[tokio::test]
async fn a_recreated_part_does_not_answer_for_the_deleted_one() {
    let d = blank_dir();
    let root = d.path();
    fs::write(root.join("new.png"), image(73)).unwrap();
    let file = |len: usize| STANDARD.encode(image(len));
    let mut ops = vec![
        hidden(true),
        add("ppt/media/image1.png", &file(50)),
        add("ppt/media/image2.png", &file(51)),
        add("ppt/media/image3.png", &file(68)),
        append(SLIDE, TREE, PIC),
        embed(3),
        json!({"op":"shape","action":"delete","params":{"slide_id":256,"shape_id":77}}),
        json!({"op":"picture","params":{"slide_id":256,"picture_path":"new.png"}}),
    ];
    let mut dead = ops.clone();
    dead.push(embed(3));
    refused(
        root,
        json!(dead),
        8,
        "attr_value_from_op 3 names a part that a later edit deleted",
    )
    .await;

    // The new picture did take over both the name and the relationship ID.
    ops.truncate(8);
    let out = saved(root, json!(ops)).await;
    assert_eq!(part(root, "ppt/media/image3.png").unwrap(), image(73));
    let deck = PptxDeck::open(root.join("a.pptx")).unwrap();
    let rel = "//rel:Relationship[@Id='rId4'][@Target='../media/image3.png']";
    assert_eq!(
        deck.raw_xml(SLIDE_RELS, Some(rel), None, None)
            .unwrap()
            .matches,
        1
    );
    let live: Vec<_> = (out["added_parts"].as_array().unwrap().iter())
        .map(|p| p["op_index"].as_u64().unwrap())
        .collect();
    assert_eq!(live, [1, 2]);
}

fn macro_deck(signed: bool) -> Vec<u8> {
    let deck = PptxDeck::blank().unwrap();
    let mut w = WorkingParts::new(deck.package());
    w.ensure_rel(deck.main_part(), REL_VBA_PROJECT, "vbaProject.bin", false)
        .unwrap();
    w.ensure_ct_override(deck.main_part(), blank::PPTM_CT)
        .unwrap();
    w.ensure_ct_default("bin", "application/vnd.ms-office.vbaProject")
        .unwrap();
    w.stage("ppt/vbaProject.bin", vec![1, 2, 3]);
    if signed {
        let sigs = "_xmlsignatures/origin.sigs";
        let base = "http://schemas.openxmlformats.org/package/2006/relationships";
        let rel = format!("{base}/digital-signature/origin");
        w.ensure_rel("", &rel, sigs, false).unwrap();
        w.stage(sigs, vec![]);
        w.ensure_ct_override(
            sigs,
            "application/vnd.openxmlformats-package.digital-signature-origin",
        )
        .unwrap();
    }
    let (patch, _) = w.into_patch_and_replay(false).unwrap();
    deck.save_patched_to_bytes(&patch).unwrap()
}

#[tokio::test]
async fn raw_ops_keep_signature_macro_slide_and_root_rules() {
    let d = blank_dir();
    let root = d.path();
    let picture = || {
        json!([
            add("ppt/media/raw.png", PNG),
            append(SLIDE, TREE, PIC),
            embed(0)
        ])
    };
    let unlink = json!([{"op":"raw_set","params":{"part_path":"ppt/_rels/presentation.xml.rels",
        "xpath":"//rel:Relationship[@Target='vbaProject.bin']","action":"remove"}}]);
    let signed = macro_deck(true);
    fs::write(root.join("signed.pptm"), &signed).unwrap();
    fs::write(root.join("macro.pptm"), macro_deck(false)).unwrap();
    let outside = tempdir().unwrap();
    let away = outside.path().join("a.pptx");
    for (path, ops, extra, reason) in [
        ("signed.pptm", picture(), json!({}), "sign"),
        (
            "signed.pptm",
            picture(),
            json!({"strip_signatures":true}),
            "different file",
        ),
        (
            "signed.pptm",
            picture(),
            json!({"output_path":"out.pptm"}),
            "sign",
        ),
        (
            "macro.pptm",
            picture(),
            json!({"output_path":"out.pptx"}),
            "macro",
        ),
        ("macro.pptm", unlink, json!({}), "macro"),
        (
            "a.pptx",
            picture(),
            json!({"output_path":away}),
            "outside --root",
        ),
        ("../a.pptx", picture(), json!({}), "outside --root"),
    ] {
        let before = fs::read(root.join(path)).ok();
        let result = edit_with(root, path, ops, extra).await;
        assert_eq!(result["isError"], true, "{result}");
        assert!(result.to_string().contains(reason), "{reason}: {result}");
        assert_eq!(fs::read(root.join(path)).ok(), before);
    }
    assert_eq!(fs::read_dir(root).unwrap().count(), 3);
    assert!(!away.exists());

    let extra = json!({"strip_signatures":true,"output_path":"out.pptm"});
    let result = edit_with(root, "signed.pptm", picture(), extra).await;
    assert_ne!(result["isError"], true, "{result}");
    let deck = PptxDeck::open(root.join("out.pptm")).unwrap();
    assert!(deck.has_vba_macros() && !deck.is_digitally_signed());
    assert_eq!(fs::read(root.join("signed.pptm")).unwrap(), signed);

    // Neither a raw op nor a batch around one gets past the confirmation of a slide with content.
    let drop = json!({"op":"raw_set","params":{"part_path":MAIN,"xpath":"//p:sldId[1]","action":"remove"}});
    refused(root, json!([drop]), 0, "slide").await;
    let mut ops = picture().as_array().unwrap().clone();
    ops.push(json!({"op":"slide","action":"delete","params":{"slide_id":256}}));
    refused(root, json!(ops), 3, "confirm: true").await;
}

/// No macro part, type or relationship is left in `path`, which is a valid presentation.
async fn assert_no_macros(root: &Path, path: &str) {
    let deck = PptxDeck::open(root.join(path)).unwrap();
    let names = deck.package().entry_names();
    assert!(!names.iter().any(|n| n.contains("vba")), "{names:?}");
    for rels in names.iter().filter(|n| n.ends_with(".rels")) {
        let xml = deck.package().read_part_xml_utf8(rels).unwrap();
        assert!(!xml.contains("vba"), "{rels}: {xml}");
    }
    let types = deck.package().read_part_xml_utf8("[Content_Types].xml");
    let types = types.unwrap();
    assert!(
        !types.contains("vba") && !types.contains("macro"),
        "{types}"
    );
    assert!(types.contains(blank::PPTX_CT));
    let report = inspect(root, json!({"op":"validate","path":path})).await;
    assert_eq!(report, json!({"valid":true,"errors":[]}));
}

#[tokio::test]
async fn stripping_macros_leaves_none_that_raw_ops_unlinked() {
    let d = blank_dir();
    let root = d.path();
    // The project has data of its own, as Office writes it.
    let deck = PptxDeck::from_bytes(macro_deck(false), Default::default()).unwrap();
    let mut w = WorkingParts::new(deck.package());
    let data_rel = "http://schemas.microsoft.com/office/2006/relationships/pptVbaData";
    w.ensure_rel("ppt/vbaProject.bin", data_rel, "vbaData.xml", false)
        .unwrap();
    w.ensure_ct_override("ppt/vbaData.xml", "application/vnd.ms-office.vbaData+xml")
        .unwrap();
    w.stage("ppt/vbaData.xml", "<vba/>");
    let (patch, _) = w.into_patch_and_replay(false).unwrap();
    let macros = deck.save_patched_to_bytes(&patch).unwrap();
    fs::write(root.join("macro.pptm"), &macros).unwrap();

    let raw = |part: &str, xpath: &str, more: Value| {
        let mut params = json!({"part_path":part,"xpath":xpath});
        let params_map = params.as_object_mut().unwrap();
        params_map.extend(more.as_object().unwrap().clone());
        json!({"op":"raw_set","params":params})
    };
    let main_rels = "ppt/_rels/presentation.xml.rels";
    let project = "//rel:Relationship[@Target='vbaProject.bin']";
    let remove = json!({"action":"remove"});
    let unlink = raw(main_rels, project, remove.clone());
    let unlink_data = raw(
        "ppt/_rels/vbaProject.bin.rels",
        "//rel:Relationship",
        remove,
    );
    let retype = |part: &str, xpath: &str, name: &str, value: &str| {
        raw(
            part,
            xpath,
            json!({"action":"set_attr","attr_name":name,"attr_value":value}),
        )
    };
    let image = format!("{REL}/image");
    let bin = "//ct:Default[@Extension='bin']";
    let octets = "application/octet-stream";
    let untyped = retype("[Content_Types].xml", bin, "ContentType", octets);
    let on_slide = json!({"op":"add_part","params":{"parent_part":SLIDE,"part_path":"ppt/vba2.bin",
        "content_type":"application/vnd.ms-office.vbaProject","rel_type":REL_VBA_PROJECT,
        "bytes_base64":"AQID"}});
    let slide_link = |kind: &str, target: &str| {
        let rel = format!(r#"<Relationship Id="rId70" Type="{kind}" Target="../{target}"/>"#);
        append(SLIDE_RELS, "/rel:Relationships", &rel)
    };
    let as_image = |part: &str| {
        let added = format!("//rel:Relationship[@Target='{part}']");
        retype(SLIDE_RELS, &added, "Type", &image)
    };
    for ops in [
        json!([on_slide, as_image("../vba2.bin")]),
        json!([slide_link(REL_VBA_PROJECT, "vbaProject.bin")]),
        json!([slide_link(&image, "vbaProject.bin")]),
        json!([slide_link(data_rel, "vbaData.xml")]),
        json!([slide_link(&image, "vbaData.xml"), unlink]),
        json!([unlink]),
        json!([unlink_data]),
        json!([unlink_data, unlink, hidden(true)]),
        json!([untyped, unlink]),
        json!([retype(main_rels, project, "Type", &image)]),
        json!([on_slide]),
    ] {
        for extra in [
            json!({"strip_macros":true,"output_path":"out.pptx"}),
            json!({"strip_macros":true}),
        ] {
            let result = edit_both(root, "macro.pptm", ops.clone(), extra.clone()).await;
            assert_ne!(result["isError"], true, "{result}");
            assert_eq!(result["structuredContent"]["added_parts"], Value::Null);
            let out = extra["output_path"].as_str().unwrap_or("macro.pptm");
            assert_no_macros(root, out).await;
            let _ = fs::remove_file(root.join("out.pptx"));
            fs::write(root.join("macro.pptm"), &macros).unwrap();
        }
    }
}

/// Another .bin part keeps its own type when the macro default for .bin goes.
#[tokio::test]
async fn stripping_macros_keeps_an_ole_part_and_drops_the_macro_default() {
    let d = blank_dir();
    let root = d.path();
    let macros = macro_deck(false);
    fs::write(root.join("macro.pptm"), &macros).unwrap();
    let ole_type = "application/vnd.openxmlformats-officedocument.oleObject";
    let ole_part = "ppt/embeddings/oleObject1.bin";
    let ole = json!({"op":"add_part","params":{"parent_part":SLIDE,"part_path":ole_part,
        "content_type":ole_type,"rel_type":format!("{REL}/oleObject"),"bytes_base64":"BAUG"}});
    let unlink = json!({"op":"raw_set","params":{"part_path":"ppt/_rels/presentation.xml.rels",
        "xpath":"//rel:Relationship[@Target='vbaProject.bin']","action":"remove"}});
    for ops in [json!([ole]), json!([ole, unlink])] {
        for extra in [
            json!({"strip_macros":true,"output_path":"out.pptx"}),
            json!({"strip_macros":true}),
        ] {
            let result = edit_both(root, "macro.pptm", ops.clone(), extra.clone()).await;
            assert_ne!(result["isError"], true, "{result}");
            let added = result["structuredContent"]["added_parts"].as_array();
            assert_eq!(added.unwrap().len(), 1, "{result}");
            let out = extra["output_path"].as_str().unwrap_or("macro.pptm");
            assert_no_macros(root, out).await;
            let deck = PptxDeck::open(root.join(out)).unwrap();
            assert_eq!(deck.package().read_part(ole_part).unwrap(), [4, 5, 6]);
            let kind = WorkingParts::new(deck.package()).content_type(ole_part);
            assert_eq!(kind.unwrap(), Some((ole_type.into(), true)));
            let _ = fs::remove_file(root.join("out.pptx"));
            fs::write(root.join("macro.pptm"), &macros).unwrap();
        }
    }
}

#[tokio::test]
async fn an_added_macro_part_is_stripped_whatever_links_to_it() {
    let d = blank_dir();
    let root = d.path();
    let blank = fs::read(root.join("a.pptx")).unwrap();
    let image = format!("{REL}/image");
    for (parent, rels, target, from_slide) in [
        (
            MAIN,
            "ppt/_rels/presentation.xml.rels",
            "vbaProject.bin",
            "../vbaProject.bin",
        ),
        (
            SLIDE,
            SLIDE_RELS,
            "../vbaProject.bin",
            "/ppt/vbaProject.bin",
        ),
    ] {
        let project = json!({"op":"add_part","params":{"parent_part":parent,
            "part_path":"ppt/vbaProject.bin","content_type":"application/vnd.ms-office.vbaProject",
            "rel_type":REL_VBA_PROJECT,"bytes_base64":"AQID"}});
        let retype = json!({"op":"raw_set","params":{"part_path":rels,"action":"set_attr",
            "xpath":format!("//rel:Relationship[@Target='{target}']"),
            "attr_name":"Type","attr_value":image}});
        let rel = format!(r#"<Relationship Id="rId70" Type="{image}" Target="{from_slide}"/>"#);
        let second = append(SLIDE_RELS, "/rel:Relationships", &rel);
        let unlink = json!({"op":"raw_set","params":{"part_path":rels,"action":"remove",
            "xpath":format!("//rel:Relationship[@Target='{target}']")}});
        let untype = json!({"op":"raw_set","params":{"part_path":"[Content_Types].xml",
            "xpath":"//ct:Override[@PartName='/ppt/vbaProject.bin']","action":"set_attr",
            "attr_name":"ContentType","attr_value":"application/octet-stream"}});
        for ops in [
            json!([project, retype]),
            json!([project, second]),
            json!([project, unlink, untype]),
            json!([project, untype, unlink, hidden(true)]),
            json!([project, retype, untype]),
        ] {
            for extra in [
                json!({"strip_macros":true,"output_path":"out.pptx"}),
                json!({"strip_macros":true}),
            ] {
                let result = edit_both(root, "a.pptx", ops.clone(), extra.clone()).await;
                let content = &result["structuredContent"];
                assert_eq!(content, &json!({"saved":true,"slide_count":1}), "{result}");
                let out = extra["output_path"].as_str().unwrap_or("a.pptx");
                assert_no_macros(root, out).await;
                let _ = fs::remove_file(root.join("out.pptx"));
                fs::write(root.join("a.pptx"), &blank).unwrap();
            }
        }
    }
}

#[tokio::test]
async fn added_parts_leaves_out_what_saving_stripped() {
    let d = blank_dir();
    let root = d.path();
    let project = json!({"op":"add_part","params":{"parent_part":MAIN,"part_path":"ppt/vbaProject.bin",
        "content_type":"application/vnd.ms-office.vbaProject","rel_type":REL_VBA_PROJECT,
        "bytes_base64":"AQID"}});
    let extra = json!({"allow_macro_loss":true});
    let result = edit_both(root, "a.pptx", json!([project]), extra.clone()).await;
    let content = &result["structuredContent"];
    assert_eq!(content, &json!({"saved":true,"slide_count":1}));
    assert_no_macros(root, "a.pptx").await;
    // A part next to it stays listed, and a macro part a .pptm keeps is listed too.
    let ops = json!([project, add("ppt/media/raw.png", PNG)]);
    for (extra, indexes) in [
        (extra, json!([1])),
        (json!({"output_path":"out.pptm"}), json!([0, 1])),
    ] {
        let result = edit_both(root, "a.pptx", ops.clone(), extra).await;
        let added = result["structuredContent"]["added_parts"].as_array();
        let listed: Vec<_> = (added.unwrap().iter())
            .map(|p| p["op_index"].clone())
            .collect();
        assert_eq!(json!(listed), indexes, "{result}");
        fs::write(
            root.join("a.pptx"),
            blank::blank_presentation_bytes().unwrap(),
        )
        .unwrap();
    }
}

#[tokio::test]
async fn a_repaired_step_is_not_blamed_for_a_later_failure() {
    let d = blank_dir();
    let root = d.path();
    let slide = STANDARD.encode(part(root, SLIDE).unwrap());
    let list = |id: u32| {
        let entry = format!(r#"<p:sldId id="{id}"/>"#);
        append(MAIN, "/p:presentation/p:sldIdLst", &entry)
    };
    let ops = json!([
        {"op":"add_part","params":{"parent_part":MAIN,"part_path":"ppt/slides/slide7.xml",
            "content_type":"application/vnd.openxmlformats-officedocument.presentationml.slide+xml",
            "rel_type":format!("{REL}/slide"),"bytes_base64":slide}},
        list(900),
        {"op":"raw_set","params":{"part_path":MAIN,"xpath":"//p:sldId[@id='900']",
            "action":"set_attr","attr_name":"r:id","attr_value_from_op":0}},
        list(901)
    ]);
    let before = fs::read(root.join("a.pptx")).unwrap();
    let blamed = |ops: Value| async {
        let result = edit_both(root, "a.pptx", ops, json!({})).await;
        assert_eq!(result["isError"], true, "{result}");
        assert_eq!(fs::read(root.join("a.pptx")).unwrap(), before);
        result["structuredContent"]["error"]["op_index"].clone()
    };
    assert_eq!(blamed(ops.clone()).await, 3);
    // Never repaired: the step that broke it, unless a later one fails for a reason of its own.
    assert_eq!(blamed(json!([ops[0], ops[1], hidden_raw()])).await, 1);
    let missing = append(SLIDE, "//a:nothing", PIC);
    assert_eq!(blamed(json!([ops[0], ops[1], missing])).await, 2);
    assert_eq!(blamed(json!([missing, ops[0]])).await, 0);
    // Several entries wait for their slide at once: the first that never gets one is to blame.
    let mut other = ops[0].clone();
    other["params"]["part_path"] = json!("ppt/slides/slide8.xml");
    let bind = &ops[2];
    let (first, second, third) = (list(900), list(901), list(902));
    let after = json!({"op":"raw_set","params":{"part_path":MAIN,"xpath":"//p:sldId[@id='900']",
        "action":"insert_after","xml_fragment":r#"<p:sldId id="901"/>"#}});
    for (rest, at) in [
        (json!([first, second, bind]), 3),
        (json!([first, second, third, bind]), 3),
        (json!([first, hidden_raw(), second, bind]), 4),
        (json!([first, after, bind]), 3),
        (json!([second, first, bind]), 2),
    ] {
        let mut ops = vec![ops[0].clone(), other.clone()];
        ops.extend(rest.as_array().unwrap().clone());
        assert_eq!(blamed(json!(ops)).await, at, "{rest}");
    }
}

/// A relationship of another type, or to a part that is not there, leads to no slide either.
#[tokio::test]
async fn a_slide_entry_with_a_wrong_relationship_is_blamed_itself() {
    let d = blank_dir();
    let root = d.path();
    let main_rels = "ppt/_rels/presentation.xml.rels";
    let list = |entry: &str| append(MAIN, "//p:sldIdLst", entry);
    let master = list(r#"<p:sldId id="900" r:id="rId1"/>"#);
    let bare = list(r#"<p:sldId id="901"/>"#);
    let rel = format!(r#"<Relationship Id="rId70" Type="{REL}/slide" Target="slides/gone.xml"/>"#);
    let dangling = append(main_rels, "/rel:Relationships", &rel);
    let gone = list(r#"<p:sldId id="902" r:id="rId70"/>"#);
    let retype = json!({"op":"raw_set","params":{"part_path":main_rels,"action":"set_attr",
        "xpath":format!("//rel:Relationship[@Type='{REL}/slide']"),"attr_name":"Type",
        "attr_value":format!("{REL}/image")}});
    let before = fs::read(root.join("a.pptx")).unwrap();
    for (ops, at, reason) in [
        (json!([master]), 0, "not found: rId1"),
        (json!([master, bare]), 0, "not found: rId1"),
        (json!([hidden_raw(), master, bare]), 1, "not found: rId1"),
        (json!([bare, master]), 0, "not found: "),
        (json!([retype, bare]), 0, "not found: rId"),
        (json!([dangling, gone, hidden_raw()]), 1, "slides/gone.xml"),
    ] {
        let result = edit_both(root, "a.pptx", ops.clone(), json!({})).await;
        let error = &result["structuredContent"]["error"];
        assert_eq!(error["op_index"], at, "{ops}: {result}");
        assert!(
            error["message"].as_str().unwrap().contains(reason),
            "{result}"
        );
        assert_eq!(fs::read(root.join("a.pptx")).unwrap(), before);
    }
}

#[tokio::test]
async fn raw_refuses_a_page_of_no_characters() {
    let d = blank_dir();
    let root = d.path();
    let args = |limit: u32| {
        let params = json!({"part_path":MAIN,"offset":13,"limit":limit});
        tool(
            "pptx_inspect",
            json!({"op":"raw","path":"a.pptx","params":params}),
        )
    };
    let reply = both(root, false, args(0)).await;
    assert_eq!(reply["result"]["isError"], true, "{reply}");
    assert!(reply.to_string().contains("limit"), "{reply}");
    let page = both(root, false, args(1)).await;
    assert_eq!(page["result"]["structuredContent"]["next_offset"], 14);
    let scope = PathScope::new(Some(root)).unwrap();
    let params = json!({"part_path":MAIN,"limit":0});
    let error = pptx_cli::ops::raw(&scope, "a.pptx", &params, 1000).unwrap_err();
    assert!(error.to_string().contains("limit must be at least 1"));
}

#[tokio::test]
async fn read_only_keeps_raw_reads_and_the_catalog_stays_small() {
    let d = blank_dir();
    let root = d.path();
    let before = fs::read(root.join("a.pptx")).unwrap();
    for edit in [append(SLIDE, TREE, PIC), add("ppt/media/raw.png", PNG)] {
        let msg = tool("pptx_edit", json!({"path":"a.pptx","ops":[edit]}));
        // The transports word this refusal differently.
        for reply in [http(&app(root, true), &msg).await, stdio(root, true, &msg)] {
            assert!(reply.contains("read-only"), "{reply}");
            assert!(reply.contains(r#""isError":true"#), "{reply}");
        }
        // The read tool is no way around that.
        let args = json!({"op":edit["op"],"path":"a.pptx","params":edit["params"]});
        let reply = both(root, true, tool("pptx_inspect", args)).await;
        assert!(reply.to_string().contains("call pptx_edit"), "{reply}");
    }
    for args in [
        json!({"op":"raw","path":"a.pptx","params":{"part_path":SLIDE}}),
        json!({"op":"validate","path":"a.pptx"}),
    ] {
        let reply = both(root, true, tool("pptx_inspect", args)).await;
        assert_ne!(reply["result"]["isError"], true, "{reply}");
    }
    assert_eq!(fs::read(root.join("a.pptx")).unwrap(), before);

    for (read_only, count) in [(false, 7), (true, 3)] {
        let list = json!({"jsonrpc":"2.0","id":1,"method":"tools/list"});
        let list = both(root, read_only, list).await;
        let tools = list["result"]["tools"].as_array().unwrap();
        let chars = list["result"].to_string().chars().count();
        println!(
            "tools/list read_only={read_only}: {} tools, {chars} chars",
            tools.len()
        );
        assert_eq!(tools.len(), count);
        assert!(chars <= 6_600, "{chars}");
        assert_eq!(list.to_string().contains("raw_set"), !read_only);
    }
}
