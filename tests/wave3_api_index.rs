mod common;
use bitefoundry_pptx::{
    xml_util::{NS_PML, REL_COMMENTS_LEGACY},
    PptxDeck, WorkingParts,
};
use common::{Client, Transport};
use pptx_cli::{
    api,
    index::{self, SearchMatchKind::*},
    ops::PathScope,
    session::DeckSession,
    studio::{review_drawer, ActionId, DrawerKind, StudioApp, StudioHit},
};
use ratatui::{
    crossterm::event::{
        Event,
        KeyCode::{self, *},
        KeyEvent, KeyModifiers as Mods, MouseButton, MouseEvent, MouseEventKind,
    },
    layout::Rect,
};
use serde_json::{json, Value};
use std::{fs, path::Path};
use tempfile::tempdir;
const KR: &[u8] = include_bytes!("fixtures/deck_kr.pptx");

fn call(root: &Path, op: &str, args: Value) -> Value {
    api::execute(&PathScope::new(Some(root)).unwrap(), op, &args, 32000)
        .unwrap()
        .structured_content
        .unwrap()
}

fn legacy(path: &Path) -> anyhow::Result<()> {
    let deck = PptxDeck::blank()?;
    let mut w = WorkingParts::new(deck.package());
    w.ensure_rel(
        "ppt/slides/slide1.xml",
        REL_COMMENTS_LEGACY,
        "../comments/comment1.xml",
        false,
    )?;
    w.stage("ppt/comments/comment1.xml",format!(r#"<p:cmLst xmlns:p="{NS_PML}"><p:cm authorId="0" idx="1"><p:text>Original</p:text></p:cm></p:cmLst>"#));
    let (patch, _) = w.into_patch_and_replay(false)?;
    fs::write(path, deck.save_patched_to_bytes(&patch)?)?;
    Ok(())
}

#[test]
fn legacy_index_is_read_only_until_rebuilt() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let path = root.join("index.db");
    fs::write(root.join("매출.pptx"), KR)?;
    let mut db = index::open_index_rw(&path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
    }
    assert_eq!(index::index_root(&mut db, root)?.added, 1);
    db.execute_batch("ALTER TABLE sources DROP COLUMN slide_index")?;
    drop(db);
    let original = fs::read(&path)?;
    let ro = index::open_index_ro(&path)?.unwrap();
    let hit = &index::quick_open(&ro, root, "매출", 1)?[0];
    assert_eq!((hit.slide_id, hit.slide_index), (Some(256), None));
    drop(ro);
    assert_eq!(fs::read(&path)?, original);
    let mut db = index::open_index_rw(&path)?;
    assert_eq!(index::index_root(&mut db, root)?.added, 1);
    assert_eq!(index::index_root(&mut db, root)?.unchanged, 1);
    let ro = index::open_index_ro(&path)?.unwrap();
    assert_eq!(
        index::quick_open(&ro, root, "매출", 1)?[0].slide_index,
        Some(0)
    );
    Ok(())
}

#[test]
fn live_fts_and_incremental_refresh() -> anyhow::Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path();
    let path = root.join("index.db");
    assert!(index::open_index_ro(&path)?.is_none());
    assert!(!path.exists());
    fs::write(root.join("deck_kr.pptx"), KR)?;
    call(root, "new", json!({"path":"plan.pptx"}));
    call(
        root,
        "edit",
        json!({"path":"plan.pptx","edits":[
            {"op":"slide","action":"add"},
            {"op":"shape","action":"add","slide_id":257,"text":"English Plan"},
            {"op":"table","slide_id":257,"rows":[["Cell 매출"]]},
            {"op":"comment","slide_id":257,"action":"add","author":"A","text":"Review 계획"},
            {"op":"notes","slide_id":257,"action":"set","text":"Speaker 10%_"}
        ]}),
    );
    let deck = PptxDeck::open(root.join("plan.pptx"))?;
    let mut w = WorkingParts::new(deck.package());
    let part = &deck.slides()[1].part_path;
    let xml = w.read_utf8(part)?.replace(
        "<p:nvPr></p:nvPr>",
        "<p:nvPr><p:ph type=\"title\"/></p:nvPr>",
    );
    w.stage(part, xml);
    fs::write(
        root.join("plan.pptx"),
        deck.save_patched_to_bytes(&w.into_patch_and_replay(false)?.0)?,
    )?;
    let mut db = index::open_index_rw(&path)?;
    let stats = index::index_root(&mut db, root)?;
    assert_eq!((stats.added, stats.errors), (2, 0));
    assert_eq!(index::index_root(&mut db, root)?.unchanged, 2);
    for (query, kind) in [
        ("English", Title),
        ("매출", Body),
        ("Cell", Table),
        ("메모", Notes),
        ("review", Comment),
        ("%_", Notes),
        ("deck_kr", FileName),
    ] {
        let page = index::search(&db, root, query, 0, 20)?;
        assert!(
            page.hits.iter().any(|h| h.match_kind == kind),
            "{query}: {page:?}"
        );
    }
    let page = index::search(&db, root, "매출", 0, 1)?;
    assert_eq!((page.total, page.next_offset), (2, Some(1)));
    assert_eq!(
        index::search(&db, root, "매출", 1, 1)?.hits[0].match_kind,
        Table
    );
    assert_eq!(
        index::quick_open(&db, root, "dkr", 5)?[0].file_name,
        "deck_kr.pptx"
    );
    let quick = index::quick_open(&db, root, "plan", 5)?;
    assert_eq!(quick[0].match_kind, FileName);
    assert_eq!(quick[1].slide_index, Some(1));
    call(
        root,
        "slide",
        json!({"path":"plan.pptx","slide_id":257,"action":"reorder","index":0}),
    );
    assert_eq!(index::search(&db, root, "review", 0, 10)?.total, 0);
    assert_eq!(index::index_root(&mut db, root)?.updated, 1);
    let page = index::search(&db, root, "review", 0, 10)?;
    assert_eq!(
        (page.hits[0].slide_id, page.hits[0].slide_index),
        (Some(257), Some(0))
    );
    let other = tempdir()?;
    assert_eq!(index::search(&db, other.path(), "review", 0, 10)?.total, 0);
    fs::remove_file(root.join("deck_kr.pptx"))?;
    fs::write(root.join("bad.pptm"), b"broken")?;
    let stats = index::index_root(&mut db, root)?;
    assert_eq!((stats.removed, stats.errors), (1, 1));
    drop(db);
    let before = fs::read(&path)?;
    let ro = index::open_index_ro(&path)?.unwrap();
    assert_eq!(index::search(&ro, root, "English", 0, 10)?.total, 1);
    assert!(ro.execute("DELETE FROM files", []).is_err());
    drop(ro);
    assert_eq!(fs::read(&path)?, before);
    assert!(!root.join("index.db-shm").exists());
    assert!(!root.join("index.db-wal").exists());
    Ok(())
}

#[test]
fn index_rejects_redirected_files_and_prunes_links() -> anyhow::Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path();
    let original = root.join("original");
    let moved = root.join("moved");
    fs::create_dir(&original)?;
    fs::write(original.join("deck.pptm"), KR)?;
    let mut db = rusqlite::Connection::open_in_memory()?;
    assert_eq!(index::index_root(&mut db, root)?.added, 1);
    fs::rename(&original, &moved)?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&moved, &original)?;
    #[cfg(windows)]
    assert!(std::process::Command::new("cmd.exe")
        .current_dir(root)
        .args(["/D", "/C", "mklink", "/J", "original", "moved"])
        .output()?
        .status
        .success());
    assert!(index::quick_open(&db, root, "deck", 10)?.is_empty());
    assert_eq!(index::search(&db, root, "매출", 0, 10)?.total, 0);
    let stats = index::index_root(&mut db, root)?;
    assert_eq!((stats.added, stats.errors, stats.unchanged), (1, 0, 0));
    assert_eq!(index::search(&db, root, "매출", 0, 10)?.total, 1);
    Ok(())
}

#[test]
fn only_writers_quarantine_and_wal_readers_see_commits() -> anyhow::Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path();
    let path = root.join("index #%.db");
    fs::write(&path, b"corrupt index")?;
    assert!(index::open_index_ro(&path)
        .unwrap_err()
        .to_string()
        .contains("run pptx index . to rebuild"));
    assert_eq!(fs::read(&path)?, b"corrupt index");
    let mut writer = index::open_index_rw(&path)?;
    assert!(root.read_dir()?.any(|f| f
        .unwrap()
        .file_name()
        .to_string_lossy()
        .contains(".corrupt-")));
    writer.pragma_update(None, "journal_mode", "WAL")?;
    fs::write(root.join("deck.pptx"), KR)?;
    index::index_root(&mut writer, root)?;
    let wal = root.join("index #%.db-wal");
    let before = (fs::read(&path)?, fs::read(&wal)?);
    let ro = index::open_index_ro(&path)?.unwrap();
    assert_eq!(index::search(&ro, root, "매출", 0, 10)?.total, 1);
    drop(ro);
    assert_eq!((fs::read(&path)?, fs::read(&wal)?), before);
    Ok(())
}

fn key(app: &mut StudioApp, code: KeyCode, mods: Mods) {
    assert!(review_drawer::handle_event(app, &Event::Key(KeyEvent::new(code, mods))).is_some());
}

#[test]
fn review_and_audit_drawers() -> anyhow::Result<()> {
    let tmp = tempdir()?;
    let file = tmp.path().join("legacy.pptx");
    legacy(&file)?;
    let mut app = StudioApp::new(DeckSession::open(file)?, false, false);
    app.perform_action(ActionId::ToggleReviewDrawer);
    let area = Rect::new(0, 0, 150, 40);
    app.render_pixel_rgba(area, (8, 16)).unwrap();
    let first = |app: &StudioApp| {
        app.hits
            .find_rect(|h| *h == StudioHit::ModalItem(0))
            .unwrap()
    };
    let legacy_y = first(&app).y;
    key(&mut app, Enter, Mods::CONTROL);
    assert!(!app.dirty);
    assert_eq!(app.session.deck().comments(256)?[0].resolved, None);
    key(&mut app, Delete, Mods::NONE);
    assert_eq!(app.session.deck().comments(256)?.len(), 1);
    key(&mut app, Delete, Mods::CONTROL);
    assert!(app.session.deck().comments(256)?.is_empty());

    let mut app = StudioApp::blank(false, false)?;
    app.perform_action(ActionId::ToggleReviewDrawer);
    review_drawer::handle_event(&mut app, &Event::Paste("First".into()));
    key(&mut app, Enter, Mods::NONE);
    app.render_pixel_rgba(area, (8, 16)).unwrap();
    assert_eq!(
        first(&app).y,
        legacy_y,
        "thread controls share a single row"
    );
    assert_eq!(
        app.hits
            .entries()
            .iter()
            .filter(|(_, h)| matches!(h, StudioHit::ModalItem(i) if *i>0))
            .count(),
        4
    );
    review_drawer::handle_event(&mut app, &Event::Paste("Reply".into()));
    key(&mut app, Char('r'), Mods::CONTROL);
    key(&mut app, Enter, Mods::CONTROL);
    let c = &app.session.deck().comments(256)?[0];
    assert_eq!(c.replies[0].text, "Reply");
    assert_eq!(c.resolved, Some(true));
    key(&mut app, Delete, Mods::NONE);
    assert_eq!(app.session.deck().comments(256)?.len(), 1);
    key(&mut app, Delete, Mods::CONTROL);
    assert!(app.session.deck().comments(256)?.is_empty());

    fs::write(tmp.path().join("audit.pptx"), KR)?;
    let mut app = StudioApp::new(
        DeckSession::open(tmp.path().join("audit.pptx"))?,
        false,
        false,
    );
    app.select_slide(257);
    app.perform_action(ActionId::ToggleAuditDrawer);
    app.render_pixel_rgba(area, (8, 16)).unwrap();
    key(&mut app, Enter, Mods::NONE);
    assert_eq!(app.current_slide_id(), Some(256));
    assert_eq!(app.ui.selected_shape_id, Some(100001));
    app.select_slide(257);
    let target = first(&app);
    review_drawer::handle_event(
        &mut app,
        &Event::Mouse(MouseEvent {
            column: target.x,
            row: target.y,
            kind: MouseEventKind::Down(MouseButton::Left),
            modifiers: Mods::NONE,
        }),
    );
    assert!(app.manip.selected_ids.contains(&100001));
    assert_eq!(app.current_slide_id(), Some(256));
    Ok(())
}

async fn exercise(root: &Path, transport: Transport) -> anyhow::Result<()> {
    let api = Client::new(root, transport, false);
    let ro = Client::new(root, transport, true);
    let image = PptxDeck::from_bytes(KR.to_vec(), Default::default())?;
    let part = image
        .package()
        .entry_names()
        .iter()
        .find(|n| n.starts_with("ppt/media/"))
        .unwrap();
    fs::write(root.join("a.png"), image.package().read_part(part)?)?;
    api.run("new", json!({})).await;
    api.run("slide", json!({"action":"add"})).await;
    api.run(
        "shape",
        json!({"action":"add","slide_id":256,"text":"first"}),
    )
    .await;
    api.run(
        "text",
        json!({"action":"set","slide_id":256,"shape_id":2,"text":"수익 {{key}}"}),
    )
    .await;
    api.run("fill", json!({"values":[{"key":"key","value":"Forecast"}]}))
        .await;
    api.run("edit",json!({"edits":[
        {"op":"shape","action":"add","slide_id":256,"text":"two","xfrm":{"off_x":3500000,"off_y":2000000}},
        {"op":"shape","action":"add","slide_id":256,"text":"three","xfrm":{"off_x":8000000}},
        {"op":"align","action":"distribute-h","slide_id":256,"shape_ids":[2,3,4]}
    ]})).await;
    api.run(
        "align",
        json!({"slide_id":256,"action":"top","shape_ids":[2,3,4]}),
    )
    .await;
    let get = ro.run("get", json!({"slide_id":256})).await;
    assert_eq!(get["slides"][0]["shapes"][1]["xfrm"]["off_y"], 0);
    assert_eq!(get["slides"][0]["shapes"][1]["xfrm"]["off_x"], 4_000_000);
    api.run(
        "group",
        json!({"slide_id":256,"action":"group","shape_ids":[2,3]}),
    )
    .await;
    api.run(
        "group",
        json!({"slide_id":256,"action":"ungroup","shape_id":5}),
    )
    .await;
    api.run(
        "connector",
        json!({"slide_id":256,"start_id":2,"end_id":3,"start_site":1,"end_site":2}),
    )
    .await;
    api.run(
        "connector",
        json!({"slide_id":256,"shape_id":5,"start_id":3,"end_id":4,"start_site":2}),
    )
    .await;
    api.run("picture", json!({"slide_id":256,"picture_path":"a.png"}))
        .await;
    api.run(
        "picture",
        json!({"slide_id":256,"shape_id":6,"picture_path":"a.png"}),
    )
    .await;
    api.run(
        "table",
        json!({"slide_id":256,"rows":[["A","B"],["C","D"]]}),
    )
    .await;
    let mcp = matches!(transport, Transport::Stream | Transport::StdioMcp);
    for (action, own) in [
        ("insert-row", "index"),
        ("insert-col", "index"),
        ("delete-row", "index"),
        ("delete-col", "index"),
        ("merge", "row_span col_span"),
        ("unmerge", ""),
        ("set-cell", "text"),
    ] {
        let mut args = json!({"slide_id":256,"shape_id":7,"action":action,"index":1,"row":0,"col":0,"row_span":2,"col_span":2,"text":"Budget"});
        if mcp {
            // MCP rejects the fields an action ignores. The CLI and HTTP API accept them.
            args.as_object_mut().unwrap().retain(|k, _| {
                !["index", "row_span", "col_span", "text"].contains(&&**k)
                    || own.split(' ').any(|f| f == k)
            });
        }
        api.run("table", args).await;
    }
    api.run("chart",json!({"action":"upsert","slide_id":256,"kind":"line","series":[{"name":"A","values":[1,2],"categories":["a","b"]}]})).await;
    api.run(
        "notes",
        json!({"slide_id":257,"action":"set","text":"Quarterly outlook"}),
    )
    .await;
    api.run(
        "comment",
        json!({"slide_id":257,"action":"add","author":"A","text":"Check totals"}),
    )
    .await;
    let list = ro.run("list-comments", json!({})).await;
    let c = &list["comments"][0];
    assert_eq!(c["format"], "modern365");
    api.run(
        "comment",
        json!({"slide_id":257,"action":"reply","id":c["id"],"author":"B","text":"Done"}),
    )
    .await;
    api.run(
        "comment",
        json!({"slide_id":257,"action":"resolve","id":c["id"],"resolved":true}),
    )
    .await;
    let list = ro.run("list-comments", json!({"slide_id":257})).await;
    assert_eq!(list["comments"][0]["resolved"], true);
    assert_eq!(list["comments"][0]["replies"][0]["text"], "Done");
    legacy(&root.join("legacy.pptx"))?;
    api.run("comment",json!({"path":"legacy.pptx","slide_id":256,"action":"add","author":"A","text":"Legacy note"})).await;
    let old = ro.run("list-comments", json!({"path":"legacy.pptx"})).await;
    assert_eq!(old["comments"][1]["format"], "legacy");
    api.request(
        "comment",
        json!({"path":"legacy.pptx","action":"resolve","slide_id":256,"id":"0:1"}),
        false,
    )
    .await;
    api.run(
        "hyperlink",
        json!({"slide_id":256,"shape_id":2,"target_slide_id":257}),
    )
    .await;
    api.run(
        "hyperlink",
        json!({"slide_id":256,"shape_id":2,"url":"https://example.org/"}),
    )
    .await;
    api.run("hyperlink", json!({"slide_id":256,"shape_id":2}))
        .await;
    api.run(
        "section",
        json!({"action":"upsert","id":"s1","name":"Intro","slide_ids":[256]}),
    )
    .await;
    api.run(
        "transition",
        json!({"slide_id":256,"transition":{"kind":"fade"}}),
    )
    .await;
    api.run("transition", json!({"slide_id":256})).await;
    let layouts = ro.run("list-layouts", json!({})).await;
    assert!(layouts["layouts"][0]["placeholders"].is_array());
    let theme = ro.run("list-themes", json!({})).await;
    let master = &theme["themes"][0];
    assert!(master["colors"].is_object() && master["fonts"].is_object());
    let xml = PptxDeck::open(root.join("a.pptx"))?
        .package()
        .read_part_xml_utf8(master["theme_part"].as_str().unwrap())?;
    api.run(
        "theme",
        json!({"master_part":master["master_part"],"theme_xml":xml}),
    )
    .await;
    api.run("replace", json!({"find":"Forecast","replace":"Revenue"}))
        .await;
    let found = ro.run("find", json!({"query":"revenue"})).await;
    assert_eq!(found["hits"][0]["start_byte"], 7);
    assert_eq!(found["hits"][0]["end_byte"], 14);
    assert_eq!(
        ro.run("find", json!({"query":"revenue","case_sensitive":true}))
            .await["total"],
        0
    );
    assert_eq!(
        ro.run("find", json!({"query":"Budget"})).await["hits"][0]["source_kind"],
        "table"
    );
    assert_eq!(ro.run("info", json!({})).await["slide_count"], 2);
    assert_eq!(
        ro.run("outline", json!({})).await["slides"][1]["slide_id"],
        257
    );
    assert_eq!(
        ro.run("audit", json!({})).await["checks_run"]
            .as_array()
            .unwrap()
            .len(),
        7
    );
    assert_eq!(
        ro.run("list-charts", json!({})).await["charts"][0]["series"][0]["name"],
        "A"
    );
    assert!(ro.run("list-media", json!({})).await["media"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["slide_ids"] == json!([256]) && m["width"].is_number()));
    assert_eq!(
        ro.run("list-sections", json!({})).await["sections"][0]["name"],
        "Intro"
    );
    let preview = ro.run("slide-preview", json!({"slide_id":256})).await;
    assert!(preview["shapes"][0]["bounds"].is_object());
    assert!(!preview.to_string().contains("base64"));
    api.run("index", json!({"path":"."})).await;
    assert_eq!(
        ro.run("search", json!({"path":".","query":"outlook","limit":1}))
            .await["hits"][0]["slide_id"],
        257
    );
    for op in ["print", "export", "index", "sanitize"] {
        let reason = match op {
            "print" | "export" if mcp => "unknown op",
            _ if mcp => "must be the only item",
            _ => "non-internal",
        };
        let edits = json!([{"op":op},{"op":"slide","action":"add"}]);
        api.reject("edit", json!({"edits":edits}), reason).await;
    }
    for name in ["print", "sanitize"] {
        api.reject(name, json!({"confirm":false}), "confirm").await;
    }
    api.reject(
        "edit",
        json!({"edits":[{"op":"slide","action":"delete","slide_id":256}]}),
        "confirm",
    )
    .await;
    api.reject(
        "export",
        json!({"format":"pdf","output_path":"../out.pdf"}),
        "root",
    )
    .await;
    api.reject(
        "picture",
        json!({"slide_id":256,"picture_path":"../outside.png"}),
        "root",
    )
    .await;
    api.reject(
        "import-markdown",
        json!({"markdown_path":"../outside.md"}),
        "root",
    )
    .await;
    api.reject("index", json!({"path":".."}), "root").await;
    for tool in api::TOOLS.iter().filter(|t| !t.is_read_only()) {
        ro.reject(
            tool.name.strip_prefix("pptx_").unwrap(),
            json!({}),
            "read-only",
        )
        .await;
    }
    api.run(
        "sanitize",
        json!({"confirm":true,"notes":true,"comments":true}),
    )
    .await;
    assert_eq!(
        ro.run("list-comments", json!({})).await["comments"],
        json!([])
    );
    assert_eq!(ro.run("find", json!({"query":"outlook"})).await["total"], 0);
    Ok(())
}

// Isolate the data directory for HTTP handlers and the Studio process too.
#[tokio::test]
async fn four_transports_and_quick_open() -> anyhow::Result<()> {
    if !common::isolated_index("four_transports_and_quick_open")? {
        return Ok(());
    }
    let root = tempdir()?;
    let path = index::default_db_path();
    let transports = [
        Transport::Http,
        Transport::Stream,
        Transport::Cli,
        Transport::StdioMcp,
    ];
    for transport in transports {
        let client = Client::new(root.path(), transport, true);
        assert_eq!(
            client
                .run("search", json!({"path":".","query":"revenue"}))
                .await["total"],
            0
        );
        assert!(!path.exists());
    }
    fs::write(root.path().join("deck_kr.pptx"), KR)?;
    call(root.path(), "new", json!({"path":"blank.pptx"}));
    call(root.path(), "index", json!({"path":"."}));
    let mut app = StudioApp::new(
        DeckSession::open(root.path().join("blank.pptx"))?,
        false,
        false,
    );
    key(&mut app, Char('o'), Mods::CONTROL);
    assert_eq!(app.right_drawer.as_ref().unwrap().kind, DrawerKind::Files);
    key(&mut app, Down, Mods::NONE);
    key(&mut app, Up, Mods::NONE);
    review_drawer::handle_event(&mut app, &Event::Paste("다음".into()));
    assert!(app.draft.is_empty());
    assert!(app
        .right_drawer
        .as_ref()
        .unwrap()
        .file_hits
        .iter()
        .any(|s| s.contains("[Slide 2 · Body]")));
    app.render_pixel_rgba(Rect::new(0, 0, 150, 40), (8, 16))
        .unwrap();
    key(&mut app, Enter, Mods::NONE);
    assert_eq!(app.current_slide_id(), Some(257));
    for transport in transports {
        let dir = tempdir()?;
        exercise(dir.path(), transport).await?;
    }
    Ok(())
}
