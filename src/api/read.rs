use crate::{
    audit::{self, plain, AuditReport, SlideAudit},
    export::{self, ExportOptions},
    index,
    ops::{bad, OpsError, Result},
    session::DeckSession,
};
use bitefoundry_pptx::{
    media::{mime_for, sniff_image, sniff_media},
    CommentEntry, CommentFormat, GraphicFrameKind, MediaKind, OpcPackage, PptxDeck, ShapeKind,
    ShapeLock, ShapeNode, SlideInfo, Theme, WorkingParts,
};
use serde_json::{json, Value};
use std::path::Path;

fn shape(s: &ShapeNode) -> Value {
    let mut v = json!({"shape_id":s.id,"name":s.name,"xfrm":s.effective_xfrm,"alt_desc":s.alt_desc,"alt_title":s.alt_title});
    if s.locks != ShapeLock::default() {
        v["locks"] = json!(s.locks);
    }
    v["kind"] = match &s.kind {
        ShapeKind::Shape { text, .. } => {
            v["text"] = json!(text.as_deref().map(plain));
            json!("shape")
        }
        ShapeKind::Group { children, .. } => {
            v["children"] = json!(children.iter().map(shape).collect::<Vec<_>>());
            json!("group")
        }
        ShapeKind::Picture { media, .. } => {
            if let Some(m) = media {
                let kind = match m.kind {
                    MediaKind::Audio => "audio",
                    MediaKind::Video => "video",
                };
                v["media"] = json!({"kind":kind,"mime":m.mime});
            }
            json!("picture")
        }
        ShapeKind::Connector { .. } => json!("connector"),
        ShapeKind::GraphicFrame(GraphicFrameKind::Chart(c)) => {
            v["chart"] = json!(c);
            json!("chart")
        }
        ShapeKind::GraphicFrame(GraphicFrameKind::SmartArt { nodes, .. }) => {
            v["nodes"] = nodes
                .iter()
                .map(|n| json!({"model_id":n.model_id,"text":n.text}))
                .collect();
            json!("smartart")
        }
        ShapeKind::GraphicFrame(GraphicFrameKind::Ole(o)) => {
            v["prog_id"] = json!(o.prog_id);
            json!("ole")
        }
        ShapeKind::Ink { strokes, .. } => {
            v["strokes"] = json!(strokes.len());
            json!("ink")
        }
        ShapeKind::GraphicFrame(GraphicFrameKind::Table(t)) => {
            v["rows"] = json!(t
                .rows
                .iter()
                .map(|row| row.cells.iter().map(|c| plain(&c.text)).collect::<Vec<_>>())
                .collect::<Vec<_>>());
            json!("table")
        }
        _ => json!("graphic"),
    };
    v
}

fn comment(c: &CommentEntry, slide_id: u32) -> Value {
    let mut v = json!(c);
    v["slide_id"] = json!(slide_id);
    v["format"] = json!(match c.format {
        CommentFormat::Legacy => "legacy",
        CommentFormat::Modern365 => "modern365",
    });
    v["replies"] = Value::Array(
        c.replies
            .iter()
            .map(|reply| comment(reply, slide_id))
            .collect(),
    );
    v
}

fn media(deck: &PptxDeck) -> Result<Value> {
    let parts = WorkingParts::new(deck.package());
    let mut references = std::collections::BTreeMap::<String, Vec<u32>>::new();
    for slide in deck.slides() {
        for rel in parts
            .read_rels(&slide.part_path)?
            .into_iter()
            .filter(|r| !r.is_external())
        {
            let mut path: Vec<_> = slide.part_path.split('/').collect();
            path.pop();
            if rel.target.starts_with('/') {
                path.clear()
            }
            for part in rel.target.split('/') {
                match part {
                    "" | "." => {}
                    ".." => {
                        path.pop();
                    }
                    name => path.push(name),
                }
            }
            let ids = references.entry(path.join("/")).or_default();
            if ids.last() != Some(&slide.slide_id) {
                ids.push(slide.slide_id)
            }
        }
    }
    let mut media = vec![];
    for part in deck
        .package()
        .entry_names()
        .iter()
        .filter(|p| p.starts_with("ppt/media/"))
    {
        let bytes = parts.read(part)?;
        let image = sniff_image(&bytes);
        let mime = image
            .map(|i| i.mime)
            .or_else(|| sniff_media(&bytes).map(|m| m.mime))
            .or_else(|| part.rsplit_once('.').and_then(|(_, ext)| mime_for(ext)));
        media.push(json!({"part_path":part,"mime":mime,"width":image.map(|i|i.width),
            "height":image.map(|i|i.height),"slide_ids":references.remove(part).unwrap_or_default()}));
    }
    Ok(json!({"media":media}))
}

fn themes(deck: &PptxDeck) -> Result<Value> {
    let mut themes = vec![];
    for master in deck.masters() {
        let Some(part) = &master.theme_part else {
            continue;
        };
        let theme = Theme::parse(&deck.package().read_part_xml_utf8(part).map_err(bad)?)?;
        let colors: Value = theme
            .colors
            .into_iter()
            .map(|(key, c)| (key, json!(format!("{:02X}{:02X}{:02X}", c.r, c.g, c.b))))
            .collect();
        themes.push(json!({"master_part":master.part_path,"theme_part":part,"name":theme.name,"colors":colors,"fonts":theme.fonts}));
    }
    Ok(json!({"themes":themes}))
}

// Lowercasing can change UTF-8 lengths. Keep byte spans in the original text.
fn spans(text: &str, query: &str, sensitive: bool) -> Vec<(usize, usize)> {
    if sensitive || text.is_ascii() {
        let haystack = if sensitive {
            text.to_owned()
        } else {
            text.to_ascii_lowercase()
        };
        return haystack
            .match_indices(query)
            .map(|(i, m)| (i, i + m.len()))
            .collect();
    }
    let mut folded = String::new();
    let mut offsets = Vec::new();
    for (i, c) in text.char_indices() {
        folded.extend(c.to_lowercase());
        offsets.resize(folded.len(), i);
    }
    offsets.push(text.len());
    folded
        .match_indices(query)
        .map(|(i, m)| {
            let last = offsets[i + m.len() - 1];
            (
                offsets[i],
                last + text[last..].chars().next().unwrap().len_utf8(),
            )
        })
        .collect()
}

fn find(
    deck: &PptxDeck,
    slides: &[&SlideInfo],
    a: &Value,
    offset: usize,
    limit: usize,
) -> Result<Value> {
    let sensitive = a["case_sensitive"] == true;
    let query = a["query"].as_str().unwrap();
    if query.is_empty() {
        return Err(bad("empty query"));
    }
    let needle = if sensitive {
        query.into()
    } else {
        query
            .chars()
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    let mut hits = vec![];
    let mut total = 0;
    for slide in slides {
        for source in index::sources(deck, slide.slide_id)? {
            for (start, end) in spans(&source.text, &needle, sensitive) {
                if total >= offset && hits.len() < limit {
                    hits.push(json!({"slide_id":slide.slide_id,"slide_index":slide.index,"shape_id":source.shape_id,
                    "source_kind":source.kind,"start_byte":start,"end_byte":end,"text":&source.text[start..end],
                    "snippet":bitefoundry_sqlite::build_contextual_snippet(&source.text,query,160)}));
                }
                total += 1;
            }
        }
    }
    let next = offset + hits.len();
    Ok(json!({"hits":hits,"total":total,"next_offset":(limit>0 && next<total).then_some(next)}))
}

fn preview(
    deck: &PptxDeck,
    slide: &SlideInfo,
    dpi: u64,
    offset: usize,
    limit: usize,
    max: usize,
) -> Result<Value> {
    let shapes = deck.shapes(slide.slide_id)?;
    let excerpt = |s: &str| s.chars().take(160).collect::<String>();
    let size = &deck.summary().slide_size;
    let pixels = |emu: i64| {
        (emu as f64 * dpi as f64 / bitefoundry_pptx::media::EMU_PER_INCH as f64).round() as u64
    };
    let mut page = json!({"dpi":dpi,"width_px":pixels(size.cx_emu),"height_px":pixels(size.cy_emu),"slide_id":slide.slide_id,"index":slide.index,"title":slide.title.as_deref().map(excerpt),
        "hidden":slide.hidden,"slide_size":deck.summary().slide_size,"shape_count":shapes.len(),"shapes":[],"next_offset":null});
    let mut used = page.to_string().chars().count() + 16;
    for (i, s) in shapes.iter().enumerate().skip(offset).take(limit) {
        let (kind, text) = match &s.kind {
            ShapeKind::Shape { text, .. } => ("shape", text.as_deref().map(|t| excerpt(&plain(t)))),
            ShapeKind::Group { .. } => ("group", None),
            ShapeKind::Picture { .. } => ("picture", None),
            ShapeKind::Connector { .. } => ("connector", None),
            ShapeKind::GraphicFrame(GraphicFrameKind::Table(t)) => (
                "table",
                t.rows
                    .first()
                    .and_then(|r| r.cells.first())
                    .map(|c| excerpt(&plain(&c.text))),
            ),
            ShapeKind::GraphicFrame(GraphicFrameKind::Chart(c)) => {
                ("chart", c.title.as_deref().map(excerpt))
            }
            ShapeKind::GraphicFrame(GraphicFrameKind::SmartArt { .. }) => ("smartart", None),
            ShapeKind::GraphicFrame(GraphicFrameKind::Ole(_)) => ("ole", None),
            ShapeKind::Ink { .. } => ("ink", None),
            _ => ("graphic", None),
        };
        let item = json!({"shape_id":s.id,"name":excerpt(&s.name),"kind":kind,"bounds":s.effective_xfrm.or(s.raw_xfrm),"text":text});
        used += item.to_string().chars().count() + 1;
        if used > max {
            if offset == i {
                return Err(bad("raise --max-output-chars for a shape"));
            }
            break;
        }
        page["shapes"].as_array_mut().unwrap().push(item);
        page["next_offset"] = json!((i + 1 < shapes.len()).then_some(i + 1));
    }
    Ok(page)
}

/// `slide-preview` for MCP: metadata of the slides at `slide_id` or `slide_ids` (all without
/// either), and PNGs in `images` with `inline_image` or `grid`. Nothing is written to disk.
pub(crate) fn preview_images(
    path: &Path,
    a: &Value,
    max: usize,
    images: &mut Vec<Vec<u8>>,
) -> Result<Value> {
    let session = DeckSession::open(path)?;
    let deck = session.deck();
    let id = (a["slide_id"].as_u64())
        .map(|id| u32::try_from(id).map_err(|_| OpsError::NotFound("slide not found".into())))
        .transpose()?;
    let options = ExportOptions {
        dpi: a["dpi"].as_u64().map_or(150, |n| n as u32),
        slide_ids: match id {
            Some(id) => Some(vec![id]),
            None => serde_json::from_value(a["slide_ids"].clone()).map_err(bad)?,
        },
        ..Default::default()
    };
    let grid = a.get("grid").map(super::grid).transpose()?;
    let (mut extra, mut drawn) = (json!({}), vec![]);
    if grid.is_some() || a["inline_image"] == true {
        let sheet = export::render_pngs(deck, &options, grid)?;
        if let Some(grid) = sheet.grid {
            extra["grid"] = json!({"cols":grid.cols,"rows":grid.rows,"width_px":sheet.width_px,"height_px":sheet.height_px});
        }
        if !sheet.warnings.is_empty() {
            extra["warnings"] = json!(sheet.warnings);
        }
        drawn = sheet.images;
    }
    let slides = export::selected(deck, &options)?;
    let (offset, limit) = (page_arg(a, "offset", 0), page_arg(a, "limit", 50));
    let dpi = u64::from(options.dpi);
    let mut out = if id.is_some() {
        let left = max.saturating_sub(extra.to_string().chars().count());
        match preview(deck, slides[0], dpi, offset, limit, left) {
            // Not even one shape fits, which is no reason to lose the PNG.
            Err(_) if !drawn.is_empty() => {
                let mut page = preview(deck, slides[0], dpi, offset, 0, left)?;
                page.as_object_mut().unwrap().remove("next_offset");
                page["truncated"] = json!(true);
                page
            }
            page => page?,
        }
    } else {
        let mut out = json!({"dpi":dpi,"slides":[]});
        for slide in slides {
            let mut page = preview(deck, slide, dpi, 0, 0, max)?;
            let page = page.as_object_mut().unwrap();
            for key in ["width_px", "height_px"] {
                out[key] = page[key].take();
            }
            page.retain(|k, _| {
                matches!(
                    k.as_str(),
                    "slide_id" | "index" | "title" | "hidden" | "shape_count"
                )
            });
            out["slides"].as_array_mut().unwrap().push(json!(page));
        }
        out
    };
    out.as_object_mut()
        .unwrap()
        .append(extra.as_object_mut().unwrap());
    if !drawn.is_empty() {
        out = fit(out, max);
    }
    *images = drawn;
    Ok(out)
}

/// Cuts the metadata of drawn slides down to `max` characters: slides from the end, then all
/// but the warnings, then those.
fn fit(mut out: Value, max: usize) -> Value {
    let over = |v: &Value| v.to_string().chars().count() > max;
    while over(&out) {
        let slides = out.get_mut("slides").and_then(Value::as_array_mut);
        if slides.and_then(|s| s.pop()).is_none() {
            let mut cut = json!({"truncated":true});
            if let Some(warnings) = out.get("warnings") {
                cut["warnings"] = warnings.clone();
                if over(&cut) {
                    cut.as_object_mut().unwrap().remove("warnings");
                }
            }
            return cut;
        }
        out["truncated"] = json!(true);
    }
    out
}

fn page_arg(a: &Value, key: &str, default: usize) -> usize {
    a[key].as_u64().map_or(default, |n| n as usize)
}

/// The audit report. When the slides cannot be read, broken relationships, which are found in
/// the package itself, still return with the reason in `audit_error`.
fn audit(path: &Path) -> Result<Value> {
    let package = OpcPackage::open(path).map(|p| audit::package_findings(&p));
    let slides = DeckSession::open(path).and_then(|s| Ok(SlideAudit::run(s.deck())?));
    let package_findings = package.unwrap_or_default();
    match slides {
        Err(e) if package_findings.is_empty() => Err(e),
        slides => {
            let (mut report, error) = match slides {
                Ok(report) => (report, None),
                Err(e) => (AuditReport::default(), Some(e.to_string())),
            };
            report.package_findings = package_findings;
            let mut out = json!(report);
            if let Some(error) = error {
                out["audit_error"] = json!(error);
            }
            Ok(out)
        }
    }
}

pub fn run(path: &Path, name: &str, a: &Value, max: usize) -> Result<Value> {
    let (offset, limit) = (page_arg(a, "offset", 0), page_arg(a, "limit", 50));
    if name == "audit" {
        return audit(path);
    }
    if name == "search" {
        let Some(db) = index::open_index_ro(&index::default_db_path())? else {
            return Ok(json!(index::SearchPage::default()));
        };
        return Ok(json!(index::search(
            &db,
            path,
            a["query"].as_str().unwrap(),
            offset,
            limit
        )?));
    }
    let session = DeckSession::open(path)?;
    let deck = session.deck();
    match name {
        "info" => return Ok(json!(deck.summary())),
        "outline" => {
            let slides = deck.slides().get(offset..).unwrap_or_default();
            let full = json!({"slides":slides,"layouts":deck.layouts().iter().map(|l|json!({"name":l.name,"part":l.part_path})).collect::<Vec<_>>()});
            if full.to_string().chars().count() <= max {
                return Ok(full);
            }
            let mut page = json!({"slides":[],"truncated":true});
            let mut used = page.to_string().len();
            for (i, slide) in slides.iter().enumerate() {
                let item = json!(slide);
                used += item.to_string().chars().count() + usize::from(i > 0);
                if used > max {
                    if i == 0 {
                        let compact =
                            json!({"slides":[{"slide_id":slide.slide_id}],"truncated":true});
                        if compact.to_string().len() <= max {
                            return Ok(compact);
                        }
                    }
                    break;
                }
                page["slides"].as_array_mut().unwrap().push(item);
            }
            let count = page["slides"].as_array().unwrap().len();
            if count > 0 && count < slides.len() {
                let next = offset + count;
                page["next_offset"] = json!(next);
                if page.to_string().chars().count() > max {
                    page.as_object_mut().unwrap().remove("next_offset");
                }
            }
            return Ok(page);
        }
        "list-layouts" => {
            // Each placeholder's text cascade is render input, far too large for a listing.
            let mut layouts = json!(deck.layouts());
            layouts
                .as_array_mut()
                .into_iter()
                .flatten()
                .filter_map(|l| l.get_mut("placeholders").and_then(Value::as_array_mut))
                .flatten()
                .filter_map(Value::as_object_mut)
                .for_each(|p| {
                    p.remove("styles");
                });
            return Ok(json!({"masters":deck.masters(),"layouts":layouts}));
        }
        "list-themes" => return themes(deck),
        "list-sections" => {
            return Ok(json!({"sections":deck.sections(),"custom_shows":deck.custom_shows()}))
        }
        "list-media" => return media(deck),
        _ => {}
    }
    let filter = a["slide_id"].as_u64();
    let slides: Vec<_> = deck
        .slides()
        .iter()
        .filter(|s| filter.is_none_or(|id| id == s.slide_id as u64))
        .collect();
    if filter.is_some() && slides.is_empty() {
        return Err(OpsError::NotFound("slide not found".into()));
    }
    match name {
        "find" => return find(deck, &slides, a, offset, limit),
        "slide-preview" => {
            return preview(
                deck,
                slides[0],
                a["dpi"].as_u64().unwrap_or(150),
                offset,
                limit,
                max,
            )
        }
        "list-charts" => {
            let mut charts = vec![];
            for slide in slides {
                for chart in deck.charts(slide.slide_id)? {
                    let mut v = json!(chart);
                    v["slide_id"] = json!(slide.slide_id);
                    charts.push(v);
                }
            }
            return Ok(json!({"charts":charts}));
        }
        "list-comments" => {
            let mut comments = vec![];
            for slide in slides {
                comments.extend(
                    deck.comments(slide.slide_id)?
                        .iter()
                        .map(|c| comment(c, slide.slide_id)),
                );
            }
            return Ok(json!({"comments":comments}));
        }
        _ => {}
    }
    let mut page = json!({"slides":[],"next_offset":null});
    let mut used = 0;
    for (i, s) in slides.iter().enumerate().skip(offset) {
        let id = s.slide_id;
        let mut item = json!({"slide_id":id,"index":s.index,"title":s.title,"hidden":s.hidden,
           "notes":deck.notes(id)?.map(|n|plain(&n.body)),
            "shapes":deck.shapes(id)?.iter().map(shape).collect::<Vec<_>>()
        });
        if let Some(t) = deck.slide_transition(id)? {
            item["transition"] = json!(t);
        }
        let animations = deck.slide_animations(id)?;
        if !animations.is_empty() {
            item["animations"] = json!(animations);
        }
        let encoded = item.to_string();
        let next = (i + 1 < slides.len()).then_some(i + 1);
        let size = encoded.chars().count() + usize::from(i != offset);
        let envelope = json!({"slides":[],"next_offset":next}).to_string().len();
        if used + size + envelope > max || (i == offset && a.get("char_offset").is_some()) {
            if i != offset {
                break;
            }
            // Preserve even a single oversized slide by returning resumable JSON fragments.
            let start = a["char_offset"].as_u64().unwrap_or(0) as usize;
            let chars: Vec<_> = encoded.chars().skip(start).collect();
            let fragment = |n: usize| {
                let more = n < chars.len();
                json!({"slide_id":id,"fragment":chars[..n].iter().collect::<String>(),"next_offset":if more{Some(i)}else{next},"next_char_offset":more.then_some(start+n)})
            };
            let (mut lo, mut hi) = (0, chars.len().min(max));
            while lo < hi {
                let n = (lo + hi).div_ceil(2);
                if fragment(n).to_string().chars().count() <= max {
                    lo = n
                } else {
                    hi = n - 1
                }
            }
            if lo == 0 {
                return Err(bad(
                    "invalid char_offset or insufficient --max-output-chars",
                ));
            }
            return Ok(fragment(lo));
        }
        used += size;
        page["slides"].as_array_mut().unwrap().push(item);
        page["next_offset"] = json!(next);
    }
    Ok(page)
}
