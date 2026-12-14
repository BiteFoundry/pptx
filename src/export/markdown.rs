use super::{ExportOptions, MarkdownExportResult};
use crate::ops::{bad, Result};
use bitefoundry_pptx::{PptxDeck, PptxEdit};
use std::path::Path;

pub fn export_markdown(
    _deck: &PptxDeck,
    _output: Option<&Path>,
    _options: &ExportOptions,
) -> Result<MarkdownExportResult> {
    Err(bad("pending Wave 3 implementation"))
}

pub fn import_markdown_edits(_deck: &PptxDeck, _markdown: &str) -> Result<Vec<PptxEdit>> {
    Err(bad("pending Wave 3 implementation"))
}
