use super::{ExportOptions, PdfExportResult, PngExportResult};
use crate::ops::{bad, Result};
use bitefoundry_pptx::PptxDeck;
use bitefoundry_runtime::desktop;
use std::path::Path;
use tempfile::TempPath;

pub fn export_pdf(
    _deck: &PptxDeck,
    _output: &Path,
    _options: &ExportOptions,
) -> Result<PdfExportResult> {
    Err(bad("pending Wave 3 implementation"))
}

pub fn export_pngs(
    _deck: &PptxDeck,
    _output_dir: &Path,
    _options: &ExportOptions,
) -> Result<PngExportResult> {
    Err(bad("pending Wave 3 implementation"))
}

/// Retain the returned path while the desktop print handler reads the PDF.
pub fn print_deck_pdf(deck: &PptxDeck, options: &ExportOptions) -> Result<TempPath> {
    let path = tempfile::Builder::new()
        .suffix(".pdf")
        .tempfile()?
        .into_temp_path();
    export_pdf(
        deck,
        &path,
        &ExportOptions {
            overwrite: true,
            ..options.clone()
        },
    )?;
    desktop::print_pdf(&path).map_err(bad)?;
    Ok(path)
}

#[test]
fn raster_backends_encode_in_memory() -> anyhow::Result<()> {
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, 1, 1);
    encoder.set_color(png::ColorType::Rgba);
    encoder.write_header()?.write_image_data(&[255; 4])?;
    let image = krilla::image::Image::from_png(png.into(), true).map_err(bad)?;
    let mut doc = krilla::Document::new();
    let mut page = doc.start_page();
    page.surface()
        .draw_image(image, krilla::geom::Size::from_wh(1., 1.).unwrap());
    page.finish();
    assert!(doc.finish()?.starts_with(b"%PDF-"));
    Ok(())
}
