//! Local presentation index and paginated search contracts.
use crate::{
    audit::plain,
    ops::{bad, OpsError, PathScope, Result},
};
use bitefoundry_pptx::{CommentEntry, GraphicFrameKind, PptxDeck, ShapeKind, ShapeNode};
use bitefoundry_runtime::FileStamp;
use bitefoundry_sqlite::{
    build_contextual_snippet, build_fts5_query, ensure_fts5_table, escape_like,
    is_corruption_error, quarantine_corrupt_db, should_use_like_fallback, FtsTokenizer,
};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::Serialize;
use std::{
    fs,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

impl From<rusqlite::Error> for OpsError {
    fn from(e: rusqlite::Error) -> Self {
        if matches!(
            e.sqlite_error_code(),
            Some(rusqlite::ErrorCode::NotADatabase | rusqlite::ErrorCode::DatabaseCorrupt)
        ) {
            return bad(format!("{e}; run pptx index . to rebuild"));
        }
        bad(e)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchMatchKind {
    FileName,
    Title,
    Body,
    Table,
    Notes,
    Comment,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct IndexStats {
    pub added: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub removed: usize,
    pub errors: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct SearchHit {
    pub path: PathBuf,
    pub file_name: String,
    pub slide_id: Option<u32>,
    pub slide_index: Option<usize>,
    pub match_kind: SearchMatchKind,
    pub snippet: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SearchPage {
    pub hits: Vec<SearchHit>,
    pub total: usize,
    pub next_offset: Option<usize>,
}

pub fn default_db_path() -> PathBuf {
    std::env::var_os("PPTX_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| dirs::data_local_dir().unwrap_or_default().join("pptx-cli"))
        .join("index.db")
}

fn has_slide_index(db: &Connection) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('sources') WHERE name='slide_index')",
        [],
        |row| row.get(0),
    )
}

fn init(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS files(
        id INTEGER PRIMARY KEY, path TEXT UNIQUE NOT NULL, file_name TEXT NOT NULL,
        modified_ms INTEGER NOT NULL, len INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS sources(
        id INTEGER PRIMARY KEY,file_id INTEGER NOT NULL,slide_id INTEGER,slide_index INTEGER,kind TEXT NOT NULL);
        CREATE INDEX IF NOT EXISTS by_file ON sources(file_id);",
    )?;
    ensure_fts5_table(db, "deck_fts", &["content"], None, None)?;
    db.execute_batch(
        "CREATE TRIGGER IF NOT EXISTS remove_source AFTER DELETE ON sources
        BEGIN DELETE FROM deck_fts WHERE rowid=old.id; END;
        CREATE TRIGGER IF NOT EXISTS remove_file AFTER DELETE ON files
        BEGIN DELETE FROM sources WHERE file_id=old.id; END;",
    )
}

pub fn open_index_rw(path: &Path) -> Result<Connection> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let open = || -> anyhow::Result<_> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            if let Err(e) = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)
            {
                if e.kind() != std::io::ErrorKind::AlreadyExists {
                    return Err(e.into());
                }
            }
        }
        let db = Connection::open(path)?;
        init(&db)?;
        Ok(db)
    };
    match open() {
        Err(e) if is_corruption_error(&e) => {
            quarantine_corrupt_db(path)?;
            open().map_err(bad)
        }
        result => result.map_err(bad),
    }
}

pub fn open_index_ro(path: &Path) -> Result<Option<Connection>> {
    if !path.try_exists()? {
        return Ok(None);
    }
    let path = std::path::absolute(path)?;
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY;
    // An immutable reader ignores WAL commits. Use SQLite's normal read lock
    // for active journals, but never let a reader create missing WAL sidecars.
    let exists = |suffix: &str| {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        Path::new(&name).try_exists()
    };
    let wal = exists("-wal")?;
    let shm = exists("-shm")?;
    if wal != shm {
        return Err(bad("incomplete index WAL sidecars"));
    }
    let db = if wal || exists("-journal")? {
        Connection::open_with_flags(path, flags)?
    } else {
        let mut uri = String::from("file:");
        for byte in path.as_os_str().as_encoded_bytes() {
            use std::fmt::Write;
            write!(uri, "%{byte:02X}").unwrap();
        }
        uri.push_str("?immutable=1");
        Connection::open_with_flags(uri, flags | OpenFlags::SQLITE_OPEN_URI)?
    };
    db.query_row("SELECT 1 FROM deck_fts LIMIT 1", [], |_| Ok(()))
        .optional()?;
    Ok(Some(db))
}

pub(crate) struct Source {
    pub kind: SearchMatchKind,
    pub shape_id: Option<u32>,
    pub text: String,
}

pub(crate) fn sources(deck: &PptxDeck, slide: u32) -> Result<Vec<Source>> {
    use SearchMatchKind::*;
    fn shapes(nodes: Vec<ShapeNode>, out: &mut Vec<Source>) {
        for node in nodes {
            let shape_id = Some(node.id);
            match node.kind {
                ShapeKind::Group { children, .. } => shapes(children, out),
                ShapeKind::Shape {
                    text: Some(text), ..
                } => {
                    let title = node
                        .placeholder
                        .is_some_and(|p| matches!(p.kind.as_str(), "title" | "ctrTitle"));
                    out.push(Source {
                        kind: if title { Title } else { Body },
                        shape_id,
                        text: plain(&text),
                    });
                }
                ShapeKind::GraphicFrame(GraphicFrameKind::Table(table)) => {
                    for row in table.rows {
                        for cell in row.cells {
                            out.push(Source {
                                kind: Table,
                                shape_id,
                                text: plain(&cell.text),
                            });
                        }
                    }
                }
                _ => {}
            }
        }
    }
    fn comments(entries: Vec<CommentEntry>, out: &mut Vec<Source>) {
        for c in entries {
            out.push(Source {
                kind: Comment,
                shape_id: None,
                text: c.text,
            });
            comments(c.replies, out);
        }
    }
    let mut out = vec![];
    shapes(deck.shapes(slide)?, &mut out);
    if let Some(n) = deck.notes(slide)? {
        out.push(Source {
            kind: Notes,
            shape_id: None,
            text: plain(&n.body),
        })
    }
    comments(deck.comments(slide)?, &mut out);
    out.retain(|s| !s.text.trim().is_empty());
    Ok(out)
}

type Stamp = (i64, i64);
fn stamp(path: &Path) -> Option<Stamp> {
    let file = FileStamp::capture(path)?;
    Some((
        file.modified?
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64,
        file.len as i64,
    ))
}

fn authorized(scope: &PathScope, raw: &str) -> Option<PathBuf> {
    let path = scope.resolve(raw).ok()?;
    (path == Path::new(raw) && path.is_file()).then_some(path)
}

fn refresh(
    db: &mut Connection,
    scope: &PathScope,
    raw: &str,
    stats: &mut IndexStats,
) -> Result<()> {
    let path = authorized(scope, raw).ok_or_else(|| bad("inaccessible deck"))?;
    let name = path.file_name().unwrap().to_string_lossy();
    let current = stamp(&path).ok_or_else(|| bad("missing file stamp"))?;
    let prior: Option<Stamp> = db
        .query_row(
            "SELECT modified_ms,len FROM files WHERE path=?",
            [raw],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if Some(current) == prior {
        stats.unchanged += 1;
        return Ok(());
    }
    let deck = PptxDeck::open(&path)?;
    let tx = db.transaction()?;
    tx.execute("DELETE FROM files WHERE path=?", [raw])?;
    tx.execute(
        "INSERT INTO files(path,file_name,modified_ms,len) VALUES(?,?,?,?)",
        params![raw, name, current.0, current.1],
    )?;
    let file = tx.last_insert_rowid();
    {
        let mut row =
            tx.prepare("INSERT INTO sources(file_id,slide_id,slide_index,kind) VALUES(?,?,?,?)")?;
        let mut fts = tx.prepare("INSERT INTO deck_fts(rowid,content) VALUES(?,?)")?;
        let mut add = |slide: Option<u32>,
                       index: Option<usize>,
                       kind: SearchMatchKind,
                       text: &str|
         -> Result<()> {
            row.execute(params![file, slide, index.map(|v| v as i64), kind.label()])?;
            fts.execute(params![tx.last_insert_rowid(), text])?;
            Ok(())
        };
        add(None, None, SearchMatchKind::FileName, &name)?;
        for slide in deck.slides() {
            for source in sources(&deck, slide.slide_id)? {
                add(
                    Some(slide.slide_id),
                    Some(slide.index),
                    source.kind,
                    &source.text,
                )?;
            }
        }
    }
    if authorized(scope, raw).as_deref() != Some(&path) || stamp(&path) != Some(current) {
        return Err(bad("deck changed during indexing"));
    }
    tx.commit()?;
    if prior.is_some() {
        stats.updated += 1
    } else {
        stats.added += 1
    }
    Ok(())
}

impl SearchMatchKind {
    fn label(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::Body => "body",
            Self::Table => "table",
            Self::Notes => "notes",
            Self::Comment => "comment",
            Self::FileName => "file_name",
        }
    }
}

pub fn index_root(db: &mut Connection, root: &Path) -> Result<IndexStats> {
    let root = root.canonicalize()?;
    let scope = PathScope::new(Some(&root))?;
    let tx = db.transaction()?;
    if !has_slide_index(&tx)? {
        tx.execute_batch("DROP TABLE IF EXISTS sources; DROP TABLE IF EXISTS files; DROP TABLE IF EXISTS deck_fts;")?;
    }
    init(&tx)?;
    tx.commit()?;
    let mut stats = IndexStats::default();
    let mut walk = ignore::WalkBuilder::new(&root);
    walk.follow_links(false);
    #[cfg(windows)]
    walk.filter_entry(|e| {
        use std::os::windows::fs::MetadataExt;
        e.metadata()
            .is_ok_and(|m| m.file_attributes() & 0x0400 == 0)
    });
    for entry in walk.build() {
        let Ok(entry) = entry else {
            stats.errors += 1;
            continue;
        };
        let path = entry.path();
        if !entry.file_type().is_some_and(|t| t.is_file())
            || !path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("pptx") || e.eq_ignore_ascii_case("pptm"))
            || entry.file_name().as_encoded_bytes().starts_with(b"~$")
        {
            continue;
        }
        if !path
            .to_str()
            .is_some_and(|raw| refresh(db, &scope, raw, &mut stats).is_ok())
        {
            stats.errors += 1
        }
    }
    let tx = db.transaction()?;
    let paths = tx
        .prepare("SELECT path FROM files")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for raw in paths {
        if Path::new(&raw).starts_with(&root)
            && scope.resolve(&raw).is_ok_and(|p| p == Path::new(&raw))
            && fs::symlink_metadata(&raw).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            stats.removed += tx.execute("DELETE FROM files WHERE path=?", [raw])?;
        }
    }
    tx.commit()?;
    Ok(stats)
}

pub fn search(
    db: &Connection,
    root: &Path,
    query: &str,
    offset: usize,
    limit: usize,
) -> Result<SearchPage> {
    search_page(db, root, query, offset, limit, false)
}

fn search_page(
    db: &Connection,
    root: &Path,
    query: &str,
    offset: usize,
    limit: usize,
    slides_only: bool,
) -> Result<SearchPage> {
    let mut page = SearchPage::default();
    let raw = query.replace('\0', "");
    let query = raw.trim();
    let Some(fts) = build_fts5_query(query) else {
        return Ok(page);
    };
    let scope = PathScope::new(Some(root))?;
    let trigram: bool = db.query_row(
        "SELECT instr(lower(sql),'trigram')>0 FROM sqlite_master WHERE name='deck_fts'",
        [],
        |r| r.get(0),
    )?;
    let terms: Vec<_> = query.split_whitespace().map(str::to_lowercase).collect();
    let (predicate, arg) = if !trigram || should_use_like_fallback(query, FtsTokenizer::Trigram) {
        let term = terms.iter().max_by_key(|s| s.len()).unwrap();
        (
            "content LIKE ? ESCAPE '\\'",
            format!("%{}%", escape_like(term)),
        )
    } else {
        ("deck_fts MATCH ?", fts)
    };
    let index = if has_slide_index(db)? {
        "s.slide_index"
    } else {
        "NULL"
    };
    let filter = if slides_only {
        "AND s.slide_id IS NOT NULL"
    } else {
        ""
    };
    let mut stmt = db.prepare(&format!(
        "SELECT f.path,f.modified_ms,f.len,f.file_name,s.slide_id,s.kind,content,{index}
        FROM deck_fts JOIN sources s ON s.id=deck_fts.rowid JOIN files f ON f.id=s.file_id
        WHERE {predicate} {filter} ORDER BY f.path,s.id"
    ))?;
    let mut rows = stmt.query([arg])?;
    while let Some(row) = rows.next()? {
        let Some(path) = authorized(&scope, &row.get::<_, String>(0)?) else {
            continue;
        };
        if stamp(&path) != Some((row.get(1)?, row.get(2)?)) {
            continue;
        }
        let text: String = row.get(6)?;
        let folded = text.to_lowercase();
        if !terms.iter().all(|t| folded.contains(t)) {
            continue;
        }
        let slide_id: Option<u32> = row.get(4)?;
        if page.total >= offset && page.hits.len() < limit {
            let kind: String = row.get(5)?;
            let match_kind =
                serde_json::from_value(serde_json::Value::String(kind)).map_err(bad)?;
            page.hits.push(SearchHit {
                path,
                file_name: row.get(3)?,
                slide_id,
                slide_index: row.get::<_, Option<u32>>(7)?.map(|v| v as usize),
                match_kind,
                snippet: build_contextual_snippet(&text, query, 160),
            });
        }
        page.total += 1;
        if slides_only && page.hits.len() == limit {
            break;
        }
    }
    let next = offset.saturating_add(page.hits.len());
    page.next_offset = (limit > 0 && next < page.total).then_some(next);
    Ok(page)
}

pub fn quick_open(
    db: &Connection,
    root: &Path,
    query: &str,
    limit: usize,
) -> Result<Vec<SearchHit>> {
    let scope = PathScope::new(Some(root))?;
    let mut stmt = db.prepare("SELECT path,file_name,modified_ms,len FROM files ORDER BY path")?;
    let mut rows = stmt.query([])?;
    let mut files = vec![];
    let mut matcher = frizbee::Matcher::new(query.trim(), &Default::default());
    while let Some(row) = rows.next()? {
        let file_name: String = row.get(1)?;
        let Some(m) = matcher.match_one(&file_name, 0) else {
            continue;
        };
        let raw: String = row.get(0)?;
        files.push((m.score, raw, file_name, (row.get(2)?, row.get(3)?)));
    }
    // Stable, so equal scores keep path order. Only files that may be shown touch the disk.
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    let mut hits = vec![];
    for (_, raw, file_name, indexed) in files {
        if hits.len() == limit {
            break;
        }
        let Some(path) = authorized(&scope, &raw) else {
            continue;
        };
        if stamp(&path) == Some(indexed) {
            hits.push(SearchHit {
                path,
                file_name,
                slide_id: None,
                slide_index: None,
                match_kind: SearchMatchKind::FileName,
                snippet: String::new(),
            });
        }
    }
    if limit > 0 {
        let content = search_page(
            db,
            root,
            query,
            0,
            limit.saturating_sub(hits.len()).max(1),
            true,
        )?;
        if !content.hits.is_empty() && hits.len() == limit {
            hits.pop();
        }
        hits.extend(content.hits);
    }
    Ok(hits)
}

#[test]
fn fixture_name_is_searchable_with_bundled_fts_and_fuzzy_matching() -> anyhow::Result<()> {
    let db = Connection::open_in_memory()?;
    db.execute("CREATE VIRTUAL TABLE decks USING fts5(name)", [])?;
    let mut matcher = frizbee::Matcher::new("dkr", &Default::default());
    for entry in ignore::Walk::new("tests/fixtures") {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy();
        if matcher.match_one(&name, 0).is_some() {
            db.execute("INSERT INTO decks VALUES (?)", [name.as_ref()])?;
        }
    }
    let query = bitefoundry_sqlite::build_fts5_query("deck").unwrap();
    let found: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM decks WHERE decks MATCH ? AND name='deck_kr.pptx')",
        [query],
        |r| r.get(0),
    )?;
    assert!(found);
    Ok(())
}

#[cfg(test)]
mod quick_open_tests {
    use super::*;

    #[test]
    fn quick_open_skips_an_unauthorized_best_match() -> anyhow::Result<()> {
        let (inside, outside) = (tempfile::tempdir()?, tempfile::tempdir()?);
        let root = inside.path().canonicalize()?;
        let db = Connection::open_in_memory()?;
        init(&db)?;
        for path in [outside.path().join("plan.pptx"), root.join("p_l_a_n.pptx")] {
            fs::write(&path, b"x")?;
            let path = path.canonicalize()?;
            let (modified, len) = stamp(&path).unwrap();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            db.execute(
                "INSERT INTO files(path,file_name,modified_ms,len) VALUES (?,?,?,?)",
                rusqlite::params![path.to_string_lossy(), name, modified, len],
            )?;
        }
        let mut matcher = frizbee::Matcher::new("plan", &Default::default());
        let mut score = |name| matcher.match_one(name, 0).unwrap().score;
        assert!(score("plan.pptx") > score("p_l_a_n.pptx"));
        let hits = quick_open(&db, &root, "plan", 1)?;
        let names: Vec<_> = hits.iter().map(|h| h.file_name.as_str()).collect();
        assert_eq!(names, ["p_l_a_n.pptx"]);
        Ok(())
    }
}
