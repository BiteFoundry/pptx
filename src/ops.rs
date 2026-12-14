use bitefoundry_pptx::{xml_util, ChartKind, ChartSeriesData, ChartSummary, PptxDeck, PptxError};
use bitefoundry_xlsx::{CellCoord, CellValue, EditValue, SheetEdit, XlsxEdit, XlsxWorkbook};
use std::{
    collections::BTreeMap,
    fmt, fs, io,
    path::{Component, Path, PathBuf},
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

#[derive(Clone, Default)]
pub struct PathScope {
    root: Option<PathBuf>,
}

impl PathScope {
    pub fn new(root: Option<&Path>) -> Result<Self> {
        let root = root.map(Path::canonicalize).transpose()?;
        if root.as_ref().is_some_and(|p| !p.is_dir()) {
            return Err(bad("--root must be a directory"));
        }
        Ok(Self { root })
    }

    pub fn resolve(&self, raw: &str) -> Result<PathBuf> {
        let raw = Path::new(raw);
        if raw.as_os_str().is_empty() {
            return Err(bad("empty path"));
        }
        let Some(root) = &self.root else {
            return Ok(raw.to_owned());
        };
        let outside = || OpsError::Forbidden("path outside --root or inaccessible link".into());
        if raw.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err(outside());
        }
        let path = root.join(raw);
        // A dangling link is an existing entry, never a missing suffix.
        for ancestor in path.ancestors() {
            match fs::symlink_metadata(ancestor) {
                Ok(_) => {
                    let real = ancestor.canonicalize().map_err(|_| outside())?;
                    if !real.starts_with(root) {
                        return Err(outside());
                    }
                    let tail = path.strip_prefix(ancestor).unwrap();
                    return Ok(if tail.as_os_str().is_empty() {
                        real
                    } else {
                        real.join(tail)
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => return Err(outside()),
            }
        }
        Err(outside())
    }
}

// Match the chart engine's reference layout, including independent X/Y pairs.
fn chart_cells(series: &[ChartSeriesData], scatter: bool) -> BTreeMap<CellCoord, EditValue> {
    let shared = series.windows(2).all(|s| {
        if scatter {
            s[0].x_values == s[1].x_values
        } else {
            s[0].categories == s[1].categories
        }
    });
    let mut cells = BTreeMap::new();
    let number = |x: Option<f64>| x.map_or(EditValue::Empty, EditValue::Number);
    for (i, s) in series.iter().enumerate() {
        let i = i as u32;
        let col = if shared { i + 2 } else { 2 * i + 2 };
        let mut set = |row, col, value| {
            cells.insert(CellCoord { row, col }, value);
        };
        set(1, col, EditValue::Text(s.name.clone()));
        for (r, y) in s.values.iter().enumerate() {
            set(r as u32 + 2, col, number(*y))
        }
        if shared && i > 0 {
            continue;
        }
        set(1, col - 1, EditValue::Empty);
        if scatter {
            for (r, x) in s.x_values.iter().enumerate() {
                set(r as u32 + 2, col - 1, number(*x))
            }
        } else {
            for (r, x) in s.categories.iter().enumerate() {
                set(r as u32 + 2, col - 1, EditValue::Text(x.clone()))
            }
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
    let mut cells = chart_cells(series, kind == ChartKind::Scatter);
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
            for (coord, cached) in chart_cells(&c.series, c.kind == ChartKind::Scatter) {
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
