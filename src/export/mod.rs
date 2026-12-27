//! Shared options and results for Studio and API exports.
pub mod html_svg;
pub mod markdown;
pub mod pdf_png;

pub(crate) use html_svg::base64;
pub use html_svg::{export_html_deck, export_svg_slides, HtmlExportResult, SvgExportResult};
pub use markdown::{export_markdown, import_markdown_edits};
pub(crate) use pdf_png::{export_contact_sheet, export_pngs_with, render_pngs, selected};
pub use pdf_png::{export_pdf, export_pngs, print_deck_pdf};

use crate::render::fonts::RenderWarning;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PdfLayout {
    #[default]
    Deck,
    Notes,
    Handout2,
    Handout3,
    Handout4,
    Handout6,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PaperSize {
    #[default]
    Letter,
    A4,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExportOptions {
    pub dpi: u32,
    pub layout: PdfLayout,
    pub overwrite: bool,
    pub slide_ids: Option<Vec<u32>>,
    pub skip_hidden: bool,
    pub paper_size: PaperSize,
    pub landscape: bool,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            dpi: 150,
            layout: PdfLayout::Deck,
            overwrite: false,
            slide_ids: None,
            skip_hidden: false,
            paper_size: PaperSize::Letter,
            landscape: false,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PdfExportResult {
    pub output_path: PathBuf,
    pub pages: usize,
    pub bytes: usize,
    pub layout: PdfLayout,
    pub substituted_fonts: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<RenderWarning>,
}

/// Columns and rows of a contact sheet.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct SheetGrid {
    pub cols: usize,
    pub rows: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct PngExportResult {
    pub files: Vec<PathBuf>,
    pub dpi: u32,
    pub width_px: u32,
    pub height_px: u32,
    /// Set when `files` is one contact sheet, whose size `width_px` and `height_px` give.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grid: Option<SheetGrid>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<RenderWarning>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MarkdownExportResult {
    pub output_path: Option<PathBuf>,
    pub markdown: String,
    pub slides: usize,
}
