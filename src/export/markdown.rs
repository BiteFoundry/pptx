//! A slide script can be imported into an existing deck without replacing its slides.
use super::{
    pdf_png::{selected, write_atomic},
    ExportOptions, MarkdownExportResult,
};
use crate::{
    audit::plain,
    ops::{bad, Result},
};
use bitefoundry_pptx::{
    slide_ops, BulletSpec, FillSpec, GraphicFrameKind, PlaceholderRef, PptxDeck, PptxEdit,
    ShapeKind, ShapeNode, SlideSize, TableCell, TableData, TableRow, TextBody, TextParagraph,
    TextRun, TextStyle, Transform2D, WorkingParts,
};
use std::{fmt::Write, path::Path};

fn outline(out: &mut String, shapes: &[ShapeNode]) {
    for shape in shapes {
        match &shape.kind {
            ShapeKind::Group { children, .. } => outline(out, children),
            ShapeKind::Shape {
                text: Some(body), ..
            } => {
                if shape
                    .placeholder
                    .as_ref()
                    .is_some_and(|p| matches!(p.kind.as_str(), "title" | "ctrTitle"))
                {
                    continue;
                }
                for para in &body.paragraphs {
                    let text: String = para
                        .runs
                        .iter()
                        .map(|r| if r.line_break { " " } else { &r.text })
                        .collect();
                    if !text.trim().is_empty() {
                        writeln!(
                            out,
                            "{}- {}",
                            "  ".repeat(para.level.into()),
                            text.trim().replace('\n', " ")
                        )
                        .unwrap();
                    }
                }
            }
            ShapeKind::GraphicFrame(GraphicFrameKind::Table(table)) => {
                out.push('\n');
                for (i, row) in table.rows.iter().enumerate() {
                    out.push('|');
                    for cell in &row.cells {
                        let value = plain(&cell.text)
                            .replace('\\', "\\\\")
                            .replace('|', "\\|")
                            .replace('\n', "<br>");
                        write!(out, " {value} |").unwrap();
                    }
                    out.push('\n');
                    if i == 0 {
                        writeln!(out, "|{}", " --- |".repeat(row.cells.len())).unwrap();
                    }
                }
                out.push('\n');
            }
            ShapeKind::GraphicFrame(GraphicFrameKind::Chart(chart)) => {
                writeln!(
                    out,
                    "- Chart ({:?}): {}",
                    chart.kind,
                    chart.title.as_deref().unwrap_or_default()
                )
                .unwrap();
            }
            _ => {}
        }
    }
}

pub fn export_markdown(
    deck: &PptxDeck,
    output: Option<&Path>,
    options: &ExportOptions,
) -> Result<MarkdownExportResult> {
    let slides = selected(deck, options)?;
    let mut markdown = String::new();
    if let Some(title) = deck
        .core_properties()?
        .and_then(|p| p.title)
        .filter(|s| !s.trim().is_empty())
    {
        writeln!(markdown, "# {}\n", title.trim().replace('\n', " ")).unwrap();
    }
    for slide in &slides {
        let title = slide
            .title
            .as_deref()
            .unwrap_or_default()
            .replace('\n', " ");
        writeln!(markdown, "---\n\n## Slide {}: {title}\n", slide.index + 1).unwrap();
        outline(&mut markdown, &deck.shapes(slide.slide_id)?);
        if let Some(notes) = deck.notes(slide.slide_id)? {
            let body = plain(&notes.body);
            if !body.trim().is_empty() {
                writeln!(markdown, "\n> **Notes:** {}", body.replace('\n', "\n> ")).unwrap();
            }
        }
        markdown.push('\n');
    }
    if let Some(path) = output {
        write_atomic(path, markdown.as_bytes(), options.overwrite)?;
    }
    Ok(MarkdownExportResult {
        output_path: output.map(Path::to_owned),
        markdown,
        slides: slides.len(),
    })
}

type Table = Vec<Vec<String>>;

#[derive(Default)]
struct Slide {
    title: String,
    body: Vec<TextParagraph>,
    tables: Vec<Table>,
    notes: Vec<TextParagraph>,
}

fn paragraph(text: &str, level: u8, bullet: bool) -> TextParagraph {
    TextParagraph {
        level,
        style: TextStyle {
            bullet: bullet.then(|| BulletSpec::Char("•".into())),
            ..Default::default()
        },
        runs: vec![TextRun {
            text: text.into(),
            ..Default::default()
        }],
        ..Default::default()
    }
}

fn cells(line: &str) -> Vec<String> {
    let mut values = Vec::new();
    let mut value = String::new();
    let mut chars = line[1..].chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' if matches!(chars.peek(), Some('|' | '\\')) => value.push(chars.next().unwrap()),
            '|' => {
                values.push(value.trim().to_owned());
                value.clear();
            }
            _ => value.push(ch),
        }
    }
    if !value.is_empty() {
        values.push(value.trim().to_owned());
    }
    values
}

fn parse(markdown: &str) -> (Option<&str>, Vec<Slide>) {
    let mut lines = markdown.lines().peekable();
    let mut current = None;
    let mut slides = Vec::new();
    let mut title = None;
    while let Some(raw) = lines.next() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if line == "---" || line.starts_with("# ") || line.starts_with("## ") {
            if let Some(s) = current.take() {
                slides.push(s);
            }
            if line == "---" {
                continue;
            }
            if let Some(h) = line.strip_prefix("# ") {
                let next = lines.clone().map(str::trim).find(|s| !s.is_empty());
                if slides.is_empty()
                    && title.is_none()
                    && next.is_some_and(|s| s == "---" || s.starts_with("## "))
                {
                    title = Some(h);
                    continue;
                }
            }
            let h = line.trim_start_matches('#').trim();
            let text = h
                .strip_prefix("Slide ")
                .and_then(|s| s.split_once(':'))
                .filter(|(n, _)| n.parse::<usize>().is_ok())
                .map_or(h, |(_, s)| s.trim());
            current = Some(Slide {
                title: text.into(),
                ..Default::default()
            });
            continue;
        }
        let slide = current.get_or_insert_with(Slide::default);
        if line.starts_with('|') {
            let mut table = vec![cells(line)];
            while let Some(row) = lines.next_if(|r| r.trim_start().starts_with('|')) {
                let values = cells(row.trim());
                if table.len() == 1
                    && values.iter().all(|s| {
                        let s = s.trim_matches(':');
                        s.len() >= 3 && s.chars().all(|c| c == '-')
                    })
                {
                    continue;
                }
                table.push(values);
            }
            slide.tables.push(table);
        } else if let Some(note) = line.strip_prefix('>') {
            let note = note.trim();
            let text = note
                .strip_prefix("**Notes:**")
                .or_else(|| note.strip_prefix("Notes:"))
                .unwrap_or(note);
            slide.notes.push(paragraph(text.trim(), 0, false));
        } else {
            let indent = raw[..raw.len() - raw.trim_start().len()]
                .replace('\t', "  ")
                .len();
            let item = ["- ", "* ", "+ "]
                .iter()
                .find_map(|prefix| line.strip_prefix(prefix));
            slide.body.push(paragraph(
                item.unwrap_or(line),
                (indent / 2).min(8) as u8,
                item.is_some(),
            ));
        }
    }
    slides.extend(current);
    (title, slides)
}

fn table_data(rows: Table, bounds: Transform2D) -> TableData {
    let columns = rows.iter().map(Vec::len).max().unwrap().max(1);
    let height_emu = bounds.ext_cy / rows.len() as i64;
    TableData {
        first_row: true,
        cols_emu: vec![bounds.ext_cx / columns as i64; columns],
        rows: rows
            .into_iter()
            .map(|mut row| {
                row.resize(columns, String::new());
                TableRow {
                    height_emu,
                    cells: row
                        .into_iter()
                        .map(|s| TableCell {
                            text: TextBody {
                                paragraphs: s
                                    .split("<br>")
                                    .map(|s| paragraph(s, 0, false))
                                    .collect(),
                                ..Default::default()
                            },
                            ..Default::default()
                        })
                        .collect(),
                }
            })
            .collect(),
        ..Default::default()
    }
}

impl Slide {
    fn append(self, edits: &mut Vec<PptxEdit>, slide_id: u32, size: &SlideSize) {
        let bounds = |y, height| Transform2D {
            off_x: size.cx_emu / 20,
            off_y: y,
            ext_cx: size.cx_emu * 9 / 10,
            ext_cy: height,
            ..Default::default()
        };
        let unit = size.cy_emu / 20;
        let top = if self.title.is_empty() {
            unit
        } else {
            5 * unit
        };
        let sections = self.tables.len() + usize::from(!self.body.is_empty());
        let height = (19 * unit - top) / sections.max(1) as i64;
        let mut y = top;
        // A new slide contains only the root group (id 1). Add placeholders
        // before tables so SetText can address their consecutive shape IDs.
        let mut shape_id = 2;
        let mut heading = paragraph(&self.title, 0, false);
        heading.runs[0].style.size_100pt = Some(3200);
        for (idx, kind, paragraphs) in [(0, "title", vec![heading]), (1, "body", self.body)] {
            if paragraphs.is_empty() || (idx == 0 && self.title.is_empty()) {
                continue;
            }
            let frame = if idx == 0 {
                bounds(unit, 4 * unit)
            } else {
                let r = bounds(y, height);
                y += height;
                r
            };
            let shape = ShapeNode {
                id: 0,
                name: kind.into(),
                alt_title: None,
                alt_desc: None,
                placeholder: Some(PlaceholderRef {
                    kind: kind.into(),
                    idx: Some(idx),
                }),
                raw_xfrm: Some(frame),
                effective_xfrm: None,
                xml_span: Default::default(),
                kind: ShapeKind::Shape {
                    geom: None,
                    fill: FillSpec::None,
                    line: None,
                    shadow: None,
                    text: None,
                },
            };
            edits.push(PptxEdit::AddShape {
                slide_id,
                shape: Box::new(shape),
            });
            edits.push(PptxEdit::SetText {
                slide_id,
                shape_id,
                text: TextBody {
                    paragraphs,
                    ..Default::default()
                },
            });
            shape_id += 1;
        }
        for rows in self.tables {
            let frame = bounds(y, height);
            edits.push(PptxEdit::SetTable {
                slide_id,
                shape_id: None,
                xfrm: Some(frame),
                table: table_data(rows, frame),
            });
            y += height;
        }
        if !self.notes.is_empty() {
            edits.push(PptxEdit::SetNotes {
                slide_id,
                body: TextBody {
                    paragraphs: self.notes,
                    ..Default::default()
                },
            });
        }
    }
}

pub fn import_markdown_edits(deck: &PptxDeck, markdown: &str) -> Result<Vec<PptxEdit>> {
    let (title, slides) = parse(markdown);
    if slides.is_empty() {
        return Err(bad("No slides in Markdown"));
    }
    let layout = deck
        .layouts()
        .iter()
        .find(|l| l.kind.as_deref() == Some("obj"))
        .or_else(|| deck.layouts().first())
        .ok_or_else(|| bad("No slide layout available"))?;
    let mut edits = Vec::new();
    if let Some(title) = title {
        let mut props = deck.core_properties()?.unwrap_or_default();
        props.title = Some(title.into());
        edits.push(PptxEdit::SetCoreProperties(props));
    }
    // Ask the engine to allocate IDs in a private overlay, including gaps after deletions.
    let mut parts = WorkingParts::new(deck.package());
    for (n, slide) in slides.into_iter().enumerate() {
        let index = deck.slides().len() + n;
        let id = slide_ops::add_slide(&mut parts, deck.main_part(), index, &layout.part_path)?;
        edits.push(PptxEdit::AddSlide {
            index,
            layout_part: layout.part_path.clone(),
        });
        slide.append(&mut edits, id, &deck.summary().slide_size);
    }
    Ok(edits)
}
