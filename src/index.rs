//! Local presentation index and paginated search contracts.
use crate::ops::{bad, Result};
use rusqlite::Connection;
use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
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

pub fn index_root(_db: &mut Connection, _root: &Path) -> Result<IndexStats> {
    Err(bad("pending Wave 3 implementation"))
}

pub fn search(
    _db: &Connection,
    _root: &Path,
    _query: &str,
    _offset: usize,
    _limit: usize,
) -> Result<SearchPage> {
    Err(bad("pending Wave 3 implementation"))
}

pub fn quick_open(
    _db: &Connection,
    _root: &Path,
    _query: &str,
    _limit: usize,
) -> Result<Vec<SearchHit>> {
    Err(bad("pending Wave 3 implementation"))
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
