//! A slide script can be imported into an existing deck without replacing its slides.
use super::{
    pdf_png::{selected, write_atomic},
    ExportOptions, MarkdownExportResult,
};
use crate::{
    audit::plain,
    ops::{bad, Result},
    render::omml_layout::layout_omml_inline,
};
use bitefoundry_pptx::{
    slide_ops, BulletSpec, ChartKind, ChartSeriesData, ChartSummary, CommentEntry, FillSpec,
    GraphicFrameKind, HyperlinkAction, MediaKind, PlaceholderRef, PptxDeck, PptxEdit, ShapeKind,
    ShapeNode, SlideSize, SmartArtNode, TableCell, TableData, TableRow, TextBody, TextParagraph,
    TextRun, TextStyle, Transform2D, WorkingParts,
};
use std::{collections::HashMap, fmt::Write, path::Path};

/// Marks a hidden slide's heading; the importer hides the slide again.
const HIDDEN: &str = "*(hidden)*";
/// Opens a slide's review comments; the importer skips the block.
const COMMENTS: &str = "**Comments:**";
/// A section heading between slides; the importer skips it.
const SECTION: &str = "# Section:";

/// Slide numbers for jump links and shape labels for connector ends.
struct Ctx {
    numbers: HashMap<u32, usize>,
    labels: HashMap<u32, String>,
}

/// Backslash-escapes the characters `inline` reads as markup.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if matches!(ch, '\\' | '*' | '~' | '`' | '[' | ']' | '<') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// GFM cell text: pipes are escaped and line breaks become `<br>`.
fn cell_text(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('|', "\\|")
        .replace('\n', "<br>")
}

/// Link targets stay inside `(...)`: spaces and parentheses are percent-encoded.
fn url(target: &str) -> String {
    target
        .replace(' ', "%20")
        .replace('(', "%28")
        .replace(')', "%29")
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn monospace(font: &str) -> bool {
    let font = font.to_ascii_lowercase();
    font.contains("mono")
        || [
            "consolas",
            "courier",
            "menlo",
            "monaco",
            "lucida console",
            "fira code",
            "source code pro",
            "cascadia code",
            "inconsolata",
        ]
        .iter()
        .any(|m| font.starts_with(m))
}

#[derive(Default, PartialEq)]
struct Format {
    bold: bool,
    italic: bool,
    strike: bool,
    code: bool,
    link: Option<String>,
}

impl Format {
    fn of(run: &TextRun, ctx: &Ctx) -> Self {
        let style = &run.style;
        Self {
            bold: style.bold == Some(true),
            italic: style.italic == Some(true),
            strike: style.strike.as_deref().is_some_and(|s| s != "noStrike"),
            code: style.latin.as_deref().is_some_and(monospace),
            link: run.hyperlink.as_ref().and_then(|action| match action {
                HyperlinkAction::External(target) | HyperlinkAction::Builtin(target) => {
                    Some(url(target))
                }
                HyperlinkAction::SlideJump {
                    target_slide_id, ..
                } => Some(format!("#slide-{}", ctx.numbers.get(target_slide_id)?)),
            }),
        }
    }

    /// Writes `[~~***`text`***~~](url)` from the inside out, keeping the
    /// text's outer whitespace outside the markers so the Markdown stays valid.
    fn write(&self, out: &mut String, text: &str) {
        let core = text.trim();
        let lead = text.len() - text.trim_start().len();
        if core.is_empty() {
            out.push_str(text);
            return;
        }
        let mut md = if self.code && !core.contains('`') {
            format!("`{core}`")
        } else {
            escape(core)
        };
        let mark = match (self.bold, self.italic) {
            (true, true) => "***",
            (true, false) => "**",
            (false, true) => "*",
            _ => "",
        };
        md = format!("{mark}{md}{mark}");
        if self.strike {
            md = format!("~~{md}~~");
        }
        if let Some(target) = &self.link {
            md = format!("[{md}]({target})");
        }
        out.push_str(&text[..lead]);
        out.push_str(&md);
        out.push_str(&text[lead + core.len()..]);
    }
}

/// One paragraph as inline Markdown. Neighbouring runs with the same format
/// share markers; `brk` stands in for line breaks.
fn runs_md(runs: &[TextRun], ctx: &Ctx, brk: &str) -> String {
    let mut out = String::new();
    let mut group: Option<(Format, String)> = None;
    for run in runs {
        if run.line_break {
            if let Some((format, text)) = group.take() {
                format.write(&mut out, &text);
            }
            out.push_str(brk);
            continue;
        }
        let text = match &run.equation {
            Some(eq) if run.text.is_empty() => layout_omml_inline(eq),
            _ => run.text.clone(),
        };
        let format = Format::of(run, ctx);
        if group.as_ref().is_some_and(|(f, _)| *f == format) {
            group.as_mut().unwrap().1.push_str(&text);
        } else if let Some((f, prev)) = group.replace((format, text)) {
            f.write(&mut out, &prev);
        }
    }
    if let Some((format, text)) = group {
        format.write(&mut out, &text);
    }
    out
}

/// Alt text, then the shape name: how pictures, diagrams and ink are named.
fn label(shape: &ShapeNode) -> String {
    let name = [&shape.alt_desc, &shape.alt_title]
        .into_iter()
        .flatten()
        .find(|s| !s.trim().is_empty())
        .unwrap_or(&shape.name);
    one_line(name)
}

/// What a reader sees of each shape (its first line of text, alt title or
/// name), keyed by shape ID, so connectors can name their ends.
fn collect_labels(shapes: &[ShapeNode], labels: &mut HashMap<u32, String>) {
    for shape in shapes {
        let text = match &shape.kind {
            ShapeKind::Group { children, .. } => {
                collect_labels(children, labels);
                None
            }
            ShapeKind::Shape {
                text: Some(body), ..
            } => plain(body).lines().map(one_line).find(|s| !s.is_empty()),
            _ => None,
        };
        let label = text
            .or_else(|| shape.alt_title.as_deref().map(one_line))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| one_line(&shape.name));
        labels.insert(shape.id, label);
    }
}

fn shape_texts(shapes: &[ShapeNode], out: &mut Vec<(usize, String)>) {
    for shape in shapes {
        match &shape.kind {
            ShapeKind::Group { children, .. } => shape_texts(children, out),
            ShapeKind::Shape {
                text: Some(body), ..
            } => {
                let text = one_line(&plain(body));
                if !text.is_empty() {
                    out.push((0, text));
                }
            }
            _ => {}
        }
    }
}

/// SmartArt text in tree order. A node without text adds no bullet and keeps
/// its children at its own depth.
fn smart_art(
    out: &mut Vec<(usize, String)>,
    nodes: &[SmartArtNode],
    parent: Option<&str>,
    depth: usize,
) {
    let known = |id: &str| nodes.iter().any(|n| n.model_id == id);
    for node in nodes
        .iter()
        .filter(|n| n.parent_id.as_deref().filter(|p| known(p)) == parent)
    {
        let text = one_line(&node.text);
        let next = if text.is_empty() {
            depth
        } else {
            out.push((depth, text));
            depth + 1
        };
        smart_art(out, nodes, Some(&node.model_id), next);
    }
}

fn number(value: Option<f64>) -> String {
    match value {
        Some(v) if v.fract() == 0.0 && v.abs() < 1e15 => format!("{}", v as i64),
        Some(v) => v.to_string(),
        None => String::new(),
    }
}

fn table_row<'a>(out: &mut String, cells: impl IntoIterator<Item = &'a str>) {
    out.push('|');
    for cell in cells {
        write!(out, " {cell} |").unwrap();
    }
    out.push('\n');
}

/// The chart's data under its header line: categories (X values for scatter
/// and bubble charts) by row, one column per series and bubble size.
fn chart_table(out: &mut String, chart: &ChartSummary) {
    let series = &chart.series;
    let xy = matches!(chart.kind, ChartKind::Scatter | ChartKind::Bubble);
    let shared_x = series.windows(2).all(|w| w[0].x_values == w[1].x_values);
    let numbers = |v: &[Option<f64>]| v.iter().copied().map(number).collect::<Vec<_>>();
    let texts = |v: &[String]| v.iter().map(|s| cell_text(&escape(s))).collect::<Vec<_>>();
    let name = |i: usize, s: &ChartSeriesData| match s.name.trim() {
        "" => format!("Series {}", i + 1),
        name => cell_text(&escape(name)),
    };
    let mut columns = Vec::new();
    if !xy || shared_x {
        let mut keys = series
            .first()
            .filter(|_| xy)
            .map(|s| numbers(&s.x_values))
            .unwrap_or_default();
        if keys.is_empty() {
            keys = series
                .iter()
                .find(|s| !s.categories.is_empty())
                .map(|s| texts(&s.categories))
                .unwrap_or_default();
        }
        columns.push((if xy { "X" } else { "Category" }.to_owned(), keys));
    }
    for (i, s) in series.iter().enumerate() {
        let name = name(i, s);
        if xy && !shared_x {
            columns.push((format!("{name} X"), numbers(&s.x_values)));
        }
        if !s.bubble_sizes.is_empty() {
            columns.push((name.clone(), numbers(&s.values)));
            columns.push((format!("{name} size"), numbers(&s.bubble_sizes)));
        } else {
            columns.push((name, numbers(&s.values)));
        }
    }
    let rows = columns.iter().map(|c| c.1.len()).max().unwrap_or(0);
    if rows == 0 || columns.len() < 2 {
        return;
    }
    if columns[0].1.is_empty() && (!xy || shared_x) {
        columns[0].1 = (1..=rows).map(|n| n.to_string()).collect();
    }
    out.push('\n');
    table_row(out, columns.iter().map(|c| c.0.as_str()));
    writeln!(out, "|{}", " --- |".repeat(columns.len())).unwrap();
    for row in 0..rows {
        table_row(
            out,
            columns
                .iter()
                .map(|c| c.1.get(row).map_or("", String::as_str)),
        );
    }
    out.push('\n');
}

/// A cell keeps its inline formatting. Cells covered by a merge stay empty so
/// every row has the same column count; the merge origin names its span.
fn cell_md(cell: &TableCell, ctx: &Ctx) -> String {
    if cell.h_merge || cell.v_merge {
        return String::new();
    }
    let mut value = cell
        .text
        .paragraphs
        .iter()
        .map(|p| cell_text(&runs_md(&p.runs, ctx, "\n")))
        .collect::<Vec<_>>()
        .join("<br>");
    let spans: Vec<_> = [("colspan", cell.grid_span), ("rowspan", cell.row_span)]
        .into_iter()
        .filter(|(_, n)| *n > 1)
        .map(|(k, n)| format!("{k}={n}"))
        .collect();
    if !spans.is_empty() {
        if !value.is_empty() {
            value.push(' ');
        }
        write!(value, "*({})*", spans.join(", ")).unwrap();
    }
    value
}

/// Paragraphs as list items: `1.` items count per level, restarting when the
/// bullet type changes or a shallower level ends a nested list.
fn paragraphs(out: &mut String, body: &TextBody, ctx: &Ctx) {
    let mut counters: [Option<(u32, u32)>; 9] = [None; 9];
    for para in &body.paragraphs {
        let md = runs_md(&para.runs, ctx, " ").replace('\n', " ");
        let md = md.trim();
        if md.is_empty() {
            continue;
        }
        let level = usize::from(para.level).min(8);
        counters[level + 1..].fill(None);
        let marker = match &para.style.bullet {
            Some(BulletSpec::AutoNum { start_at, .. }) => {
                let n = match counters[level] {
                    Some((start, n)) if start == *start_at => n + 1,
                    _ => *start_at,
                };
                counters[level] = Some((*start_at, n));
                format!("{n}.")
            }
            _ => {
                counters[level] = None;
                "-".into()
            }
        };
        writeln!(out, "{}{marker} {md}", "  ".repeat(level)).unwrap();
    }
}

fn outline(out: &mut String, shapes: &[ShapeNode], ctx: &Ctx) {
    for shape in shapes {
        match &shape.kind {
            ShapeKind::Group { children, .. } => outline(out, children, ctx),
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
                paragraphs(out, body, ctx);
            }
            ShapeKind::Picture {
                part_path, media, ..
            } => {
                let kind = match media.as_ref().map(|m| m.kind) {
                    Some(MediaKind::Audio) => " (audio)",
                    Some(MediaKind::Video) => " (video)",
                    None => "",
                };
                let alt = escape(&label(shape));
                writeln!(out, "- ![{alt}{kind}]({})", url(part_path)).unwrap();
            }
            ShapeKind::Connector {
                start_cxn, end_cxn, ..
            } => {
                if start_cxn.is_none() && end_cxn.is_none() {
                    continue;
                }
                let end = |c: &Option<(u32, u32)>| {
                    c.map_or("?".into(), |(id, _)| {
                        ctx.labels
                            .get(&id)
                            .filter(|s| !s.is_empty())
                            .map_or_else(|| format!("shape {id}"), |s| escape(s))
                    })
                };
                writeln!(out, "- Connector: {} -> {}", end(start_cxn), end(end_cxn)).unwrap();
            }
            ShapeKind::Ink { .. } => {
                let name = label(shape);
                let sep = if name.is_empty() { "" } else { ": " };
                writeln!(out, "- Ink{sep}{}", escape(&name)).unwrap();
            }
            ShapeKind::GraphicFrame(GraphicFrameKind::Table(table)) => {
                let columns = table
                    .rows
                    .iter()
                    .map(|r| r.cells.len())
                    .max()
                    .unwrap_or(0)
                    .max(table.cols_emu.len());
                if table.rows.is_empty() || columns == 0 {
                    continue;
                }
                out.push('\n');
                for (i, row) in table.rows.iter().enumerate() {
                    let cells: Vec<_> = (0..columns)
                        .map(|c| row.cells.get(c).map(|cell| cell_md(cell, ctx)))
                        .map(Option::unwrap_or_default)
                        .collect();
                    table_row(out, cells.iter().map(String::as_str));
                    if i == 0 {
                        writeln!(out, "|{}", " --- |".repeat(columns)).unwrap();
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
                chart_table(out, chart);
            }
            ShapeKind::GraphicFrame(GraphicFrameKind::SmartArt {
                nodes,
                fallback_shapes,
                ..
            }) => {
                let mut items = Vec::new();
                smart_art(&mut items, nodes, None, 0);
                if items.is_empty() {
                    shape_texts(fallback_shapes, &mut items);
                }
                if items.is_empty() {
                    continue;
                }
                let name = label(shape);
                let sep = if name.is_empty() { "" } else { ": " };
                writeln!(out, "- Diagram{sep}{}", escape(&name)).unwrap();
                for (depth, text) in items {
                    writeln!(out, "{}- {}", "  ".repeat(depth + 1), escape(&text)).unwrap();
                }
            }
            ShapeKind::GraphicFrame(GraphicFrameKind::Ole(ole)) => {
                let name = ole
                    .prog_id
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&shape.name);
                writeln!(out, "- Embedded object: {}", escape(&one_line(name))).unwrap();
            }
            _ => {}
        }
    }
}

fn comment(out: &mut String, entry: &CommentEntry, depth: usize) {
    let author = match one_line(&entry.author) {
        a if a.is_empty() => "Unknown author".into(),
        a => escape(&a),
    };
    let resolved = if entry.resolved == Some(true) {
        " *(resolved)*"
    } else {
        ""
    };
    writeln!(
        out,
        "> {}- **{author}**{resolved}: {}",
        "  ".repeat(depth),
        escape(&one_line(&entry.text))
    )
    .unwrap();
    for reply in &entry.replies {
        comment(out, reply, depth + 1);
    }
}

pub fn export_markdown(
    deck: &PptxDeck,
    output: Option<&Path>,
    options: &ExportOptions,
) -> Result<MarkdownExportResult> {
    let slides = selected(deck, options)?;
    let mut ctx = Ctx {
        numbers: deck
            .slides()
            .iter()
            .map(|s| (s.slide_id, s.index + 1))
            .collect(),
        labels: HashMap::new(),
    };
    let mut markdown = String::new();
    if let Some(title) = deck
        .core_properties()?
        .and_then(|p| p.title)
        .filter(|s| !s.trim().is_empty())
    {
        writeln!(markdown, "# {}\n", title.trim().replace('\n', " ")).unwrap();
    }
    let mut section = None;
    for slide in &slides {
        markdown.push_str("---\n\n");
        let current = slide.section.as_deref();
        if let Some(name) = current.filter(|_| current != section) {
            writeln!(markdown, "{SECTION} {}\n", one_line(name)).unwrap();
        }
        section = current;
        let title = slide
            .title
            .as_deref()
            .unwrap_or_default()
            .replace('\n', " ");
        let mut heading = format!("## Slide {}: {title}", slide.index + 1);
        if slide.hidden {
            heading = format!("{} {HIDDEN}", heading.trim_end());
        }
        writeln!(markdown, "{heading}\n").unwrap();
        let shapes = deck.shapes(slide.slide_id)?;
        ctx.labels.clear();
        collect_labels(&shapes, &mut ctx.labels);
        outline(&mut markdown, &shapes, &ctx);
        if let Some(notes) = deck.notes(slide.slide_id)? {
            let body = plain(&notes.body);
            if !body.trim().is_empty() {
                writeln!(markdown, "\n> **Notes:** {}", body.replace('\n', "\n> ")).unwrap();
            }
        }
        let comments = deck.comments(slide.slide_id)?;
        if !comments.is_empty() {
            writeln!(markdown, "\n> {COMMENTS}").unwrap();
            for entry in &comments {
                comment(&mut markdown, entry, 0);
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
    hidden: bool,
    body: Vec<TextParagraph>,
    tables: Vec<Table>,
    notes: Vec<TextParagraph>,
}

fn strip_comments(mut input: &str) -> String {
    let mut out = String::new();
    while let Some((before, rest)) = input.split_once("<!--") {
        out.push_str(before);
        if let Some((_, after)) = rest.split_once("-->") {
            input = after;
        } else {
            // An unclosed comment hides only the remainder of its line.
            for line in rest.split('\n').skip(1) {
                out.push('\n');
                out.push_str(line.split_once("<!--").map_or(line, |(body, _)| body));
            }
            return out;
        }
    }
    out.push_str(input);
    out
}

/// The byte offset of the first unescaped `mark` outside code spans.
fn closing(text: &str, mark: &str) -> Option<usize> {
    let mut i = 0;
    while let Some(rest) = text.get(i..).filter(|s| !s.is_empty()) {
        if rest.starts_with(mark) {
            return Some(i);
        }
        let mut chars = rest.chars();
        i += match chars.next()? {
            '\\' => 1 + chars.next().map_or(0, char::len_utf8),
            '`' => rest[1..].find('`').map_or(1, |n| n + 2),
            ch => ch.len_utf8(),
        };
    }
    None
}

/// `text](target)tail` after an opening bracket.
fn bracket(rest: &str) -> Option<(&str, &str, &str)> {
    let end = closing(rest, "]")?;
    let target = rest[end..].strip_prefix("](")?;
    let close = target.find(')')?;
    Some((&rest[..end], &target[..close], &target[close + 1..]))
}

/// Inline Markdown as runs: `***`, `**`, `*`, `~~`, code spans, links,
/// backslash escapes and a few HTML tags. An image `![alt](url)` is a
/// picture this importer cannot place, so it keeps only its alt text, as plain
/// text in the surrounding style and never as a hyperlink to `url`; an image
/// without alt text leaves nothing.
fn inline(text: &str) -> Vec<TextRun> {
    let mut runs = Vec::new();
    inline_into(&mut runs, text, TextStyle::default(), None);
    runs
}

fn inline_into(
    runs: &mut Vec<TextRun>,
    mut text: &str,
    mut style: TextStyle,
    link: Option<&HyperlinkAction>,
) {
    let mut plain = String::new();
    let flush = |runs: &mut Vec<TextRun>, plain: &mut String, style: &TextStyle| {
        if !plain.is_empty() {
            runs.push(TextRun {
                text: std::mem::take(plain),
                style: style.clone(),
                hyperlink: link.cloned(),
                ..Default::default()
            });
        }
    };
    while let Some(i) = text.find(['\\', '*', '~', '`', '!', '[', '<']) {
        plain.push_str(&text[..i]);
        text = &text[i..];
        let mark = ["***", "**", "*", "~~", "![", "\\", "`", "[", "<"]
            .into_iter()
            .find(|m| text.starts_with(m))
            .unwrap_or(&text[..1]);
        let rest = &text[mark.len()..];
        match mark {
            "\\" => {
                let ch = rest.chars().next().filter(char::is_ascii_punctuation);
                plain.push(ch.unwrap_or('\\'));
                text = &rest[ch.map_or(0, char::len_utf8)..];
                continue;
            }
            "`" => {
                if let Some((body, tail)) = rest.split_once('`') {
                    flush(runs, &mut plain, &style);
                    let mut code = style.clone();
                    code.latin = Some("Consolas".into());
                    runs.push(TextRun {
                        text: body.into(),
                        style: code,
                        hyperlink: link.cloned(),
                        ..Default::default()
                    });
                    text = tail;
                    continue;
                }
            }
            "***" | "**" | "*" | "~~" => {
                if let Some(end) = closing(rest, mark).filter(|&n| n > 0) {
                    flush(runs, &mut plain, &style);
                    let mut inner = style.clone();
                    match mark {
                        "~~" => inner.strike = Some("sngStrike".into()),
                        "*" => inner.italic = Some(true),
                        "**" => inner.bold = Some(true),
                        _ => (inner.bold, inner.italic) = (Some(true), Some(true)),
                    }
                    inline_into(runs, &rest[..end], inner, link);
                    text = &rest[end + mark.len()..];
                    continue;
                }
            }
            "![" | "[" => {
                if let Some((body, target, tail)) = bracket(rest) {
                    if mark == "![" {
                        plain.extend(inline(body).into_iter().map(|r| r.text));
                    } else {
                        flush(runs, &mut plain, &style);
                        let action = if target.starts_with("ppaction://") {
                            HyperlinkAction::Builtin(target.into())
                        } else {
                            HyperlinkAction::External(target.into())
                        };
                        inline_into(runs, body, style.clone(), Some(&action));
                    }
                    text = tail;
                    continue;
                }
            }
            "<" => {
                if let Some(end) = rest
                    .find(['<', '>'])
                    .filter(|&n| rest.as_bytes()[n] == b'>')
                {
                    let tag = rest[..end]
                        .trim_end_matches('/')
                        .split_whitespace()
                        .next()
                        .unwrap_or_default();
                    let on = (!tag.starts_with('/')).then_some(true);
                    let name = tag.trim_start_matches('/');
                    if matches!(
                        name,
                        "b" | "strong" | "i" | "em" | "div" | "span" | "p" | "br"
                    ) {
                        flush(runs, &mut plain, &style);
                        match name {
                            "b" | "strong" => style.bold = on,
                            "i" | "em" => style.italic = on,
                            _ => {}
                        }
                        text = &rest[end + 1..];
                        continue;
                    }
                }
            }
            _ => {}
        }
        plain.push_str(mark);
        text = rest;
    }
    plain.push_str(text);
    flush(runs, &mut plain, &style);
}

fn paragraph(text: &str, level: u8, bullet: Option<BulletSpec>) -> TextParagraph {
    TextParagraph {
        level,
        style: TextStyle {
            bullet,
            ..Default::default()
        },
        runs: inline(text),
        ..Default::default()
    }
}

/// `3. item` or `3) item`: the number and the item text.
fn ordered_item(line: &str) -> Option<(u32, &str)> {
    let (n, rest) = line.split_once(['.', ')'])?;
    let body = rest.strip_prefix(' ')?;
    if n.is_empty() || n.len() > 9 || !n.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((n.parse().ok()?, body.trim_start()))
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
    // Ordered list start numbers by level, and an open review comment block.
    let mut starts: [Option<u32>; 9] = [None; 9];
    let mut comments = false;
    while let Some(raw) = lines.next() {
        let line = raw.trim();
        comments &= line.starts_with('>');
        if line.is_empty() || line.starts_with(SECTION) {
            continue;
        }
        if line == "---" || line.starts_with("# ") || line.starts_with("## ") {
            starts = [None; 9];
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
            let hidden = h.ends_with(HIDDEN);
            let h = h.trim_end_matches(HIDDEN).trim_end();
            let text = h
                .strip_prefix("Slide ")
                .and_then(|s| s.split_once(':'))
                .filter(|(n, _)| n.parse::<usize>().is_ok())
                .map_or(h, |(_, s)| s.trim());
            current = Some(Slide {
                title: text.into(),
                hidden,
                ..Default::default()
            });
            continue;
        }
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
            current
                .get_or_insert_with(Slide::default)
                .tables
                .push(table);
        } else if let Some(subheading) = line
            .strip_prefix("### ")
            .or_else(|| line.strip_prefix("#### "))
        {
            let mut p = paragraph(subheading.trim(), 0, None);
            for run in &mut p.runs {
                run.style.bold = Some(true);
            }
            current.get_or_insert_with(Slide::default).body.push(p);
        } else if let Some(note) = line.strip_prefix('>') {
            let note = note.trim();
            comments |= note.starts_with(COMMENTS);
            if comments {
                continue;
            }
            let text = note
                .strip_prefix("**Notes:**")
                .or_else(|| note.strip_prefix("Notes:"))
                .unwrap_or(note);
            current
                .get_or_insert_with(Slide::default)
                .notes
                .push(paragraph(text.trim(), 0, None));
        } else {
            let indent = raw[..raw.len() - raw.trim_start().len()]
                .replace('\t', "  ")
                .len();
            let item = ["- ", "* ", "+ "]
                .iter()
                .find_map(|prefix| line.strip_prefix(prefix));
            let level = (indent / 2).min(8) as u8;
            let checklist = item.and_then(|s| {
                [("[x] ", "☑"), ("[X] ", "☑"), ("[ ] ", "☐")]
                    .into_iter()
                    .find_map(|(prefix, mark)| {
                        s.strip_prefix(prefix).map(|body| format!("{mark} {body}"))
                    })
            });
            let ordered = item.is_none().then(|| ordered_item(line)).flatten();
            let level = usize::from(level);
            let bullet = if let Some((n, _)) = ordered {
                starts[level + 1..].fill(None);
                let start_at = *starts[level].get_or_insert(n);
                Some(BulletSpec::AutoNum {
                    scheme: "arabicPeriod".into(),
                    start_at,
                })
            } else {
                starts[level..].fill(None);
                (item.is_some() && checklist.is_none()).then(|| BulletSpec::Char("•".into()))
            };
            let p = paragraph(
                checklist
                    .as_deref()
                    .or(item)
                    .or(ordered.map(|(_, body)| body))
                    .unwrap_or(line),
                level as u8,
                bullet,
            );
            if !p.runs.is_empty() {
                current.get_or_insert_with(Slide::default).body.push(p);
            }
        }
    }
    slides.extend(current);
    (title, slides)
}

#[test]
fn empty_images_and_subheadings_in_body() {
    let (_, slides) = parse(
        "![](cover)\n## Slide\n![](url)\n- ![](url)\n### Summary\n#### A *detail*\nSee ![](url)[link](target)",
    );
    assert_eq!(slides.len(), 1);
    let body = &slides[0].body;
    assert_eq!(body.len(), 3);
    assert_eq!(body[0].runs[0].text, "Summary");
    assert_eq!(body[1].runs[0].text, "A ");
    assert_eq!(body[1].runs[1].style.italic, Some(true));
    for p in &body[..2] {
        assert!(p.style.bullet.is_none());
        assert!(p.runs.iter().all(|r| r.style.bold == Some(true)));
    }
    assert_eq!(body[2].runs[0].text, "See ");
    assert!(body[2].runs[1].hyperlink.is_some());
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
                                    .map(|s| paragraph(s, 0, None))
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
        let mut heading = paragraph(&self.title, 0, None);
        for run in &mut heading.runs {
            run.style.size_100pt = Some(3200);
        }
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
                style: None,
                locks: Default::default(),
                kind: ShapeKind::Shape {
                    geom: None,
                    fill: FillSpec::None,
                    line: None,
                    effects: Default::default(),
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
        if self.hidden {
            edits.push(PptxEdit::SetSlideHidden {
                slide_id,
                hidden: true,
            });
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
    let markdown = strip_comments(markdown);
    let (title, slides) = parse(&markdown);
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
        props.title = Some(inline(title).into_iter().map(|r| r.text).collect());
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
