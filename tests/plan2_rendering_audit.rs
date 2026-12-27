//! Startup fonts and `missing_glyphs`, inline and contact sheet PNGs over MCP, and the audit
//! fields next to `findings`.
use axum::{body::Body, http::Request};
use bitefoundry_mcp::DEFAULT_MAX_OUTPUT_CHARS;
use bitefoundry_pptx::PptxDeck;
use cosmic_text::{fontdb, FontSystem};
use http_body_util::BodyExt;
use pptx_cli::{api, audit::SlideAudit, ops::PathScope, render::font_is_pdf_embeddable, serve};
use serde_json::{json, Value};
use std::{
    fs,
    io::{Cursor, Read, Write},
    path::Path,
    process::{Command, Output, Stdio},
};
use tempfile::{tempdir, TempDir};
use tower::ServiceExt;

const BIN: &str = env!("CARGO_BIN_EXE_pptx");
const KR: &[u8] = include_bytes!("fixtures/deck_kr.pptx");
/// Unassigned code points, which no font covers.
const UNKNOWN: &str = "\u{378}\u{379} \u{378}";

fn exec(root: &Path, name: &str, args: Value, max: usize) -> pptx_cli::ops::Result<Value> {
    let scope = PathScope::new(Some(root))?;
    let out = api::execute(&scope, name, &args, max)?;
    Ok(out.structured_content.unwrap())
}
fn call(root: &Path, name: &str, args: Value) -> Value {
    exec(root, name, args, DEFAULT_MAX_OUTPUT_CHARS).unwrap()
}
/// `kr.pptx` and a one-slide `a.pptx` whose slide 256 has the shapes of `edits`.
fn decks(edits: Value) -> TempDir {
    let d = tempdir().unwrap();
    fs::write(d.path().join("kr.pptx"), KR).unwrap();
    call(d.path(), "new", json!({"path":"a.pptx"}));
    if edits != json!([]) {
        call(d.path(), "edit", json!({"path":"a.pptx","edits":edits}));
    }
    d
}
fn add(text: &str, fill: Option<&str>, [x, y, w, h]: [i64; 4]) -> Value {
    let xfrm = json!({"off_x":x,"off_y":y,"ext_cx":w,"ext_cy":h});
    let mut op = json!({"op":"shape","action":"add","slide_id":256,"text":text,"xfrm":xfrm});
    if let Some(fill) = fill {
        op["fill"] = json!(fill);
    }
    op
}

fn message(tool: &str, args: Value) -> Value {
    json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":tool,"arguments":args}})
}
fn run_mcp(root: &Path, flags: &[&str], env: &[(&str, &Path)], msg: &Value) -> Output {
    let mut child = Command::new(BIN)
        .args(flags)
        .arg("--root")
        .arg(root)
        .arg("mcp")
        .envs(env.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A server that refuses its flags has already closed its input.
    let _ = writeln!(child.stdin.take().unwrap(), "{msg}");
    child.wait_with_output().unwrap()
}
fn stdio(root: &Path, flags: &[&str], env: &[(&str, &Path)], msg: &Value) -> Value {
    let out = run_mcp(root, flags, env, msg);
    let error = String::from_utf8_lossy(&out.stderr);
    let reply: Value =
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {error}"));
    reply["result"].clone()
}
/// The result over stdio and HTTP `/mcp`, which must agree.
async fn mcp(root: &Path, read_only: bool, tool: &str, args: Value) -> Value {
    let msg = message(tool, args);
    let app = serve::router(PathScope::new(Some(root)).unwrap(), read_only);
    let request = Request::post("/mcp")
        .header("host", "127.0.0.1:8080")
        .header("content-type", "application/json")
        .body(Body::from(msg.to_string()))
        .unwrap();
    let body = app.oneshot(request).await.unwrap().into_body();
    let reply: Value = serde_json::from_slice(&body.collect().await.unwrap().to_bytes()).unwrap();
    let flags: &[&str] = if read_only { &["--read-only"] } else { &[] };
    let result = stdio(root, flags, &[], &msg);
    assert_eq!(result, reply["result"]);
    result
}
fn inspect(op: &str, path: &str, params: Value) -> Value {
    json!({"op":op,"path":path,"params":params})
}
fn images(result: &Value) -> Vec<image::RgbaImage> {
    (result["content"].as_array().unwrap().iter())
        .filter(|c| c["type"] == "image")
        .map(|c| {
            assert_eq!(c["mimeType"], "image/png");
            let png = decode_base64(c["data"].as_str().unwrap());
            image::load_from_memory(&png).unwrap().into_rgba8()
        })
        .collect()
}
fn decode_base64(s: &str) -> Vec<u8> {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let (mut out, mut acc, mut bits) = (vec![], 0u32, 0);
    for b in s.bytes().filter(|b| *b != b'=') {
        acc = acc << 6 | ALPHABET.iter().position(|a| *a == b).unwrap() as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}
fn files(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut all: Vec<_> = (fs::read_dir(dir).unwrap())
        .map(|f| f.unwrap().path())
        .map(|p| (p.display().to_string(), fs::read(&p).unwrap()))
        .collect();
    all.sort();
    all
}
/// Rewrite one part of `path`.
fn patch(path: &Path, part: &str, edit: impl Fn(String) -> String) {
    let mut zip = zip::ZipArchive::new(Cursor::new(fs::read(path).unwrap())).unwrap();
    let mut out = zip::ZipWriter::new(Cursor::new(vec![]));
    let mut found = false;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).unwrap();
        let mut bytes = vec![];
        entry.read_to_end(&mut bytes).unwrap();
        let name = entry.name().unwrap().into_owned();
        if name == part {
            bytes = edit(String::from_utf8(bytes).unwrap()).into_bytes();
            found = true;
        }
        let options = zip::write::SimpleFileOptions::default();
        out.start_file(name, options).unwrap();
        out.write_all(&bytes).unwrap();
    }
    assert!(found, "{part}");
    fs::write(path, out.finish().unwrap().into_inner()).unwrap();
}
fn slide_part(path: &Path) -> String {
    let deck = PptxDeck::open(path).unwrap();
    deck.slides()[0].part_path.clone()
}
fn extended(report: &Value, check: &str) -> Vec<Value> {
    let all = report["extended_findings"].as_array().unwrap();
    all.iter()
        .filter(|f| f["check"] == check)
        .cloned()
        .collect()
}

#[test]
fn missing_glyphs_are_one_warning_per_result() {
    let d = decks(json!([
        add(UNKNOWN, None, [0, 0, 5000000, 900000]),
        add("plain", None, [0, 2000000, 5000000, 900000]),
        {"op":"slide","action":"add"}
    ]));
    let root = d.path();
    call(
        root,
        "edit",
        json!({"path":"a.pptx","edits":[
            {"op":"shape","action":"add","slide_id":257,"text":"\u{37a}\u{380}\u{380}"}
        ]}),
    );
    let export = |format: &str, slides: Value| {
        let args = json!({"path":"a.pptx","format":format,"output_path":format!("out-{format}"),"slide_ids":slides,"overwrite":true,"dpi":40});
        call(root, "export", args)
    };
    for format in ["pdf", "png", "svg", "html"] {
        let result = export(format, json!([256, 257]));
        let warnings = result["warnings"].as_array().unwrap();
        assert_eq!(warnings.len(), 1, "{format}: {result}");
        let w = &warnings[0];
        assert_eq!(w["code"], "missing_glyphs");
        // Three on the first slide and two on the second; the space is not counted.
        assert_eq!(w["count"], 5, "{format}: {result}");
        assert_eq!(w["sample_chars"], "\u{378}\u{379}\u{380}");
        assert!(!w["scripts"].as_array().unwrap().is_empty());
        assert!(!w["requested_fonts"].as_array().unwrap().is_empty());
        assert!(w["hint"].as_str().unwrap().contains("--font-dir"));
        // Only the selected slides count.
        assert_eq!(export(format, json!([257]))["warnings"][0]["count"], 2);
    }
    let audit = call(root, "audit", json!({"path":"a.pptx"}));
    assert_eq!(audit["warnings"][0]["count"], 5);
    let clean = decks(json!([add("plain", None, [0, 0, 5000000, 900000])]));
    let args = json!({"path":"a.pptx","format":"svg","output_path":"out"});
    assert!(call(clean.path(), "export", args).get("warnings").is_none());
}

#[test]
fn truncated_writes_keep_warnings_that_fit() {
    let d = decks(json!([add(UNKNOWN, None, [0, 0, 5000000, 900000])]));
    let export = |dir: &str, max| {
        let args = json!({"path":"a.pptx","format":"svg","output_path":dir});
        let out = exec(d.path(), "export", args, max).unwrap();
        assert!(d.path().join(dir).is_dir());
        out
    };
    let full = export("full", DEFAULT_MAX_OUTPUT_CHARS);
    let cut = json!({"ok":true,"truncated":true,"warnings":full["warnings"]});
    let fits = cut.to_string().chars().count();
    assert!(full.to_string().chars().count() > fits);
    assert_eq!(export("fits", fits), cut);
    assert_eq!(
        export("tight", fits - 1),
        json!({"ok":true,"truncated":true})
    );
}

/// A font configuration without any font, so a subprocess has only `--font-dir`.
#[cfg(target_os = "linux")]
fn no_fonts(dir: &Path) -> std::path::PathBuf {
    let empty = dir.join("empty");
    fs::create_dir(&empty).unwrap();
    let conf = dir.join("fonts.conf");
    let dir = empty.display();
    fs::write(
        &conf,
        format!("<?xml version=\"1.0\"?><fontconfig><dir>{dir}</dir></fontconfig>"),
    )
    .unwrap();
    conf
}

#[cfg(target_os = "linux")]
#[test]
fn startup_font_dir_supplies_the_only_fonts() {
    let d = decks(json!([add("Hello", None, [0, 0, 5000000, 900000])]));
    let home = tempdir().unwrap();
    let conf = no_fonts(home.path());
    let base = [("FONTCONFIG_FILE", conf.as_path())];
    let preview = message(
        "pptx_inspect",
        inspect(
            "slide_preview",
            "a.pptx",
            json!({"slide_id":256,"inline_image":true,"dpi":40}),
        ),
    );
    let pdf = message(
        "pptx_export",
        json!({"path":"a.pptx","format":"pdf","output_path":"a.pdf"}),
    );
    for msg in [&preview, &pdf] {
        let result = stdio(d.path(), &[], &base, msg);
        assert_eq!(result["isError"], true, "{result}");
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(
            text.contains("Install a font") && text.contains("--font-dir"),
            "{text}"
        );
    }
    assert!(!d.path().join("a.pdf").exists());

    // The first installed font that has the text and may be embedded.
    let mut system = FontSystem::new();
    let ids: Vec<_> = system.db().faces().map(|f| (f.id, f.weight)).collect();
    let usable = |&(id, weight): &(fontdb::ID, fontdb::Weight)| {
        let font = system.get_font(id, weight)?;
        let latin = (
            font.as_swash().charmap().map('H'),
            font.as_swash().charmap().map('e'),
        );
        let embeds = system.db().with_face_data(id, font_is_pdf_embeddable);
        (latin.0 != 0 && latin.1 != 0 && embeds == Some(true)).then_some(id)
    };
    let id = ids.iter().find_map(usable).expect("a Latin font");
    let (fontdb::Source::SharedFile(file, _) | fontdb::Source::File(file)) =
        &system.db().face(id).unwrap().source
    else {
        panic!()
    };
    let fonts = home.path().join("fonts");
    fs::create_dir(&fonts).unwrap();
    fs::copy(file, fonts.join(file.file_name().unwrap())).unwrap();
    let flag = ["--font-dir", fonts.to_str().unwrap()];
    let by_flag = stdio(d.path(), &flag, &base, &preview);
    let env = [base[0], ("BITEFOUNDRY_FONT_DIR", fonts.as_path())];
    assert_eq!(by_flag, stdio(d.path(), &[], &env, &preview));
    let image = &images(&by_flag)[0];
    assert!(
        image.pixels().any(|p| p.0[..3] != [255; 3]),
        "text is drawn"
    );
    assert!(by_flag["structuredContent"].get("warnings").is_none());
    let result = stdio(d.path(), &flag, &base, &pdf);
    assert_eq!(result["isError"], false, "{result}");

    let out = run_mcp(d.path(), &["--font-dir", "/missing/fonts"], &[], &preview);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("font directory not found"));
}

/// The studio in a pseudo terminal whose host has no fonts.
#[cfg(target_os = "linux")]
#[test]
fn studio_without_fonts_exits_with_advice() {
    let d = decks(json!([]));
    let home = tempdir().unwrap();
    let conf = no_fonts(home.path());
    for deck in ["a.pptx", "kr.pptx"] {
        let run = format!("timeout 60 {BIN} open --protocol kitty --ko {deck}");
        let out = Command::new("script")
            .args(["-qec", &run, "/dev/null"])
            .current_dir(d.path())
            .env("FONTCONFIG_FILE", &conf)
            .env("TERM", "xterm-kitty")
            .env_remove("NO_COLOR")
            .env("PPTX_DATA_DIR", home.path())
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(!text.contains("panicked"), "{text}");
        assert!(
            text.contains("Install a font") && text.contains("--font-dir"),
            "{text}"
        );
        assert_eq!(out.status.code(), Some(1), "{text}");
    }
}

#[tokio::test]
async fn slide_preview_returns_pngs_without_writing() {
    let d = decks(json!([]));
    let root = d.path();
    let before = files(root);
    let preview = |params: Value| {
        mcp(
            root,
            true,
            "pptx_inspect",
            inspect("slide_preview", "kr.pptx", params),
        )
    };

    let plain = preview(json!({"slide_id":256})).await;
    let off = preview(json!({"slide_id":256,"inline_image":false})).await;
    assert_eq!(plain, off);
    assert!(images(&plain).is_empty() && plain["structuredContent"]["shapes"].is_array());

    let one = preview(json!({"slide_id":256,"inline_image":true})).await;
    let shot = &images(&one)[0];
    let meta = &one["structuredContent"];
    assert_eq!(meta["dpi"], 150);
    assert_eq!(
        (meta["width_px"].clone(), meta["height_px"].clone()),
        (json!(shot.width()), json!(shot.height()))
    );
    assert_eq!(meta["shapes"], plain["structuredContent"]["shapes"]);

    let two = preview(json!({"slide_ids":[257,256],"inline_image":true})).await;
    let shots = images(&two);
    assert_eq!(shots.len(), 2);
    assert!(
        shots[1] == *shot && shots[0] != *shot,
        "in the requested order"
    );
    let ids: Vec<_> = (two["structuredContent"]["slides"]
        .as_array()
        .unwrap()
        .iter())
    .map(|s| s["slide_id"].clone())
    .collect();
    assert_eq!(ids, [257, 256]);
    assert!(images(&preview(json!({"slide_ids":[257,256]})).await).is_empty());

    for bad in [
        json!({"slide_id":256,"slide_ids":[256]}),
        json!({"inline_image":true}),
        json!({"grid":0}),
        json!({"grid":"wide"}),
        json!({"grid":1.5}),
        json!({"slide_ids":[999],"grid":"auto"}),
    ] {
        let result = preview(bad.clone()).await;
        assert_eq!(result["isError"], true, "{bad}: {result}");
        assert!(images(&result).is_empty());
    }
    assert_eq!(files(root), before);

    let tmp = tempdir().unwrap();
    let grid = message(
        "pptx_inspect",
        inspect("slide_preview", "kr.pptx", json!({"grid":"auto"})),
    );
    let result = stdio(root, &["--read-only"], &[("TMPDIR", tmp.path())], &grid);
    assert_eq!(images(&result).len(), 1);
    assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 0);
}

#[test]
fn drawn_slides_keep_their_pngs_and_warnings_in_a_tight_budget() {
    let long = "long shape text ".repeat(20);
    let d = decks(json!([
        add(UNKNOWN, None, [0, 0, 5000000, 900000]),
        add(&long, None, [0, 2000000, 5000000, 900000]),
        {"op":"slide","action":"add"}
    ]));
    for params in [
        json!({"slide_id":256,"inline_image":true,"dpi":40}),
        json!({"slide_ids":[256,257],"inline_image":true,"dpi":40}),
        json!({"grid":2,"dpi":40}),
    ] {
        let msg = message("pptx_inspect", inspect("slide_preview", "a.pptx", params));
        let preview = |max: usize| {
            let max = max.to_string();
            let result = stdio(d.path(), &["--max-output-chars", &max], &[], &msg);
            assert_eq!(result["isError"], false, "{result}");
            (images(&result), result["structuredContent"].clone())
        };
        let (pngs, full) = preview(DEFAULT_MAX_OUTPUT_CHARS);
        assert!(!pngs.is_empty() && full.get("truncated").is_none());
        let least = json!({"truncated":true,"warnings":full["warnings"]});
        let size = |v: &Value| v.to_string().chars().count();
        assert!(size(&least) < size(&full));
        for max in size(&least)..size(&full) {
            // Every process start costs time, so step through the sizes.
            if max != size(&least) && max % 60 != 0 {
                continue;
            }
            let (cut_pngs, cut) = preview(max);
            assert_eq!(cut_pngs, pngs);
            assert_eq!(cut["warnings"], full["warnings"], "{max}: {cut}");
            assert!(size(&cut) <= max, "{max}: {cut}");
            assert!(
                cut["truncated"] == true || cut["next_offset"].is_u64(),
                "{cut}"
            );
        }
        assert_eq!(preview(size(&least)).1, least);
        let (cut_pngs, cut) = preview(size(&least) - 1);
        assert_eq!((cut_pngs, cut), (pngs, json!({"truncated":true})));
    }
}

#[tokio::test]
async fn slide_ids_beyond_32_bits_name_no_slide() {
    let d = decks(json!([]));
    for inline in [true, false] {
        // 256 and 2 to the 32nd.
        let params = json!({"slide_id":4294967552u64,"inline_image":inline});
        let args = inspect("slide_preview", "kr.pptx", params);
        let result = mcp(d.path(), true, "pptx_inspect", args).await;
        assert_eq!(result["isError"], true, "{result}");
        assert!(images(&result).is_empty());
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("not found"), "{text}");
    }
}

#[tokio::test]
async fn contact_sheet_holds_each_slide_pixel_for_pixel() {
    let d = decks(json!([]));
    let preview = |params: Value| {
        mcp(
            d.path(),
            true,
            "pptx_inspect",
            inspect("slide_preview", "kr.pptx", params),
        )
    };
    // Two rows at this size are painted in more than one band.
    let sheet = preview(json!({"grid":1,"dpi":200})).await;
    let slides =
        images(&preview(json!({"slide_ids":[256,257],"dpi":200,"inline_image":true})).await);
    let grid = &sheet["structuredContent"]["grid"];
    assert_eq!(
        (grid["cols"].clone(), grid["rows"].clone()),
        (json!(1), json!(2))
    );
    let image = &images(&sheet)[0];
    assert_eq!(
        (grid["width_px"].clone(), grid["height_px"].clone()),
        (json!(image.width()), json!(image.height()))
    );
    let mut from = 0;
    for slide in &slides {
        let (w, h) = slide.dimensions();
        let same = |x: u32, y: u32| {
            slide
                .enumerate_pixels()
                .all(|(i, j, p)| image.get_pixel(x + i, y + j) == p)
        };
        let at = (from..=image.height() - h).find(|&y| (0..=image.width() - w).any(|x| same(x, y)));
        from = at.expect("the sheet has the slide") + h;
    }
    // Six slides side by side, wider than any one image a host shows.
    let slide = json!({"op":"slide","action":"add"});
    let d = decks(json!([slide, slide, slide, slide, slide]));
    let args = inspect("slide_preview", "a.pptx", json!({"grid":6,"dpi":100}));
    let wide = mcp(d.path(), true, "pptx_inspect", args).await;
    assert_eq!(wide["structuredContent"]["grid"]["cols"], 6);
    assert!(images(&wide)[0].width() > 6 * 1333);
}

#[tokio::test]
async fn png_export_writes_one_sheet_within_the_path_policy() {
    let d = decks(json!([]));
    let root = d.path();
    let export = |mut args: Value| {
        args["path"] = json!("kr.pptx");
        let result = stdio(root, &[], &[], &message("pptx_export", args.clone()));
        (result["isError"] == true, result)
    };
    let sheet =
        json!({"format":"png","output_path":"sheet.png","grid":2,"dpi":50,"inline_image":true});
    let (failed, result) = export(sheet.clone());
    assert!(!failed, "{result}");
    let meta = &result["structuredContent"];
    let file = image::open(root.join("sheet.png")).unwrap().into_rgba8();
    assert_eq!(meta["files"].as_array().unwrap().len(), 1);
    assert_eq!(
        (meta["width_px"].clone(), meta["height_px"].clone()),
        (json!(file.width()), json!(file.height()))
    );
    assert_eq!(meta["grid"]["cols"], 2);
    assert_eq!(images(&result), [file]);
    let quiet = json!({"format":"png","output_path":"quiet.png","grid":"auto","dpi":50});
    assert!(images(&export(quiet).1).is_empty() && root.join("quiet.png").is_file());

    let saved = fs::read(root.join("sheet.png")).unwrap();
    for (bad, reason) in [
        (sheet, "exists"),
        (
            json!({"format":"png","output_path":"kr.pptx","grid":2,"overwrite":true}),
            "",
        ),
        (
            json!({"format":"png","output_path":"../sheet.png","grid":2}),
            "",
        ),
        (
            json!({"format":"pdf","output_path":"a.pdf","grid":2}),
            "format png",
        ),
        (
            json!({"format":"svg","output_path":"a","inline_image":true}),
            "format png",
        ),
        (
            json!({"format":"png","output_path":"b.png","grid":0}),
            "grid",
        ),
        (
            json!({"format":"png","output_path":"b.png","inline_image":"yes"}),
            "inline_image",
        ),
    ] {
        let (failed, result) = export(bad.clone());
        assert!(
            failed && result.to_string().contains(reason),
            "{bad}: {result}"
        );
        assert!(images(&result).is_empty());
    }
    assert_eq!(fs::read(root.join("kr.pptx")).unwrap(), KR);
    assert_eq!(fs::read(root.join("sheet.png")).unwrap(), saved);
    assert!(!root.join("a.pdf").exists() && !root.join("b.png").exists());

    // A PNG per slide, each also inline.
    let (_, each) =
        export(json!({"format":"png","output_path":"each","dpi":50,"inline_image":true}));
    let paths = each["structuredContent"]["files"].as_array().unwrap();
    let saved: Vec<_> = (paths.iter())
        .map(|p| image::open(p.as_str().unwrap()).unwrap().into_rgba8())
        .collect();
    assert_eq!((images(&each), saved.len()), (saved.clone(), 2));
}

#[tokio::test]
async fn package_findings_survive_a_deck_that_does_not_open() {
    let d = decks(json!([add("Hi", None, [0, 0, 900000, 900000])]));
    let path = d.path().join("a.pptx");
    let slide = slide_part(&path);
    let audit = || {
        mcp(
            d.path(),
            true,
            "pptx_inspect",
            json!({"op":"audit","path":"a.pptx"}),
        )
    };
    // A built-in action has an empty relationship id.
    patch(&path, &slide, |xml| {
        let at = xml.find("<p:cNvPr id=\"2\"").unwrap();
        let end = at + xml[at..].find('>').unwrap();
        let open = xml[at..end].trim_end_matches('/');
        let rest = xml[end + 1..].trim_start_matches("</p:cNvPr>");
        format!(
            "{}{open}><a:hlinkClick xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" r:id=\"\" action=\"ppaction://media\"/></p:cNvPr>{rest}",
            &xml[..at]
        )
    });
    let result = audit().await;
    assert_eq!(
        result["structuredContent"]["package_findings"],
        json!([]),
        "{result}"
    );

    // A picture reference that no relationship declares.
    patch(&path, &slide, |xml| {
        xml.replace("r:id=\"\"", "r:id=\"rId77\"")
    });
    let result = audit().await;
    let report = &result["structuredContent"];
    let finding = &report["package_findings"][0];
    assert_eq!(finding["check"], "broken_part_ref");
    assert_eq!(finding["kind"], "undeclared_rel_ref");
    assert_eq!(
        (&finding["source_part"], &finding["rel_id"]),
        (&json!(slide), &json!("rId77"))
    );
    assert!(finding.get("slide_id").is_none() && finding.get("slide_index").is_none());
    assert_eq!(report["checks_run"].as_array().unwrap().len(), 7);

    // The slide itself is gone: nothing to index, but the reason is reported.
    let name = slide.rsplit('/').next().unwrap();
    patch(&path, "ppt/_rels/presentation.xml.rels", |xml| {
        xml.replace(name, "gone.xml")
    });
    let result = audit().await;
    assert_eq!(result["isError"], false, "{result}");
    let report = &result["structuredContent"];
    let broken = report["package_findings"].as_array().unwrap();
    let missing = broken
        .iter()
        .find(|f| f["kind"] == "missing_target_part")
        .unwrap();
    assert!(missing["target"].as_str().unwrap().ends_with("gone.xml"));
    assert!(!report["audit_error"].as_str().unwrap().is_empty());
    let cli = Command::new(BIN)
        .args([
            "--json",
            "--root",
            d.path().to_str().unwrap(),
            "audit",
            "a.pptx",
        ])
        .output()
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&cli.stdout).unwrap(),
        *report
    );

    fs::write(&path, b"not a package").unwrap();
    assert_eq!(audit().await["isError"], true);
}

/// The deck of `app_contract::audit_structural_checks_and_wcag_thresholds`.
#[tokio::test]
async fn stretched_picture_is_reported_beside_the_seven_findings() {
    let d = decks(json!([]));
    let root = d.path();
    let kr = PptxDeck::from_bytes(KR.to_vec(), Default::default()).unwrap();
    let names = kr.package().entry_names();
    let part = names.iter().find(|p| p.starts_with("ppt/media/")).unwrap();
    fs::write(root.join("art"), kr.package().read_part(part).unwrap()).unwrap();
    call(
        root,
        "edit",
        json!({"path":"a.pptx","edits":[
        {"op":"slide","action":"add"},
        {"op":"slide","action":"add"},
        {"op":"slide","slide_id":258,"action":"hidden","hidden":true},
        {"op":"slide","action":"background","slide_id":256,"fill":"FFFFFF"},
        {"op":"shape","slide_id":256,"action":"add","color":"888888","size_pt":17.9,"text":"{{name}}","xfrm":{"off_x":-2}},
        {"op":"shape","slide_id":256,"action":"add","fill":"FFFFFF","color":"888888","size_pt":18,"text":"large"},
        {"op":"shape","slide_id":256,"action":"add","fill":"FFFFFF","color":"888888","size_pt":14,"bold":true,"text":"bold"},
        {"op":"shape","slide_id":256,"action":"picture","picture_path":"art","xfrm":{"off_x":-100,"ext_cx":12200000,"ext_cy":6860000}},
        {"op":"notes","slide_id":256,"action":"set","text":"<TODO>"}
        ]}),
    );
    let cli = Command::new(BIN)
        .args([
            "--json",
            "--root",
            root.to_str().unwrap(),
            "audit",
            "a.pptx",
        ])
        .output()
        .unwrap();
    let cli: Value = serde_json::from_slice(&cli.stdout).unwrap();
    let result = mcp(
        root,
        true,
        "pptx_inspect",
        json!({"op":"audit","path":"a.pptx"}),
    )
    .await;
    let deck = PptxDeck::open(root.join("a.pptx")).unwrap();
    let library = json!(SlideAudit::run(&deck).unwrap());
    for report in [&cli, &result["structuredContent"], &library] {
        assert_eq!(report["findings"].as_array().unwrap().len(), 7, "{report}");
        assert_eq!(report["summary"], json!({"slides":3,"warnings":6,"info":1}));
        assert_eq!(report["checks_run"].as_array().unwrap().len(), 7);
        assert_eq!(report["fidelity_checks_run"].as_array().unwrap().len(), 4);
        let stretched = extended(report, "picture_aspect_distorted");
        assert_eq!(stretched.len(), 1, "{report}");
        assert_eq!(
            stretched[0]["recommended"],
            json!({"width":6860000,"height":6860000})
        );
    }
    let original = call(root, "audit", json!({"path":"kr.pptx"}));
    assert_eq!(original["extended_findings"], json!([]));
    assert_eq!(original["package_findings"], json!([]));
}

#[test]
fn aspect_follows_crop_tiles_and_groups() {
    let d = decks(json!([]));
    let root = d.path();
    let png = image::RgbaImage::from_pixel(200, 100, image::Rgba([9, 9, 9, 255]));
    png.save(root.join("art.png")).unwrap();
    let picture = |x: i64, w: i64, h: i64| json!({"op":"shape","slide_id":256,"action":"picture","picture_path":"art.png","xfrm":{"off_x":x,"ext_cx":w,"ext_cy":h}});
    call(
        root,
        "edit",
        json!({"path":"a.pptx","edits":[
            picture(0, 2000000, 1000000),
            picture(2000000, 2080000, 1000000),
            picture(5000000, 1000000, 1000000),
            picture(7000000, 1000000, 1000000),
            {"op":"picture","slide_id":256,"shape_id":4,"crop":{"left":50000}}
        ]}),
    );
    let ids = |report: &Value| -> Vec<u64> {
        let found = extended(report, "picture_aspect_distorted");
        found
            .iter()
            .map(|f| f["shape_id"].as_u64().unwrap())
            .collect()
    };
    let audit = || call(root, "audit", json!({"path":"a.pptx"}));
    let report = audit();
    // The second is 4% off, the third shows a square half of its image.
    assert_eq!(ids(&report), [5], "{report}");
    let found = extended(&report, "picture_aspect_distorted");
    assert_eq!(
        found[0]["recommended"],
        json!({"width":1000000,"height":500000})
    );

    // Tiles keep the image's shape whatever the frame, unless their scales differ.
    let path = root.join("a.pptx");
    let slide = slide_part(&path);
    patch(&path, &slide, |xml| {
        let at = xml.find("<p:cNvPr id=\"5\"").unwrap();
        let (head, tail) = xml.split_at(at);
        let start = tail.find("<a:stretch").unwrap();
        let end = tail.find("</a:stretch>").unwrap() + "</a:stretch>".len();
        format!("{head}{}<a:tile tx=\"0\" ty=\"0\" sx=\"50000\" sy=\"50000\" flip=\"none\" algn=\"tl\"/>{}", &tail[..start], &tail[end..])
    });
    assert_eq!(ids(&audit()), [0u64; 0]);
    patch(&path, &slide, |xml| {
        xml.replace("sy=\"50000\"", "sy=\"70000\"")
    });
    let report = audit();
    assert_eq!(ids(&report), [5]);
    // One image stretched over this size would look right.
    let tiled = &extended(&report, "picture_aspect_distorted")[0];
    assert_eq!(
        tiled["recommended"],
        json!({"width":1000000,"height":500000})
    );
    let advice = tiled["message"].as_str().unwrap();
    assert!(advice.contains("sy to 50000"), "{advice}");

    // A group that stretches its children to twice their width.
    patch(&path, &slide, |xml| {
        let at = xml.find("<p:pic>").unwrap();
        let end = xml.find("</p:pic>").unwrap() + "</p:pic>".len();
        let group = "<p:grpSp><p:nvGrpSpPr><p:cNvPr id=\"90\" name=\"g\"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"4000000\" cy=\"1000000\"/><a:chOff x=\"0\" y=\"0\"/><a:chExt cx=\"2000000\" cy=\"1000000\"/></a:xfrm></p:grpSpPr>";
        format!(
            "{}{group}{}</p:grpSp>{}",
            &xml[..at],
            &xml[at..end],
            &xml[end..]
        )
    });
    assert_eq!(ids(&audit()), [2, 5]);

    // The same group around equal tiles, then around tiles that make up for it.
    let tile = |sx: u32, sy: u32| {
        patch(&path, &slide, |xml| {
            let start = xml.find("<a:stretch").unwrap();
            let end = xml.find("</a:stretch>").unwrap() + "</a:stretch>".len();
            format!(
                "{}<a:tile tx=\"0\" ty=\"0\" sx=\"{sx}\" sy=\"{sy}\" flip=\"none\" algn=\"tl\"/>{}",
                &xml[..start],
                &xml[end..]
            )
        })
    };
    tile(40000, 40000);
    let report = audit();
    assert_eq!(ids(&report), [2, 5]);
    let grouped = &extended(&report, "picture_aspect_distorted")[0];
    assert_eq!(
        grouped["recommended"],
        json!({"width":1000000,"height":1000000})
    );
    let advice = grouped["message"].as_str().unwrap();
    assert!(advice.contains("sy to 80000"), "{advice}");
    patch(&path, &slide, |xml| {
        xml.replace("sy=\"40000\"", "sy=\"80000\"")
    });
    assert_eq!(ids(&audit()), [5]);
}

#[test]
fn occlusion_follows_order_opacity_and_groups() {
    let wide = [1000000, 1000000, 4000000, 800000];
    let audit = |edits: Value, change: &dyn Fn(String) -> String| {
        let d = decks(edits);
        let path = d.path().join("a.pptx");
        patch(&path, &slide_part(&path), change);
        extended(
            &call(d.path(), "audit", json!({"path":"a.pptx"})),
            "z_order_occlusion",
        )
    };
    let same = |xml: String| xml;
    let label = || add("Quarterly revenue overview", None, wide);
    let found = audit(json!([label(), add("", Some("FF0000"), wide)]), &same);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(
        (&found[0]["shape_id"], &found[0]["covered_by"]),
        (&json!(2), &json!([3]))
    );
    // Below the text, clear, hidden, or beside it.
    assert!(audit(json!([add("", Some("FF0000"), wide), label()]), &same).is_empty());
    let clear = |xml: String| {
        xml.replace(
            "<a:srgbClr val=\"FF0000\"/>",
            "<a:srgbClr val=\"FF0000\"><a:alpha val=\"10000\"/></a:srgbClr>",
        )
    };
    assert!(audit(json!([label(), add("", Some("FF0000"), wide)]), &clear).is_empty());
    let hidden = |xml: String| xml.replace("<p:cNvPr id=\"3\"", "<p:cNvPr id=\"3\" hidden=\"1\"");
    assert!(audit(json!([label(), add("", Some("FF0000"), wide)]), &hidden).is_empty());
    let beside = [1000000, 3000000, 4000000, 800000];
    assert!(audit(json!([label(), add("", Some("FF0000"), beside)]), &same).is_empty());
    // Its group moves the same shape onto the text.
    let grouped = |xml: String| {
        let start = xml.rfind("<p:sp>").unwrap();
        let end = xml.rfind("</p:sp>").unwrap() + "</p:sp>".len();
        let group = "<p:grpSp><p:nvGrpSpPr><p:cNvPr id=\"90\" name=\"g\"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr><a:xfrm><a:off x=\"1000000\" y=\"1000000\"/><a:ext cx=\"4000000\" cy=\"800000\"/><a:chOff x=\"1000000\" y=\"3000000\"/><a:chExt cx=\"4000000\" cy=\"800000\"/></a:xfrm></p:grpSpPr>";
        format!(
            "{}{group}{}</p:grpSp>{}",
            &xml[..start],
            &xml[start..end],
            &xml[end..]
        )
    };
    assert_eq!(
        audit(json!([label(), add("", Some("FF0000"), beside)]), &grouped).len(),
        1
    );
    // A card is hidden from a fifth of it, whether the shape over it crosses its edge or not.
    let card = || add("", Some("DDEEFF"), [1000000, 1000000, 4000000, 2000000]);
    let over = |x: i64, w: i64| add("", Some("0000FF"), [x, 1000000, w, 2000000]);
    for (x, w, found) in [
        (1500000, 2000000, 1),
        (1500000, 700000, 0),
        (4400000, 2000000, 0),
        (4200000, 2000000, 1),
        (4000000, 2000000, 1),
    ] {
        assert_eq!(audit(json!([card(), over(x, w)]), &same).len(), found);
    }
    // So is a slide-wide backdrop.
    let backdrop = add("", Some("DDEEFF"), [0, 0, 12192000, 6858000]);
    let half = add("", Some("0000FF"), [0, 0, 6096000, 6858000]);
    assert_eq!(audit(json!([backdrop, half]), &same).len(), 1);
}

#[test]
fn occlusion_keeps_shapes_apart_after_flipped_text() {
    let at = |y: i64| [1000000, y, 4000000, 800000];
    let text = |y| add("Quarterly revenue overview", None, at(y));
    // Two covered text boxes, then a panel on its own that nothing hides.
    let edits = json!([
        text(500000),
        add("", Some("FF0000"), at(500000)),
        text(2000000),
        add("", Some("00FF00"), at(2000000)),
        add("", Some("DDEEFF"), at(4000000)),
    ]);
    let flips = [[0, 0], [1, 0], [0, 1], [1, 1]];
    for ([h, v], grouped) in flips.into_iter().flat_map(|f| [(f, false), (f, true)]) {
        let d = decks(edits.clone());
        let path = d.path().join("a.pptx");
        patch(&path, &slide_part(&path), |xml| {
            let id = xml.find("<p:cNvPr id=\"2\"").unwrap();
            let start = xml[..id].rfind("<p:sp>").unwrap();
            let end = id + xml[id..].find("</p:sp>").unwrap() + "</p:sp>".len();
            let flips = format!("flipH=\"{h}\" flipV=\"{v}\"");
            let shape = xml[start..end].replace("flipH=\"0\" flipV=\"0\"", &flips);
            assert!(shape.contains(&flips));
            let (open, close) = if grouped {
                ("<p:grpSp><p:nvGrpSpPr><p:cNvPr id=\"90\" name=\"g\"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"9000000\" cy=\"6000000\"/><a:chOff x=\"0\" y=\"0\"/><a:chExt cx=\"9000000\" cy=\"6000000\"/></a:xfrm></p:grpSpPr>", "</p:grpSp>")
            } else {
                ("", "")
            };
            format!("{}{open}{shape}{close}{}", &xml[..start], &xml[end..])
        });
        let report = call(d.path(), "audit", json!({"path":"a.pptx"}));
        let found = extended(&report, "z_order_occlusion");
        let found: Vec<_> = (found.iter())
            .map(|f| {
                let percent = f["message"].as_str().unwrap().split_once('%').unwrap().0;
                json!([f["shape_id"], f["covered_by"], percent])
            })
            .collect();
        assert_eq!(
            json!(found),
            json!([[2, [3], "100"], [4, [5], "100"]]),
            "{h} {v} {grouped}"
        );
    }
}

#[test]
fn occlusion_starts_at_exactly_a_fifth() {
    const PT: i64 = 12700;
    // The size of a shape and of the one over its corner, in points.
    for (size, over, found) in [
        ([100, 100], [44, 45], 0),
        ([100, 100], [45, 45], 1),
        ([100, 100], [20, 100], 1),
        ([100, 100], [100, 20], 1),
        ([100, 100], [199, 10], 0),
        // A fifth of the short side of a flat shape.
        ([370, 37], [74, 37], 1),
        ([300, 15], [300, 3], 1),
        ([35, 330], [7, 330], 1),
    ] {
        for [x, y] in [[0, 0], [1000000, 1000000], [1234567, 2345678]] {
            let shape = |fill: &str, [w, h]: [i64; 2]| add("", Some(fill), [x, y, w * PT, h * PT]);
            let d = decks(json!([shape("DDEEFF", size), shape("0000FF", over)]));
            let report = call(d.path(), "audit", json!({"path":"a.pptx"}));
            let all = extended(&report, "z_order_occlusion");
            assert_eq!(all.len(), found, "{size:?} {over:?} {x} {y}: {all:?}");
        }
    }
}

#[test]
fn charts_tables_and_pictures_hide_what_they_are_opaque_over() {
    let area = [1000000, 1000000, 4000000, 2000000];
    let xfrm = json!({"off_x":area[0],"off_y":area[1],"ext_cx":area[2],"ext_cy":area[3]});
    let d = decks(json!([
        add("", Some("DDEEFF"), area),
        {"op":"chart","action":"upsert","slide_id":256,"kind":"line","title":"T","xfrm":xfrm,
         "series":[{"name":"S","categories":["a","b"],"values":[1,2]}]},
    ]));
    let hidden = |d: &TempDir| {
        let report = call(d.path(), "audit", json!({"path":"a.pptx"}));
        let found = extended(&report, "z_order_occlusion");
        found.first().map(|f| {
            assert_eq!((&f["shape_id"], &f["covered_by"]), (&json!(2), &json!([3])));
            let percent = f["message"].as_str().unwrap().split_once('%').unwrap().0;
            percent.parse::<u32>().unwrap()
        })
    };
    // Lines alone hide little; the chart's own background hides all.
    assert_eq!(hidden(&d), None);
    let path = d.path().join("a.pptx");
    let deck = PptxDeck::open(&path).unwrap();
    let names = deck.package().entry_names();
    let chart = (names.iter().find(|n| n.starts_with("ppt/charts/chart"))).unwrap();
    let background = |alpha: u32| {
        format!("</c:chart><c:spPr><a:solidFill xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\"><a:srgbClr val=\"FFFFFF\"><a:alpha val=\"{alpha}\"/></a:srgbClr></a:solidFill></c:spPr>")
    };
    patch(&path, chart, |xml| {
        xml.replace("</c:chart>", &background(100000))
    });
    assert_eq!(hidden(&d), Some(100));
    patch(&path, chart, |xml| {
        xml.replace("val=\"100000\"", "val=\"10000\"")
    });
    assert_eq!(hidden(&d), None);

    let table = |style: &str| {
        let mut op = json!({"op":"table","slide_id":256,"rows":[["a","b"],["c","d"]],"xfrm":xfrm});
        op["style_id"] = json!(style);
        decks(json!([add("", Some("DDEEFF"), area), op]))
    };
    // Medium Style 2 fills its cells, No Style, No Grid leaves them clear.
    let filled = hidden(&table("{5C22544A-7EE6-4342-B048-85BDC9FD1C3A}"));
    assert!(filled >= Some(99), "{filled:?}");
    assert_eq!(
        hidden(&table("{2D5ABB26-0587-4C30-8999-92F81FD0307C}")),
        None
    );

    // Opaque left of `edge`, clear right of it.
    let picture = |edge: u32, crop: Value| {
        let d = decks(json!([add("", Some("DDEEFF"), area)]));
        let png = image::RgbaImage::from_fn(200, 100, |x, _| {
            image::Rgba([9, 9, 9, if x < edge { 255 } else { 0 }])
        });
        png.save(d.path().join("art.png")).unwrap();
        let edits = json!([
            {"op":"shape","slide_id":256,"action":"picture","picture_path":"art.png","xfrm":xfrm},
            {"op":"picture","slide_id":256,"shape_id":3,"crop":crop},
        ]);
        call(d.path(), "edit", json!({"path":"a.pptx","edits":edits}));
        d
    };
    let whole = json!({"left":0});
    assert_eq!(hidden(&picture(200, whole.clone())), Some(100));
    let half = hidden(&picture(100, whole.clone())).unwrap();
    assert!((49..=51).contains(&half), "{half}");
    assert_eq!(hidden(&picture(30, whole)), None);
    // The crop shows the clear half only.
    assert_eq!(hidden(&picture(100, json!({"left":50000}))), None);
}

#[test]
fn adjusts_outside_the_documented_range_are_reported() {
    let check = |geometry: &str| {
        let d = decks(json!([add("", Some("FF0000"), [0, 0, 2000000, 1000000])]));
        let path = d.path().join("a.pptx");
        patch(&path, &slide_part(&path), |xml| {
            let start = xml.find("<a:prstGeom").unwrap();
            let end = xml.find("</a:prstGeom>").unwrap() + "</a:prstGeom>".len();
            format!("{}{geometry}{}", &xml[..start], &xml[end..])
        });
        let report = call(d.path(), "audit", json!({"path":"a.pptx"}));
        extended(&report, "preset_adjust_refused").len()
    };
    let geometry = |name: &str, adjust: &str, value: i64| {
        format!("<a:prstGeom prst=\"{name}\"><a:avLst><a:gd name=\"{adjust}\" fmla=\"val {value}\"/></a:avLst></a:prstGeom>")
    };
    for (name, adjust, value, refused) in [
        ("roundRect", "adj", 50000, 0),
        ("roundRect", "adj", 50001, 1),
        ("roundRect", "adj", -1, 1),
        ("rightArrow", "adj1", 100001, 1),
        // The head length is limited by the arrow's own size: twice as wide as it is high.
        ("rightArrow", "adj2", 200000, 0),
        ("rightArrow", "adj2", 200001, 1),
        ("rightArrow", "adj2", 900000, 1),
        ("downArrow", "adj2", 100000, 0),
        ("downArrow", "adj2", 100001, 1),
        ("rightArrow", "adj2", -1, 1),
        ("rect", "adj", 900000, 0),
        // Callout tips may lie anywhere.
        ("wedgeRectCallout", "adj1", -900000, 0),
    ] {
        assert_eq!(
            check(&geometry(name, adjust, value)),
            refused,
            "{name} {adjust} {value}"
        );
    }
}
