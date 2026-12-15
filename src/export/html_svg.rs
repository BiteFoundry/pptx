//! Self-contained SVG slides and HTML decks.
use super::ExportOptions;
use crate::ops::{bad, Result};
use bitefoundry_pptx::PptxDeck;
use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize)]
pub struct SvgExportResult {
    pub files: Vec<PathBuf>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HtmlExportResult {
    pub output_path: PathBuf,
    pub slides: usize,
    pub bytes: usize,
}

/// One SVG file per selected slide in `dir`.
pub fn export_svg_slides(
    _deck: &PptxDeck,
    _dir: &Path,
    _options: &ExportOptions,
) -> Result<SvgExportResult> {
    Err(bad("SVG export is not available yet"))
}

/// The selected slides as one HTML file with inline SVG.
pub fn export_html_deck(
    _deck: &PptxDeck,
    _output: &Path,
    _options: &ExportOptions,
) -> Result<HtmlExportResult> {
    Err(bad("HTML export is not available yet"))
}
