mod common;

use anyhow::Result;
use bitefoundry_pptx::{PptxDeck, PptxEdit, Transform2D};
use bitefoundry_xlsx::{CellCoord, CellValue, XlsxWorkbook};
use common::{Client, Transport};
use pptx_cli::{
    export::{export_markdown, export_pdf, export_pngs, ExportOptions, PdfLayout},
    index,
    session::DeckSession,
    studio::{input::handle_event, ActionId, StudioApp},
};
use ratatui::{
    crossterm::event::{
        Event,
        KeyCode::{self, *},
        KeyEvent, KeyModifiers as Mods, MouseButton, MouseEvent, MouseEventKind,
    },
    layout::Rect,
};
use serde_json::json;
use std::{fs, io::Read, path::Path};
use tempfile::tempdir;
use zip::ZipArchive;

const AREA: Rect = Rect::new(0, 0, 160, 48);
const CELL: (u16, u16) = (9, 18);
const KR: &str = "tests/fixtures/deck_kr.pptx";

fn key(app: &mut StudioApp, code: KeyCode) {
    handle_event(app, Event::Key(KeyEvent::new(code, Mods::NONE)), AREA);
}

fn card(app: &StudioApp) -> Transform2D {
    app.session.deck().shapes(256).unwrap()[0].raw_xfrm.unwrap()
}

// Drive the real canvas in terminal cells. Each pointer gesture must add one history item.
fn drag(app: &mut StudioApp, from: [f32; 2], delta: [u16; 2]) -> Transform2D {
    use MouseEventKind::{Down, Drag, Up};
    let before = card(app);
    let [x, y] = app.viewport.pt_to_px(from);
    let (x, y) = ((x / CELL.0 as f32) as u16, (y / CELL.1 as f32) as u16);
    for (kind, [dx, dy]) in [
        (Down(MouseButton::Left), [0, 0]),
        (Drag(MouseButton::Left), delta),
        (Up(MouseButton::Left), delta),
    ] {
        handle_event(
            app,
            Event::Mouse(MouseEvent {
                kind,
                column: x + dx,
                row: y + dy,
                modifiers: Mods::NONE,
            }),
            AREA,
        );
    }
    let after = card(app);
    assert_ne!(after, before);
    let id = app.ui.selected_shape_id.unwrap();
    app.perform_action(ActionId::Undo);
    assert_eq!(card(app), before);
    app.perform_action(ActionId::Redo);
    assert_eq!(card(app), after);
    app.ui.selected_shape_id = Some(id);
    after
}

#[tokio::test]
async fn scenario_a_studio_to_slideshow_exports_and_reopen() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let cli = Client::new(root, Transport::Cli, false);
    cli.run("new", json!({})).await;
    cli.run("edit",json!({"edits":[
        {"op":"shape","action":"add","slide_id":256,"name":"KPI","text":"中 94%","size_pt":24,"fill":"102640","color":"FFFFFF","xfrm":{"off_x":7620000,"off_y":2540000,"ext_cx":2540000,"ext_cy":1270000}},
        {"op":"shape","action":"add","slide_id":256,"name":"Body","text":"Renewals rose three points","xfrm":{"off_x":609600,"off_y":1714500,"ext_cx":6800000,"ext_cy":650000}},
        {"op":"chart","action":"upsert","slide_id":256,"kind":"col","title":"Renewals","series":[{"name":"Rate","categories":["Q3","Q4"],"values":[91,94]}],"xfrm":{"off_y":2540000,"ext_cx":6000000,"ext_cy":3650000}},
        {"op":"slide","action":"add"},
        {"op":"table","action":"set","slide_id":257,"rows":[["Quarter","Renewals"],["Q4","94%"]]}
    ]})).await;
    let mut app = StudioApp::new(DeckSession::open(root.join("a.pptx"))?, false, false);
    let size = &app.session.deck().summary().slide_size;
    assert_eq!(size.cx_emu * 9, size.cy_emu * 16);
    // This slide has a chart and a KPI card below a top-aligned title.
    app.perform_action(ActionId::CycleLayout);
    assert_eq!(app.frame_view().active_layout_name, "TitleAndContent");
    for (action, text) in [
        (ActionId::EditTitle, "Quarterly results"),
        (ActionId::EditNotes, "Explain the change"),
    ] {
        app.perform_action(action);
        handle_event(&mut app, Event::Paste(text.into()), AREA);
        app.commit_inline_edit();
    }
    app.render_pixel_rgba(AREA, CELL).unwrap();
    let moved = drag(&mut app, [700., 250.], [4, 2]);
    assert!(moved.off_x > 7620000 && moved.off_y > 2540000);
    let pt = |emu: i64| emu as f32 / 12700.;
    let resized = drag(
        &mut app,
        [
            pt(moved.off_x + moved.ext_cx),
            pt(moved.off_y + moved.ext_cy),
        ],
        [3, 1],
    );
    assert!(resized.ext_cx > moved.ext_cx && resized.ext_cy > moved.ext_cy);
    let handle = [
        pt(resized.off_x + resized.ext_cx / 2),
        pt(resized.off_y) - 24. / app.viewport.scale_px_per_pt,
    ];
    let rotated = drag(&mut app, handle, [6, 1]);
    assert_ne!(rotated.rot_60k, 0);

    let selected = app.ui.selected_shape_id;
    key(&mut app, F(2));
    handle_event(
        &mut app,
        Event::Key(KeyEvent::new(Char(' '), Mods::SHIFT)),
        AREA,
    );
    key(&mut app, Char('g'));
    key(&mut app, F(6));
    assert!(app.text_ui && app.editor.composing());
    key(&mut app, Char('k'));
    key(&mut app, Char('s'));
    key(&mut app, F(6));
    assert!(!app.text_ui);
    assert_eq!(app.draft, "中 94%한");
    app.render_pixel_rgba(AREA, CELL).unwrap();
    key(&mut app, F(5));
    assert!(app.ui.slideshow.is_some());
    let (w, h, frame) = app.render_pixel_rgba(AREA, CELL).unwrap();
    assert_eq!((w, h, app.layout.canvas), (1440, 864, AREA));
    assert!(app.hits.is_empty() && frame.as_chunks::<4>().0.contains(&[16, 38, 64, 255]));
    key(&mut app, Right);
    assert_eq!(app.current_slide_id(), Some(257));
    let small = Rect::new(0, 0, 100, 32);
    handle_event(&mut app, Event::Resize(100, 32), small);
    app.render_pixel_rgba(small, CELL).unwrap();
    assert_eq!(app.layout.canvas, small);
    key(&mut app, F(6));
    assert!(app.text_ui && app.ui.slideshow.is_none());
    key(&mut app, F(6));
    // F5 committed the draft before the show, so the show's navigation stays.
    assert!(app.manip.text_draft.is_none() && selected.is_some());
    assert_eq!(
        (app.current_slide_id(), app.ui.selected_shape_id),
        (Some(257), None)
    );
    app.select_slide(256);
    assert_eq!(app.active_notes_text(), "Explain the change");

    let deck = app.session.deck();
    for (layout, pages) in [
        (PdfLayout::Deck, 2),
        (PdfLayout::Notes, 2),
        (PdfLayout::Handout4, 1),
    ] {
        let path = root.join(format!("{layout:?}.pdf"));
        let pdf = export_pdf(
            deck,
            &path,
            &ExportOptions {
                layout,
                ..Default::default()
            },
        )?;
        assert_eq!(pdf.pages, pages);
        let bytes = fs::read(path)?;
        assert!(
            bytes.starts_with(b"%PDF-") && String::from_utf8_lossy(&bytes).contains("/ToUnicode")
        );
    }
    let pngs = export_pngs(deck, &root.join("frames"), &Default::default())?;
    assert_eq!((pngs.dpi, pngs.files.len()), (150, 2));
    for file in pngs.files {
        assert_eq!(image::image_dimensions(file)?, (2000, 1125));
    }
    let script = root.join("talk.md");
    export_markdown(deck, Some(&script), &Default::default())?;
    let md = fs::read_to_string(script)?;
    for part in [
        "Quarterly results",
        "Renewals rose three points",
        "中 94%한",
        "Chart (Col): Renewals",
        "| Q4 | 94% |",
        "Explain the change",
    ] {
        assert!(md.contains(part), "{md}");
    }
    let saved = root.join("review.pptx");
    app.session.save_as(&saved, Default::default())?;
    let deck = PptxDeck::open(saved)?;
    assert_eq!(deck.slides().len(), 2);
    assert_eq!(deck.shapes(256)?[0].raw_xfrm, Some(rotated));
    let chart = deck.charts(256)?.remove(0);
    let book = deck.package().read_part(&chart.workbook_part.unwrap())?;
    let wb = XlsxWorkbook::from_bytes(book, Default::default())?;
    assert_eq!(
        wb.get_cell("Sheet1", CellCoord::from_a1("B3").unwrap())?
            .value,
        CellValue::Number(94.)
    );
    Ok(())
}

fn verify_untouched_parts(edited: &Path) -> Result<()> {
    let mut original = ZipArchive::new(fs::File::open(KR)?)?;
    let mut saved = ZipArchive::new(fs::File::open(edited)?)?;
    let mut checked = 0;
    for i in 0..original.len() {
        let mut before = original.by_index_raw(i)?;
        let name = before.name()?.into_owned();
        // Slide 1 and the relationships/content types needed for the first comment.
        if matches!(
            name.as_str(),
            "ppt/slides/slide1.xml"
                | "ppt/slides/_rels/slide1.xml.rels"
                | "ppt/_rels/presentation.xml.rels"
                | "[Content_Types].xml"
        ) {
            continue;
        }
        let mut after = saved.get_raw_by_raw_name(name.as_bytes())?;
        assert_eq!(before.crc32(), after.crc32(), "{name}");
        let mut a = Vec::new();
        let mut b = Vec::new();
        before.read_to_end(&mut a)?;
        after.read_to_end(&mut b)?;
        assert!(a == b, "Compressed data changed in {name}");
        checked += 1;
    }
    assert_eq!(checked, 26);
    Ok(())
}

#[tokio::test]
async fn scenario_b_lossless_edit_and_external_change_rescue() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("a.pptx");
    fs::copy(KR, &path)?;
    let api = Client::new(dir.path(), Transport::Http, false);
    api.run("edit",json!({"edits":[
        {"op":"text","action":"set","slide_id":256,"shape_id":100000,"text":"매출 보고서"},
        {"op":"shape","action":"move","slide_id":256,"shape_id":100001,"xfrm":{"off_x":1440000}},
        {"op":"comment","action":"add","slide_id":256,"author":"Lee","text":"확인 필요"}
    ]})).await;
    verify_untouched_parts(&path)?;
    let slide = &api.run("get", json!({"slide_id":256})).await["slides"][0];
    assert_eq!(slide["shapes"][0]["text"], "매출 보고서");
    assert_eq!(slide["shapes"][1]["xfrm"]["off_x"], 1440000);
    let comments = api.run("list-comments", json!({})).await;
    assert_eq!(comments["comments"][0]["format"], "modern365");
    assert_eq!(comments["comments"][0]["text"], "확인 필요");

    let mut local = DeckSession::open(&path)?;
    let mut reload = DeckSession::open(&path)?;
    local.apply_edits(
        &[PptxEdit::SetSlideHidden {
            slide_id: 257,
            hidden: true,
        }],
        &Default::default(),
    )?;
    assert!(!local.has_external_change()?);
    fs::copy(KR, &path)?;
    assert!(local.has_external_change()? && reload.has_external_change()?);
    assert!(local
        .save(Default::default())
        .unwrap_err()
        .to_string()
        .contains("source changed"));
    let rescue = dir.path().join("rescue.pptx");
    local.save_as(&rescue, Default::default())?;
    let recovered = PptxDeck::open(rescue)?;
    assert!(recovered.slides()[1].hidden);
    assert_eq!(recovered.comments(256)?[0].text, "확인 필요");
    reload.reload()?;
    assert!(!reload.has_external_change()?);
    assert!(reload.deck().comments(256)?.is_empty());
    assert_eq!(fs::read(&path)?, fs::read(KR)?);
    Ok(())
}

#[test]
fn multi_png_refusal_and_overwrite_rollback() -> Result<()> {
    let dir = tempdir()?;
    let deck = PptxDeck::open(KR)?;
    let first = dir.path().join("slide-001.png");
    let second = dir.path().join("slide-002.png");
    fs::write(&second, b"second")?;
    let mut options = ExportOptions {
        dpi: 36,
        ..Default::default()
    };
    assert!(export_pngs(&deck, dir.path(), &options).is_err());
    assert!(!first.exists());
    fs::write(&first, b"first")?;
    options.overwrite = true;
    #[cfg(windows)]
    {
        // Permit backup reads but deny replacement of the second destination.
        use std::os::windows::fs::OpenOptionsExt;
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&second)?;
        assert!(export_pngs(&deck, dir.path(), &options).is_err());
        drop(lock);
        assert_eq!(fs::read(&first)?, b"first");
        assert_eq!(fs::read(&second)?, b"second");
        assert_eq!(fs::read_dir(dir.path())?.count(), 2);
    }
    let pngs = export_pngs(&deck, dir.path(), &options)?;
    assert_eq!(pngs.files, [first, second]);
    for file in pngs.files {
        assert_eq!(image::image_dimensions(file)?, (480, 270));
    }
    Ok(())
}

#[tokio::test]
async fn scenario_c_agent_audit_fix_and_scoped_exports() -> Result<()> {
    if !common::isolated_index("scenario_c_agent_audit_fix_and_scoped_exports")? {
        return Ok(());
    }
    for transport in [Transport::Http, Transport::Stream, Transport::StdioMcp] {
        let dir = tempdir()?;
        let root = dir.path();
        let api = Client::new(root, transport, false);
        let ro = Client::new(root, transport, true);
        api.run("new", json!({})).await;
        let imported = api
            .run(
                "import-markdown",
                json!({"markdown":"## Outlook\n- Review renewals\n> Call the team"}),
            )
            .await;
        assert_eq!(imported["slide_count"], 1);
        let added = api.run("slide", json!({"action":"add","index":0})).await;
        assert_eq!(added["slide_count"], 2);
        let outline = ro.run("outline", json!({})).await;
        let [cover, outlook] = [0, 1].map(|i| outline["slides"][i]["slide_id"].clone());
        assert_eq!(outline["slides"][1]["title"], "Outlook");
        api.run("chart",json!({"action":"upsert","slide_id":outlook,"kind":"line","series":[{"name":"Units","categories":["Q3","Q4"],"values":[40,50]}]})).await;
        api.run("shape",json!({"action":"add","slide_id":cover,"text":"Revenue rose by twenty percent","size_pt":16,"fill":"FFFFFF","color":"888888","xfrm":{"ext_cx":900000,"ext_cy":200000}})).await;
        let audit = ro.run("audit", json!({})).await;
        assert_eq!(
            audit["checks_run"],
            json!([
                "missing_alt",
                "unreplaced_token",
                "empty_slide",
                "missing_notes",
                "shape_off_slide",
                "low_contrast",
                "text_overflow"
            ])
        );
        let findings = audit["findings"].as_array().unwrap();
        let contrast = findings
            .iter()
            .find(|f| f["check"] == "low_contrast")
            .unwrap();
        assert!(contrast["contrast_ratio"].as_f64().unwrap() < 4.5);
        let id = &contrast["shape_id"];
        assert!(findings
            .iter()
            .any(|f| f["check"] == "text_overflow" && f["shape_id"] == *id));
        api.run("shape",json!({"action":"update","slide_id":cover,"shape_id":id,"text":"Revenue rose by twenty percent","size_pt":16,"color":"102640","xfrm":{"ext_cx":8000000,"ext_cy":1500000}})).await;
        let fixed = ro.run("audit", json!({})).await;
        assert!(
            !fixed["findings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["slide_id"] == cover && f["shape_id"] == *id),
            "{fixed}"
        );
        for (format, path) in [
            ("pdf", "review.pdf"),
            ("png", "frames"),
            ("markdown", "review.md"),
        ] {
            api.reject(
                "export",
                json!({"format":format,"output_path":format!("../{path}")}),
                "root",
            )
            .await;
            let export = json!({"format":format,"output_path":path,"dpi":36});
            ro.reject("export", export.clone(), "read-only").await;
            assert!(!root.join(path).exists());
            api.run("export", export).await;
        }
        assert!(fs::read(root.join("review.pdf"))?.starts_with(b"%PDF-"));
        assert_eq!(
            image::image_dimensions(root.join("frames/slide-002.png"))?,
            (480, 270)
        );
        assert!(fs::read_to_string(root.join("review.md"))?.contains("Call the team"));

        let saved = fs::read(root.join("a.pptx"))?;
        api.reject(
            "export",
            json!({"format":"markdown","output_path":"a.pptx","overwrite":true}),
            "different output path",
        )
        .await;
        for (op, args) in [
            ("print", json!({})),
            ("sanitize", json!({"notes":true})),
            ("slide", json!({"action":"delete","slide_id":outlook})),
        ] {
            api.reject(op, args, "confirm").await;
        }
        ro.reject("index", json!({"path":"."}), "read-only").await;
        ro.reject(
            "slide",
            json!({"action":"delete","slide_id":outlook,"confirm":true}),
            "read-only",
        )
        .await;
        assert_eq!(
            ro.run("search", json!({"path":".","query":"renewals"}))
                .await["total"],
            0
        );
        assert!(!index::default_db_path().exists());
        assert_eq!(fs::read(root.join("a.pptx"))?, saved);
        api.run("sanitize", json!({"notes":true,"confirm":true}))
            .await;
        assert!(ro.run("get", json!({"slide_id":outlook})).await["slides"][0]["notes"].is_null());
        let deleted = api
            .run(
                "slide",
                json!({"action":"delete","slide_id":outlook,"confirm":true}),
            )
            .await;
        assert_eq!(deleted["slide_count"], 1);
    }
    Ok(())
}
