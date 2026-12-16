//! Shared options and results for Studio and API exports.
pub mod html_svg;
pub mod markdown;
pub mod pdf_png;

pub use html_svg::{export_html_deck, export_svg_slides, HtmlExportResult, SvgExportResult};
pub use markdown::{export_markdown, import_markdown_edits};
pub use pdf_png::{export_pdf, export_pngs, print_deck_pdf};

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
}

#[derive(Debug, Clone, Serialize)]
pub struct PngExportResult {
    pub files: Vec<PathBuf>,
    pub dpi: u32,
    pub width_px: u32,
    pub height_px: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct MarkdownExportResult {
    pub output_path: Option<PathBuf>,
    pub markdown: String,
    pub slides: usize,
}
