use crate::session::{DeckSession, SaveOptions};
use bitefoundry_pptx::{
    xml_util, ChartKind, ChartSeriesData, ChartSummary, CoreProperties, CustomShowSpec, PptxDeck,
    PptxEdit, PptxError,
};
use bitefoundry_runtime::{
    path_scope::{self, ScopeError},
    write_atomic_no_follow,
};
use bitefoundry_xlsx::{CellCoord, CellValue, EditValue, SheetEdit, XlsxEdit, XlsxWorkbook};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fmt, fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

#[derive(Debug)]
pub enum OpsError {
    BadRequest(String),
    Forbidden(String),
    NotFound(String),
    Conflict(String),
}

pub type Result<T> = std::result::Result<T, OpsError>;
impl fmt::Display for OpsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadRequest(m) | Self::Forbidden(m) | Self::NotFound(m) | Self::Conflict(m) => {
                f.write_str(m)
            }
        }
    }
}

impl std::error::Error for OpsError {}
impl From<io::Error> for OpsError {
    fn from(e: io::Error) -> Self {
        match e.kind() {
            io::ErrorKind::NotFound => Self::NotFound("file or parent directory not found".into()),
            io::ErrorKind::PermissionDenied => Self::Forbidden("access denied".into()),
            io::ErrorKind::AlreadyExists => Self::Conflict("output already exists".into()),
            _ => bad(e.kind()),
        }
    }
}

impl From<PptxError> for OpsError {
    fn from(e: PptxError) -> Self {
        match e {
            PptxError::NotFound(_) => Self::NotFound(e.to_string()),
            PptxError::Protected => Self::Forbidden(e.to_string()),
            _ => bad(e),
        }
    }
}
pub(crate) fn bad(e: impl ToString) -> OpsError {
    OpsError::BadRequest(e.to_string())
}

/// `--root` containment. Outside paths, `..` and inaccessible or dangling links share one error.
#[derive(Clone, Default)]
pub struct PathScope {
    inner: path_scope::PathScope,
}

impl PathScope {
    pub fn new(root: Option<&Path>) -> Result<Self> {
        let Some(root) = root else {
            return Ok(Self::default());
        };
        let inner = path_scope::PathScope::new(root, true).map_err(|e| match e {
            ScopeError::NotADirectory(_) => bad("--root must be a directory"),
            ScopeError::Io { source, .. } => source.into(),
            e => bad(e),
        })?;
        Ok(Self { inner })
    }

    pub fn resolve(&self, raw: &str) -> Result<PathBuf> {
        if raw.is_empty() {
            return Err(bad("empty path"));
        }
        (self.inner.resolve(Path::new(raw), true))
            .map_err(|_| OpsError::Forbidden("path outside --root or inaccessible link".into()))
    }
}

/// Write `bytes` as a new file, replacing an existing one only with `overwrite`.
fn write_new(dst: &Path, bytes: &[u8], overwrite: bool) -> Result<()> {
    if overwrite {
        return Ok(write_atomic_no_follow(dst, bytes)?);
    }
    let dir = dst.parent().filter(|p| !p.as_os_str().is_empty());
    let mut temp = tempfile::NamedTempFile::new_in(dir.unwrap_or(Path::new(".")))?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist_noclobber(dst).map_err(|e| e.error)?;
    Ok(())
}

/// Save to `output` under the scope, or over the opened file.
fn save(mut session: DeckSession, scope: &PathScope, output: Option<&str>) -> Result<Value> {
    let dst = match output {
        Some(raw) => scope.resolve(raw)?,
        None => session.path().ok_or_else(|| bad("no source"))?.to_owned(),
    };
    session.save_as(&dst, SaveOptions::default())?;
    Ok(json!({"saved":true,"output_path":dst}))
}

/// Insert slides of `source` (all when `slide_ids` is empty) at `index` or at
/// the end, then save to `output` or in place.
pub fn merge(
    scope: &PathScope,
    path: &str,
    source: &str,
    slide_ids: &[u32],
    index: Option<usize>,
    output: Option<&str>,
    overwrite: bool,
) -> Result<Value> {
    let target = DeckSession::open(scope.resolve(path)?)?;
    let source = DeckSession::open(scope.resolve(source)?)?;
    let (patch, replay) =
        target
            .deck()
            .merge_from(source.deck(), slide_ids, index, &Default::default())?;
    let bytes = target.deck().save_patched_to_bytes(&patch)?;
    let slide_count = PptxDeck::from_bytes(bytes.clone(), Default::default())?
        .slides()
        .len();
    let dst = match output {
        Some(raw) => scope.resolve(raw)?,
        None => target.path().ok_or_else(|| bad("no source"))?.to_owned(),
    };
    if output.is_some() {
        write_new(&dst, &bytes, overwrite)?;
    } else if target.has_external_change()? {
        return Err(OpsError::Conflict("source changed on disk".into()));
    } else {
        write_atomic_no_follow(&dst, &bytes)?;
    }
    let added: Vec<u32> = replay
        .notes
        .iter()
        .filter_map(|n| n.strip_prefix("slide ")?.parse().ok())
        .collect();
    Ok(json!({"output_path":dst,"slide_count":slide_count,"added_slide_ids":added}))
}

/// One deck per group of slide IDs, or per `every` slides, as `dir`/part-001.pptx and on.
pub fn split(
    scope: &PathScope,
    path: &str,
    groups: Vec<Vec<u32>>,
    every: Option<usize>,
    dir: &str,
    overwrite: bool,
) -> Result<Value> {
    let session = DeckSession::open(scope.resolve(path)?)?;
    let deck = session.deck();
    let groups = match every {
        Some(0) => return Err(bad("--every must be at least 1")),
        Some(n) => deck
            .slides()
            .chunks(n)
            .map(|c| c.iter().map(|s| s.slide_id).collect())
            .collect(),
        None => groups,
    };
    if groups.is_empty() || groups.iter().any(Vec::is_empty) {
        return Err(bad("choose non-empty --groups or --every"));
    }
    let dir = scope.resolve(dir)?;
    let files: Vec<PathBuf> = (1..=groups.len())
        .map(|i| dir.join(format!("part-{i:03}.pptx")))
        .collect();
    // Refuse before writing anything so a conflict leaves no partial set.
    if !overwrite && files.iter().any(|f| f.exists()) {
        return Err(OpsError::Conflict("output already exists".into()));
    }
    let parts = deck.split_slides(&groups)?;
    fs::create_dir_all(&dir)?;
    for (bytes, file) in parts.iter().zip(&files) {
        write_new(file, bytes, overwrite)?;
    }
    Ok(json!({"files":files}))
}

/// Changes from `path` to `other`: a summary, or every change with `detail`.
pub fn diff(scope: &PathScope, path: &str, other: &str, detail: bool) -> Result<Value> {
    let base = DeckSession::open(scope.resolve(path)?)?;
    let target = DeckSession::open(scope.resolve(other)?)?;
    Ok(if detail {
        json!(base.deck().compare_against(target.deck())?)
    } else {
        json!(base.deck().diff_against(target.deck())?)
    })
}

/// The XML of a part, or of the elements `xpath` selects in it, as far as it fits `max` characters
/// of JSON. `next_offset` resumes it.
pub fn raw(scope: &PathScope, path: &str, a: &Value, max: usize) -> Result<Value> {
    let session = DeckSession::open(scope.resolve(path)?)?;
    let number = |key: &str| a[key].as_u64().map(|n| n as usize);
    let (offset, part) = (
        number("offset"),
        a["part_path"].as_str().unwrap_or_default(),
    );
    if number("limit") == Some(0) {
        return Err(bad("limit must be at least 1"));
    }
    let raw = (session.deck()).raw_xml(part, a["xpath"].as_str(), offset, number("limit"))?;
    let chars: Vec<char> = raw.xml.chars().collect();
    let page = |n: usize| {
        let next = match n < chars.len() {
            true => Some(offset.unwrap_or(0) + n),
            false => raw.next_offset,
        };
        json!({"xml":chars[..n].iter().collect::<String>(),"matches":raw.matches,
            "total_chars":raw.total_chars,"next_offset":next})
    };
    let (mut lo, mut hi) = (0, chars.len().min(max));
    while lo < hi {
        let n = (lo + hi).div_ceil(2);
        if page(n).to_string().chars().count() <= max {
            lo = n
        } else {
            hi = n - 1
        }
    }
    if lo == 0 && !chars.is_empty() {
        return Err(bad("raise --max-output-chars for this response"));
    }
    Ok(page(lo))
}

/// What is wrong with the file, read without opening it as a deck, so a broken one reports too.
pub fn validate(scope: &PathScope, path: &str) -> Result<Value> {
    let bytes = fs::read(scope.resolve(path)?)?;
    Ok(json!(bitefoundry_pptx::validate(&bytes)))
}

/// Read document properties, or set the fields `patch` holds and keep the rest.
pub fn core_properties(
    scope: &PathScope,
    path: &str,
    patch: CoreProperties,
    output: Option<&str>,
) -> Result<Value> {
    let mut session = DeckSession::open(scope.resolve(path)?)?;
    if patch != CoreProperties::default() {
        session.apply_edits(&[PptxEdit::SetCoreProperties(patch)], &Default::default())?;
    }
    let p = session.deck().core_properties()?.unwrap_or_default();
    let mut out = json!({"title":p.title,"subject":p.subject,"creator":p.creator,"keywords":p.keywords,
        "description":p.description,"category":p.category,"last_modified_by":p.last_modified_by,
        "revision":p.revision,"created":p.created,"modified":p.modified,"content_status":p.content_status});
    if session.can_undo() {
        out["saved"] = save(session, scope, output)?["output_path"].take();
    }
    Ok(out)
}

/// List custom shows, or upsert or delete one and save.
pub fn custom_show(
    scope: &PathScope,
    path: &str,
    action: &str,
    id: Option<u32>,
    name: Option<String>,
    slide_ids: Vec<u32>,
    output: Option<&str>,
) -> Result<Value> {
    let mut session = DeckSession::open(scope.resolve(path)?)?;
    let deck = session.deck();
    let edit = match action {
        "list" => return Ok(json!({"custom_shows":deck.custom_shows_full()?})),
        "upsert" => PptxEdit::UpsertCustomShow(CustomShowSpec {
            id: id.unwrap_or_else(|| {
                deck.custom_shows()
                    .iter()
                    .map(|s| s.id + 1)
                    .max()
                    .unwrap_or(0)
            }),
            name: name.ok_or_else(|| bad("missing --name"))?,
            slide_ids,
        }),
        "delete" => PptxEdit::DeleteCustomShow {
            id: id.ok_or_else(|| bad("missing --id"))?,
        },
        _ => return Err(bad("action must be list, upsert or delete")),
    };
    session.apply_edits(&[edit], &Default::default())?;
    let shows = session.deck().custom_shows_full()?;
    let mut out = save(session, scope, output)?;
    out["custom_shows"] = json!(shows);
    Ok(out)
}

/// The family the chart engine writes each series as: the chart's, or that of
/// a later plot holding it.
fn series_kinds(kind: ChartKind, chart: Option<&ChartSummary>, n: usize) -> Vec<ChartKind> {
    let mut kinds = vec![kind; n];
    for plot in chart.iter().flat_map(|c| c.plots.iter().skip(1)) {
        for &i in &plot.series {
            if let Some(k) = kinds.get_mut(i) {
                *k = plot.kind
            }
        }
    }
    kinds
}

// Match the chart engine's reference layout: per series, its category columns
// (outer levels first) or X column, its value column and, with bubble sizes, a
// size column. Series with the same categories and X values share the leading
// columns.
fn chart_cells(series: &[ChartSeriesData], kinds: &[ChartKind]) -> BTreeMap<CellCoord, EditValue> {
    let shared = series.windows(2).all(|s| {
        s[0].categories == s[1].categories
            && s[0].multi_level_categories == s[1].multi_level_categories
            && s[0].x_values == s[1].x_values
    });
    let mut cells = BTreeMap::new();
    let mut set = |row: usize, col: usize, value| {
        let (row, col) = (row as u32, col as u32);
        cells.insert(CellCoord { row, col }, value);
    };
    let number = |x: &Option<f64>| x.map_or(EditValue::Empty, EditValue::Number);
    let text = |x: &String| {
        if x.is_empty() {
            EditValue::Empty
        } else {
            EditValue::Text(x.clone())
        }
    };
    let mut col = 1;
    for (i, s) in series.iter().enumerate() {
        if i == 0 || !shared {
            let xy = matches!(kinds.get(i), Some(ChartKind::Scatter | ChartKind::Bubble));
            let levels = s.multi_level_categories.iter().rev().chain([&s.categories]);
            for (k, level) in levels.enumerate() {
                set(1, col + k, EditValue::Empty);
                for (r, x) in level.iter().enumerate().filter(|_| !xy) {
                    set(r + 2, col + k, text(x))
                }
            }
            if xy {
                for (r, x) in s.x_values.iter().enumerate() {
                    set(r + 2, col, number(x))
                }
            }
            col += 1 + s.multi_level_categories.len();
        }
        set(1, col, EditValue::Text(s.name.clone()));
        for (r, y) in s.values.iter().enumerate() {
            set(r + 2, col, number(y))
        }
        col += 1;
        if !s.bubble_sizes.is_empty() {
            for (r, z) in s.bubble_sizes.iter().enumerate() {
                set(r + 2, col, number(z))
            }
            col += 1;
        }
    }
    cells
}

fn reference_sheet(n: &xml_util::Element) -> Option<String> {
    if n.name == "f" {
        return n.text.rsplit_once('!').map(|(sheet, _)| {
            sheet
                .strip_prefix('\'')
                .and_then(|s| s.strip_suffix('\''))
                .unwrap_or(sheet)
                .replace("''", "'")
        });
    }
    n.children.iter().find_map(reference_sheet)
}

#[test]
fn chart_sheet_preserves_escaped_edge_quotes() {
    let xml = xml_util::parse("<root><f>'''Q''1'''!$A$1</f></root>").unwrap();
    assert_eq!(reference_sheet(&xml).as_deref(), Some("'Q'1'"));
}

pub fn chart_workbook(
    deck: &PptxDeck,
    old: Option<&ChartSummary>,
    kind: ChartKind,
    series: &[ChartSeriesData],
) -> Result<Vec<u8>> {
    let book_part = old.and_then(|c| c.workbook_part.as_deref());
    let wb = match book_part {
        Some(part) => XlsxWorkbook::from_bytes(
            deck.package().read_part(part).map_err(bad)?,
            Default::default(),
        ),
        None => XlsxWorkbook::create_blank(),
    }
    .map_err(bad)?;
    let mut sheet = "Sheet1".to_owned();
    let mut cells = chart_cells(series, &series_kinds(kind, old, series.len()));
    if let Some(c) = old {
        let root = xml_util::parse(
            &deck
                .package()
                .read_part_xml_utf8(&c.part_path)
                .map_err(bad)?,
        )?;
        if let Some(name) = reference_sheet(&root) {
            sheet = name
        }
        // Only clear obsolete cells that still match the previous cache. Imported
        // workbooks can have unrelated data or formulas outside the new series.
        if book_part.is_some() {
            let kinds = series_kinds(c.kind, Some(c), c.series.len());
            for (coord, cached) in chart_cells(&c.series, &kinds) {
                if cells.contains_key(&coord) {
                    continue;
                }
                let cell = wb.get_cell(&sheet, coord).map_err(bad)?;
                let matched = match (cached, cell.value) {
                    (EditValue::Number(a), CellValue::Number(b)) => a == b,
                    (EditValue::Text(a), CellValue::Text(b)) => a == b,
                    _ => false,
                };
                if matched && cell.formula.is_none() {
                    cells.insert(coord, EditValue::Empty);
                }
            }
        }
    }
    let mut edits = Vec::new();
    let sheet_id = if book_part.is_none() && sheet != "Sheet1" {
        // Existing charts can reference a named sheet even without an embedded package.
        let sheet_id = wb.info().sheets[0].sheet_id;
        edits.push(XlsxEdit::Sheet(SheetEdit::Rename {
            sheet_id,
            new_name: sheet,
        }));
        sheet_id
    } else {
        wb.info()
            .sheets
            .iter()
            .find(|s| s.name == sheet)
            .ok_or_else(|| bad("chart source sheet not found"))?
            .sheet_id
    };
    edits.extend(cells.into_iter().map(|(coord, value)| XlsxEdit::Set {
        sheet_id,
        coord,
        value,
    }));
    Ok(wb
        .apply_edits_bytes(&edits, Default::default())
        .map_err(bad)?
        .0)
}
