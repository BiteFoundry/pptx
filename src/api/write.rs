use super::Extras;
use crate::{
    audit::{plain, resolve_part},
    export::{self, ExportOptions},
    index,
    ops::{self, bad, OpsError, PathScope, Result},
    session::{DeckSession, SaveOptions},
};
use base64::{engine::general_purpose::STANDARD, Engine};
use bitefoundry_pptx::{
    media::{mime_for, sniff_image, sniff_media},
    tables,
    xml_util::{self, Element, NS_PML, NS_REL, REL_SLIDE},
    AddPart, AddedPart, AnimationClass, AnimationNode, AnimationTrigger, BulletSpec,
    ChartDataLabelSpec, ChartEditPayload, ChartGrouping, ChartKind, ChartLegendSpec,
    ChartSeriesData, ColorSpec, CommentAnchor, CropRect, EditOptions, FillSpec, HyperlinkAction,
    LineEndSpec, LineSpec, MediaInput, MediaKind, PictureEffects, PptxDeck, PptxEdit, RawAction,
    RawSet, SectionInfo, ShapeGeom, ShapeKind, ShapeLock, ShapeNode, SlideSize, TableCell,
    TableData, TableRow, TextAlign, TextAnchor, TextBody, TextParagraph, TextRun, TextStyle,
    Transform2D, WorkingParts,
};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::{fs, io::Read, path::Path};

fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(bad(format!("input exceeds {limit} bytes")));
    }
    Ok(bytes)
}

fn get<T: DeserializeOwned>(a: &Value, key: &str) -> Result<T> {
    serde_json::from_value(a[key].clone()).map_err(|e| bad(format!("{key}: {e}")))
}

fn color(s: &str) -> Result<ColorSpec> {
    let s = s.strip_prefix('#').unwrap_or(s);
    if s.len() != 6 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad("expected RRGGBB"));
    }
    let n = u32::from_str_radix(s, 16).map_err(bad)?.to_be_bytes();
    Ok(ColorSpec::Srgb([n[1], n[2], n[3]], vec![]))
}

fn fill(s: &str) -> Result<FillSpec> {
    if s == "none" {
        Ok(FillSpec::None)
    } else {
        Ok(FillSpec::Solid(color(s)?))
    }
}

fn style(a: &Value) -> Result<TextStyle> {
    let flag =
        |key: &str, on: &str, off: &str| a[key].as_bool().map(|b| if b { on } else { off }.into());
    let font = a["font"].as_str().map(String::from);
    Ok(TextStyle {
        fill: a["color"].as_str().map(fill).transpose()?,
        size_100pt: a["size_pt"].as_f64().map(|v| (100. * v).round() as u32),
        bold: a["bold"].as_bool(),
        italic: a["italic"].as_bool(),
        underline: flag("underline", "sng", "none"),
        strike: flag("strike", "sngStrike", "noStrike"),
        latin: font.clone(),
        ea: font,
        ..Default::default()
    })
}

/// Apply `align`, `bullet` and `level` to a paragraph.
fn paragraph(a: &Value, p: &mut TextParagraph) -> Result<()> {
    if let Some(v) = a["align"].as_str() {
        p.style.align = Some(match v {
            "left" => TextAlign::Left,
            "center" => TextAlign::Center,
            "right" => TextAlign::Right,
            "justify" => TextAlign::Justified,
            _ => return Err(bad(format!("unknown align: {v}"))),
        })
    }
    if let Some(v) = a["bullet"].as_str() {
        p.style.bullet = Some(match v {
            "none" => BulletSpec::None,
            "bullet" => BulletSpec::Char("\u{2022}".into()),
            "number" => BulletSpec::AutoNum {
                scheme: "arabicPeriod".into(),
                start_at: 1,
            },
            _ => return Err(bad(format!("unknown bullet: {v}"))),
        })
    }
    if let Some(level) = get::<Option<u8>>(a, "level")? {
        if level > 8 {
            return Err(bad("level must be 0 to 8"));
        }
        p.level = level
    }
    Ok(())
}

/// Patch the run and paragraph formatting `a` names onto existing text.
fn restyle(a: &Value, body: &mut TextBody) -> Result<()> {
    let patch = style(a)?;
    for p in &mut body.paragraphs {
        paragraph(a, p)?;
        for run in &mut p.runs {
            let s = &mut run.style;
            s.bold = patch.bold.or(s.bold);
            s.italic = patch.italic.or(s.italic);
            s.size_100pt = patch.size_100pt.or(s.size_100pt);
            for (to, from) in [
                (&mut s.underline, &patch.underline),
                (&mut s.strike, &patch.strike),
                (&mut s.latin, &patch.latin),
                (&mut s.ea, &patch.ea),
            ] {
                if from.is_some() {
                    to.clone_from(from)
                }
            }
            if let Some(f) = &patch.fill {
                s.fill = Some(f.clone());
            }
        }
    }
    Ok(())
}

fn body(a: &Value) -> Result<TextBody> {
    let style = style(a)?;
    let mut paragraphs = vec![];
    for line in get::<String>(a, "text")?.split('\n') {
        let mut p = TextParagraph {
            runs: vec![TextRun {
                text: line.into(),
                style: style.clone(),
                ..Default::default()
            }],
            ..Default::default()
        };
        paragraph(a, &mut p)?;
        paragraphs.push(p);
    }
    Ok(TextBody {
        paragraphs,
        ..Default::default()
    })
}

const DASHES: &str =
    "solid dot dash lgDash dashDot lgDashDot lgDashDotDot sysDash sysDot sysDashDot sysDashDotDot";

/// Apply the outline color from `color_key`, `line_width_pt`, `dash`, `head_end` and `tail_end`.
fn line(a: &Value, color_key: &str, line: &mut Option<Box<LineSpec>>) -> Result<()> {
    let keys = [color_key, "line_width_pt", "dash", "head_end", "tail_end"];
    if keys.iter().all(|k| a.get(k).is_none()) {
        return Ok(());
    }
    let l = line.get_or_insert_with(|| {
        Box::new(LineSpec {
            fill: FillSpec::Solid(ColorSpec::Srgb([0; 3], vec![])),
            width_emu: Some(12700),
            ..Default::default()
        })
    });
    if let Some(c) = a[color_key].as_str() {
        l.fill = fill(c)?
    }
    if let Some(pt) = a["line_width_pt"].as_f64() {
        l.width_emu = Some((pt * 12700.).round() as i64)
    }
    if let Some(d) = a["dash"].as_str() {
        // lg-dash-dot becomes lgDashDot.
        let mut words = d.split('-');
        let name = words.next().unwrap_or_default().to_owned()
            + &words
                .map(|w| {
                    w.get(..1).unwrap_or_default().to_uppercase() + w.get(1..).unwrap_or_default()
                })
                .collect::<String>();
        if !DASHES.split(' ').any(|x| x == name) {
            return Err(bad(format!("unknown dash: {d}")));
        }
        l.dash = Some(name)
    }
    for (key, end) in [("head_end", &mut l.head), ("tail_end", &mut l.tail)] {
        if let Some(kind) = a[key].as_str() {
            if !["none", "triangle", "stealth", "diamond", "oval", "arrow"].contains(&kind) {
                return Err(bad(format!("unknown {key}: {kind}")));
            }
            *end = (kind != "none").then(|| LineEndSpec {
                kind: kind.into(),
                width: None,
                length: None,
            });
        }
    }
    Ok(())
}

/// A PNG fallback for an SVG picture, sized to the frame's aspect ratio.
fn svg_fallback(svg: &[u8], frame: Option<Transform2D>) -> Result<Vec<u8>> {
    let (cx, cy) = frame.map_or((1, 1), |t| (t.ext_cx.max(1), t.ext_cy.max(1)));
    let px = |v: i64| ((v as f64 * 1024. / cx.max(cy) as f64).round() as u32).clamp(64, 1024);
    crate::render::svg_to_png_bytes(svg, px(cx), px(cy))
        .map_err(|e| bad(format!("SVG fallback: {e}")))
}

fn transform(a: &Value, base: Option<Transform2D>) -> Result<Transform2D> {
    let mut t = json!(base.unwrap_or(Transform2D {
        ext_cx: 3_000_000,
        ext_cy: 1_000_000,
        ..Default::default()
    }));
    if let Some(props) = a["xfrm"].as_object() {
        t.as_object_mut().unwrap().extend(props.clone())
    }
    serde_json::from_value(t).map_err(bad)
}

fn find(shapes: Vec<ShapeNode>, id: u32) -> Option<ShapeNode> {
    for s in shapes {
        if s.id == id {
            return Some(s);
        }
        if let ShapeKind::Group { children, .. } = s.kind {
            if let Some(s) = find(children, id) {
                return Some(s);
            }
        }
    }
    None
}

fn shape(scope: &PathScope, deck: &PptxDeck, action: &str, a: &Value) -> Result<PptxEdit> {
    use PptxEdit::*;
    let slide_id = get(a, "slide_id")?;
    let id = || get::<u32>(a, "shape_id");
    let existing = || find(deck.shapes(slide_id)?, id()?).ok_or_else(|| bad("shape not found"));
    let xfrm = || transform(a, None);
    Ok(match action {
        "move" => {
            if a["xfrm"].is_null() {
                return Err(bad("missing xfrm"));
            }
            let s = existing()?;
            MoveResizeRotateShape {
                slide_id,
                shape_id: s.id,
                xfrm: transform(a, s.raw_xfrm.or(s.effective_xfrm))?,
            }
        }
        "z-order" => ReorderShapeZ {
            slide_id,
            shape_id: id()?,
            index: get(a, "index")?,
        },
        "delete" => DeleteShape {
            slide_id,
            shape_id: id()?,
        },
        "group" => GroupShapes {
            slide_id,
            shape_ids: get(a, "shape_ids")?,
        },
        "ungroup" => UngroupShapes {
            slide_id,
            shape_id: id()?,
        },
        "lock" => {
            let s = existing()?;
            let on = a["lock"].as_bool().unwrap_or(true);
            SetShapeLock {
                slide_id,
                shape_id: s.id,
                lock: ShapeLock {
                    no_move: on,
                    no_resize: on,
                    no_rot: on,
                    ..s.locks
                },
            }
        }
        "smartart-text" => UpdateSmartArtText {
            slide_id,
            shape_id: id()?,
            model_id: get(a, "model_id")?,
            text: get(a, "text")?,
        },
        "media" => {
            let raw = get::<String>(a, "media_path")?;
            let bytes = read_bounded(&scope.resolve(&raw)?, 256 * 1024 * 1024)?;
            let name = Path::new(&raw)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned());
            let ext = Path::new(&raw).extension().and_then(|e| e.to_str());
            let (kind, mime) = match sniff_media(&bytes) {
                Some(f) => (f.kind, f.mime),
                None => match ext.and_then(mime_for) {
                    Some(m) if m.starts_with("audio/") => (MediaKind::Audio, m),
                    Some(m) if m.starts_with("video/") => (MediaKind::Video, m),
                    _ => return Err(bad("media_path is not audio or video")),
                },
            };
            let poster = match a["picture_path"].as_str() {
                Some(raw) => read_bounded(&scope.resolve(raw)?, 64 * 1024 * 1024)?,
                None => svg_fallback(
                    br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 9"><rect width="16" height="9" fill="#333"/><path d="M6.5 2.5v4l3.5-2z" fill="#fff"/></svg>"##,
                    Some(xfrm()?),
                )?,
            };
            AddMedia {
                slide_id,
                xfrm: xfrm()?,
                media: MediaInput {
                    kind,
                    bytes,
                    mime: Some(mime.into()),
                    poster,
                    name,
                },
            }
        }
        "picture" => {
            let old = get::<Option<u32>>(a, "shape_id")?
                .map(|_| existing())
                .transpose()?;
            let frame = match &old {
                Some(s) if a.get("xfrm").is_none() => s.raw_xfrm.or(s.effective_xfrm),
                _ => Some(xfrm()?),
            };
            let (bytes, svg_bytes) = match a["picture_path"].as_str() {
                Some(raw) => {
                    let path = scope.resolve(raw)?;
                    let bytes = read_bounded(&path, 64 * 1024 * 1024)?;
                    let svg = path
                        .extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("svg"))
                        || sniff_image(&bytes).is_some_and(|i| i.mime == "image/svg+xml");
                    if svg {
                        (Some(svg_fallback(&bytes, frame)?), Some(bytes))
                    } else {
                        (Some(bytes), None)
                    }
                }
                None => (None, None),
            };
            let crop = a
                .get("crop")
                .map(|c| -> Result<CropRect> {
                    let side = |k| get::<Option<i32>>(c, k).map(Option::unwrap_or_default);
                    Ok(CropRect {
                        left: side("left")?,
                        top: side("top")?,
                        right: side("right")?,
                        bottom: side("bottom")?,
                    })
                })
                .transpose()?;
            let effects = |mut e: PictureEffects| {
                if let Some(g) = a["grayscale"].as_bool() {
                    e.grayscale = g
                }
                if let Some(o) = a["opacity"].as_f64() {
                    e.alpha_mod_fix = (o < 1.).then(|| (o * 100_000.).round() as i32)
                }
                e
            };
            match old {
                Some(s) => {
                    let ShapeKind::Picture { effects: e, .. } = s.kind else {
                        return Err(bad("shape is not a picture"));
                    };
                    UpdatePicture {
                        slide_id,
                        shape_id: s.id,
                        bytes,
                        svg_bytes,
                        crop,
                        alt_title: get(a, "alt_title")?,
                        alt_desc: get(a, "alt_desc")?,
                        effects: (a.get("grayscale").is_some() || a.get("opacity").is_some())
                            .then(|| effects(e)),
                    }
                }
                None => AddPicture {
                    slide_id,
                    bytes: bytes.ok_or_else(|| bad("missing picture_path"))?,
                    svg_bytes,
                    xfrm: xfrm()?,
                    alt_title: get(a, "alt_title")?,
                    alt_desc: get(a, "alt_desc")?,
                    crop,
                    effects: effects(Default::default()),
                },
            }
        }
        _ => {
            let mut s =
                if action == "update" || (action == "connector" && a.get("shape_id").is_some()) {
                    existing()?
                } else {
                    let kind = if action == "connector" {
                        ShapeKind::Connector {
                            geom: None,
                            line: Some(Box::new(bitefoundry_pptx::LineSpec {
                                fill: fill(a["color"].as_str().unwrap_or("000000"))?,
                                width_emu: Some(12700),
                                ..Default::default()
                            })),
                            start_cxn: None,
                            end_cxn: None,
                        }
                    } else {
                        ShapeKind::Shape {
                            geom: None,
                            fill: FillSpec::None,
                            line: None,
                            effects: Default::default(),
                            text: None,
                        }
                    };
                    ShapeNode {
                        id: 0,
                        name: "Shape".into(),
                        alt_desc: None,
                        alt_title: None,
                        placeholder: None,
                        raw_xfrm: Some(xfrm()?),
                        effective_xfrm: None,
                        xml_span: Default::default(),
                        style: None,
                        locks: Default::default(),
                        kind,
                    }
                };
            if let Some(v) = a["name"].as_str() {
                s.name = v.into()
            }
            if let Some(v) = a["alt_title"].as_str() {
                s.alt_title = Some(v.into())
            }
            if let Some(v) = a["alt_desc"].as_str() {
                s.alt_desc = Some(v.into())
            }
            if a.get("xfrm").is_some() {
                s.raw_xfrm = Some(transform(a, s.raw_xfrm.or(s.effective_xfrm))?)
            }
            if let ShapeKind::Shape {
                geom,
                fill: f,
                text,
                line: outline,
                ..
            } = &mut s.kind
            {
                line(a, "line_color", outline)?;
                if action == "add" || a.get("preset").is_some() {
                    *geom = Some(ShapeGeom::Preset {
                        name: a["preset"].as_str().unwrap_or("rect").into(),
                        av_lst: vec![],
                    })
                }
                if let Some(v) = a["fill"].as_str() {
                    *f = fill(v)?
                }
                if a.get("text").is_some() {
                    *text = Some(Box::new(body(a)?))
                } else if let Some(body) = text {
                    restyle(a, body)?
                }
            }
            if let ShapeKind::Connector { line: outline, .. } = &mut s.kind {
                let key = if a.get("line_color").is_some() {
                    "line_color"
                } else {
                    "color"
                };
                line(a, key, outline)?;
            }
            if action == "connector" {
                let ShapeKind::Connector {
                    start_cxn, end_cxn, ..
                } = &mut s.kind
                else {
                    return Err(bad("expected a connector"));
                };
                let connection = |key: &str, site: &str| {
                    a[key]
                        .as_u64()
                        .map(|id| (id as u32, a[site].as_u64().unwrap_or(0) as u32))
                };
                *start_cxn = connection("start_id", "start_site");
                *end_cxn = connection("end_id", "end_site");
            }
            let shape = Box::new(s);
            match action {
                "add" => AddShape { slide_id, shape },
                "connector" if a.get("shape_id").is_none() => AddConnector { slide_id, shape },
                _ if matches!(shape.kind, ShapeKind::Connector { .. }) => {
                    UpdateConnector { slide_id, shape }
                }
                _ => UpdateShape { slide_id, shape },
            }
        }
    })
}

fn frame_transform(
    deck: &PptxDeck,
    slide_id: u32,
    shape_id: Option<u32>,
    a: &Value,
) -> Result<Transform2D> {
    let base = if let Some(id) = shape_id {
        let s = find(deck.shapes(slide_id)?, id).ok_or_else(|| bad("shape not found"))?;
        s.raw_xfrm.or(s.effective_xfrm)
    } else {
        None
    };
    transform(a, base)
}

fn chart_kind(name: &str) -> Result<ChartKind> {
    use ChartKind::*;
    const KINDS: [ChartKind; 21] = [
        Col, Bar, Line, Area, Pie, Doughnut, Scatter, Bubble, Radar, Stock, OfPie, Bar3D, Line3D,
        Area3D, Pie3D, Waterfall, Treemap, Sunburst, Funnel, Histogram, BoxWhisker,
    ];
    super::schemas::CHART_KINDS
        .split_whitespace()
        .position(|k| k == name)
        .map(|i| KINDS[i])
        .ok_or_else(|| bad(format!("unknown chart kind: {name}")))
}

fn chart(deck: &PptxDeck, action: &str, a: &Value) -> Result<PptxEdit> {
    let slide_id = get(a, "slide_id")?;
    if action == "delete" {
        return Ok(PptxEdit::DeleteChart {
            slide_id,
            shape_id: get(a, "shape_id")?,
        });
    }
    let shape_id: Option<u32> = get(a, "shape_id")?;
    let kind = a["kind"].as_str().map(chart_kind).transpose()?;
    let grouping = a["grouping"].as_str().map(|g| match g {
        "clustered" => ChartGrouping::Clustered,
        "stacked" => ChartGrouping::Stacked,
        "percent-stacked" => ChartGrouping::PercentStacked,
        _ => ChartGrouping::Standard,
    });
    let mut payload = ChartEditPayload {
        kind,
        grouping,
        title: get(a, "title")?,
        style: get(a, "style")?,
        legend: a["legend"].as_str().map(|p| ChartLegendSpec {
            position: (p != "none").then(|| p.into()),
            overlay: false,
            delete: p == "none",
        }),
        data_labels: a["data_labels"].as_bool().map(|on| ChartDataLabelSpec {
            show_value: on,
            delete: !on,
            ..Default::default()
        }),
        ..Default::default()
    };
    if let Some(rows) = a["series"].as_array() {
        let old = if let Some(id) = shape_id {
            Some(
                deck.charts(slide_id)?
                    .into_iter()
                    .find(|c| c.shape_id == id)
                    .ok_or_else(|| bad("chart not found"))?,
            )
        } else {
            None
        };
        let actual = kind
            .or_else(|| old.as_ref().map(|c| c.kind))
            .unwrap_or(ChartKind::Col);
        let mut series = vec![];
        for r in rows {
            let data = ChartSeriesData {
                name: get(r, "name")?,
                values: get(r, "values")?,
                categories: get::<Option<_>>(r, "categories")?.unwrap_or_default(),
                x_values: get::<Option<_>>(r, "x_values")?.unwrap_or_default(),
                bubble_sizes: get::<Option<_>>(r, "bubble_sizes")?.unwrap_or_default(),
                color: r["color"].as_str().map(color).transpose()?,
                ..Default::default()
            };
            let xy = matches!(actual, ChartKind::Scatter | ChartKind::Bubble);
            if xy && !data.categories.is_empty() || !xy && !data.x_values.is_empty() {
                return Err(bad(
                    "use x_values for scatter and bubble, categories otherwise",
                ));
            }
            if actual != ChartKind::Bubble && !data.bubble_sizes.is_empty() {
                return Err(bad("bubble_sizes need a bubble chart"));
            }
            series.push(data)
        }
        payload.workbook_bytes = Some(ops::chart_workbook(deck, old.as_ref(), actual, &series)?);
        payload.series = Some(series);
    }
    let xfrm = if shape_id.is_none() || a.get("xfrm").is_some() {
        Some(frame_transform(deck, slide_id, shape_id, a)?)
    } else {
        None
    };
    Ok(PptxEdit::UpsertChart {
        slide_id,
        shape_id,
        xfrm,
        payload: Box::new(payload),
    })
}

fn align(deck: &PptxDeck, a: &Value) -> Result<Vec<PptxEdit>> {
    let slide_id = get(a, "slide_id")?;
    let action = a["action"].as_str().unwrap();
    let horizontal = matches!(action, "left" | "center" | "right" | "distribute-h" | "h");
    let mut ids = get::<Vec<u32>>(a, "shape_ids")?;
    ids.sort_unstable();
    ids.dedup();
    if ids.len() < 2 {
        return Err(bad("select at least two shapes"));
    }
    let shapes = deck.shapes(slide_id)?;
    let mut items = Vec::new();
    for id in ids {
        let t = shapes
            .iter()
            .find(|s| s.id == id)
            .and_then(|s| s.raw_xfrm.or(s.effective_xfrm))
            .ok_or_else(|| bad(format!("missing top-level shape bounds for {id}")))?;
        let (start, size) = if horizontal {
            (t.off_x, t.ext_cx)
        } else {
            (t.off_y, t.ext_cy)
        };
        items.push((i128::from(start), i128::from(size), id, t));
    }
    items.sort_by_key(|s| s.0);
    let first = items[0].0;
    let last = items.iter().map(|s| s.0 + s.1).max().unwrap();
    let gaps = (items.len() - 1) as i128;
    let space = last - first - items.iter().map(|s| s.1).sum::<i128>();
    let mut cursor = first;
    let mut edits = vec![];
    for (i, (_, size, shape_id, mut xfrm)) in items.into_iter().enumerate() {
        let position = match action {
            "left" | "top" => first,
            "center" | "middle" => first + (last - first - size) / 2,
            "right" | "bottom" => last - size,
            _ => cursor + space * i as i128 / gaps,
        };
        cursor += size;
        let position = i64::try_from(position).map_err(bad)?;
        if horizontal {
            xfrm.off_x = position
        } else {
            xfrm.off_y = position
        }
        edits.push(PptxEdit::MoveResizeRotateShape {
            slide_id,
            shape_id,
            xfrm,
        });
    }
    Ok(edits)
}

fn table(deck: &PptxDeck, action: &str, a: &Value) -> Result<PptxEdit> {
    let slide_id = get(a, "slide_id")?;
    let shape_id: Option<u32> = get(a, "shape_id")?;
    let xfrm = frame_transform(deck, slide_id, shape_id, a)?;
    let table = if matches!(action, "" | "set") {
        let rows: Vec<Vec<String>> = get(a, "rows")?;
        let cols = rows.first().map_or(0, Vec::len);
        if cols == 0 || rows.iter().any(|r| r.len() != cols) {
            return Err(bad("expected a non-empty rectangular table"));
        }
        let width = xfrm.ext_cx / cols as i64;
        let height = xfrm.ext_cy / rows.len() as i64;
        let mut table = TableData {
            cols_emu: vec![width; cols],
            ..Default::default()
        };
        for row in rows {
            let mut cells = vec![];
            for text in row {
                cells.push(TableCell {
                    text: body(&json!({"text":text}))?,
                    ..Default::default()
                });
            }
            table.rows.push(TableRow {
                height_emu: height,
                cells,
            });
        }
        table
    } else {
        let mut t = deck
            .tables(slide_id)?
            .into_iter()
            .find(|(id, _)| Some(*id) == shape_id)
            .ok_or_else(|| bad("table shape_id not found"))?
            .1;
        let row = || get::<usize>(a, "row");
        let col = || get::<usize>(a, "col");
        let index = || get(a, "index");
        match action {
            "insert-row" => tables::insert_row(&mut t, index()?, 500_000)?,
            "delete-row" => tables::delete_row(&mut t, index()?)?,
            "insert-col" => tables::insert_col(&mut t, index()?, 1_000_000)?,
            "delete-col" => tables::delete_col(&mut t, index()?)?,
            "merge" => tables::merge_cells(
                &mut t,
                row()?,
                col()?,
                get(a, "row_span")?,
                get(a, "col_span")?,
            )?,
            "unmerge" => tables::unmerge_cells(&mut t, row()?, col()?)?,
            "set-cell" => {
                let col = col()?;
                t.rows
                    .get_mut(row()?)
                    .and_then(|r| r.cells.get_mut(col))
                    .ok_or_else(|| bad("cell out of bounds"))?
                    .text = body(a)?;
            }
            "style" => {}
            _ => return Err(bad("unknown table action")),
        }
        t
    };
    let mut table = table;
    table_style(a, &mut table)?;
    Ok(PptxEdit::SetTable {
        slide_id,
        shape_id,
        xfrm: Some(xfrm),
        table,
    })
}

/// Table options, then cell styles for the cells in `row` and `col`, or all cells.
fn table_style(a: &Value, t: &mut TableData) -> Result<()> {
    if let Some(v) = a["style_id"].as_str() {
        t.style_id = Some(v.into())
    }
    if let Some(v) = a["header_row"].as_bool() {
        t.first_row = v
    }
    if let Some(v) = a["band_rows"].as_bool() {
        t.band_row = v
    }
    let row: Option<usize> = get(a, "row")?;
    let col: Option<usize> = get(a, "col")?;
    if row.is_some_and(|r| r >= t.rows.len()) || col.is_some_and(|c| c >= t.cols_emu.len()) {
        return Err(bad("cell out of bounds"));
    }
    if let Some(h) = get::<Option<i64>>(a, "row_height_emu")? {
        for (i, r) in t.rows.iter_mut().enumerate() {
            if row.is_none_or(|n| n == i) {
                r.height_emu = h
            }
        }
    }
    if let Some(cx) = get::<Option<i64>>(a, "col_width_emu")? {
        for (i, w) in t.cols_emu.iter_mut().enumerate() {
            if col.is_none_or(|n| n == i) {
                *w = cx
            }
        }
    }
    let fill = a["fill"].as_str().map(fill).transpose()?;
    let anchor = a["valign"].as_str().map(|v| match v {
        "top" => TextAnchor::Top,
        "middle" => TextAnchor::Center,
        _ => TextAnchor::Bottom,
    });
    for (r, cells) in t.rows.iter_mut().enumerate() {
        for (c, cell) in cells.cells.iter_mut().enumerate() {
            if row.is_some_and(|n| n != r) || col.is_some_and(|n| n != c) {
                continue;
            }
            if let Some(f) = &fill {
                cell.fill = f.clone()
            }
            if anchor.is_some() {
                cell.anchor.clone_from(&anchor)
            }
            for p in &mut cell.text.paragraphs {
                paragraph(a, p)?
            }
            if a.get("line_color").is_some() || a.get("line_width_pt").is_some() {
                for side in ["lnL", "lnR", "lnT", "lnB"] {
                    let mut l = cell.borders.remove(side).map(Box::new);
                    line(a, "line_color", &mut l)?;
                    cell.borders.insert(side.into(), *l.unwrap());
                }
            }
        }
    }
    Ok(())
}

fn slide_size(preset: &str) -> Result<SlideSize> {
    let (cx_emu, cy_emu, kind) = match preset {
        "16:9" => (12_192_000, 6_858_000, None),
        "4:3" => (9_144_000, 6_858_000, Some("screen4x3")),
        "16:10" => (9_144_000, 5_715_000, Some("screen16x10")),
        "a4" => (9_906_000, 6_858_000, Some("A4")),
        "letter" => (9_144_000, 6_858_000, Some("letter")),
        size => {
            let (w, h) = size
                .split_once('x')
                .ok_or_else(|| bad("size preset: 16:9, 4:3, 16:10, a4, letter or WxH EMU"))?;
            (w.parse().map_err(bad)?, h.parse().map_err(bad)?, None)
        }
    };
    Ok(SlideSize {
        cx_emu,
        cy_emu,
        kind: kind.map(Into::into),
    })
}

/// Add an effect for `shape_id`, or edit or reorder the effect `ctn_id`.
fn animation(deck: &PptxDeck, a: &Value) -> Result<PptxEdit> {
    let slide_id = get(a, "slide_id")?;
    let existing = deck.slide_animations(slide_id)?;
    let ctn_id: Option<u32> = get(a, "ctn_id")?;
    let order: Option<usize> = get(a, "index")?;
    let mut node = match ctn_id {
        Some(id) => existing
            .into_iter()
            .find(|n| n.ctn_id == id)
            .ok_or_else(|| bad("animation ctn_id not found"))?,
        None => AnimationNode {
            order: existing.len(),
            duration_ms: 500,
            ..Default::default()
        },
    };
    let edits = ["preset", "trigger", "shape_id"]
        .iter()
        .any(|k| a.get(k).is_some());
    if let (Some(ctn_id), Some(order), false) = (ctn_id, order, edits) {
        return Ok(PptxEdit::ReorderAnimation {
            slide_id,
            ctn_id,
            order,
        });
    }
    if let Some(p) = a["preset"].as_str().or(ctn_id.is_none().then_some("fade")) {
        (node.class, node.preset_id) = match p {
            "fade" => (AnimationClass::Entrance, 10),
            "pulse" => (AnimationClass::Emphasis, 26),
            "fade-out" => (AnimationClass::Exit, 10),
            _ => return Err(bad(format!("unknown animation preset: {p}"))),
        };
        node.preset_subtype = 0;
    }
    if let Some(t) = a["trigger"].as_str() {
        node.trigger = match t {
            "with" => AnimationTrigger::WithPrev,
            "after" => AnimationTrigger::AfterPrev,
            _ => AnimationTrigger::OnClick,
        }
    }
    match get(a, "shape_id")? {
        Some(id) => node.target_shape_id = id,
        None if ctn_id.is_none() => return Err(bad("missing shape_id")),
        None => {}
    }
    node.order = order.unwrap_or(node.order);
    Ok(PptxEdit::UpsertAnimation {
        slide_id,
        animation: node,
    })
}

fn plan(
    scope: &PathScope,
    deck: &PptxDeck,
    name: &str,
    a: &Value,
    confirmed: bool,
) -> Result<PptxEdit> {
    use PptxEdit::*;
    let action = a["action"].as_str().unwrap_or_default();
    let slide = || get::<u32>(a, "slide_id");
    let shape_id = || get::<u32>(a, "shape_id");
    let index = || {
        a["index"]
            .as_u64()
            .map_or(deck.slides().len(), |n| n as usize)
    };
    Ok(match (name, action) {
        ("slide", "add") => {
            let layout_part = if let Some(v) = a["layout_part"].as_str() {
                v.into()
            } else {
                deck.layouts()
                    .iter()
                    .find(|l| l.kind.as_deref() == Some("blank"))
                    .or_else(|| deck.layouts().first())
                    .ok_or_else(|| bad("deck has no layout"))?
                    .part_path
                    .clone()
            };
            AddSlide {
                index: index(),
                layout_part,
            }
        }
        ("slide", "duplicate") => DuplicateSlide {
            slide_id: slide()?,
            index: index(),
        },
        ("slide", "delete") => {
            let slide_id = slide()?;
            if !confirmed
                && a["confirm"] != true
                && (!deck.shapes(slide_id)?.is_empty()
                    || deck
                        .notes(slide_id)?
                        .is_some_and(|n| !plain(&n.body).trim().is_empty())
                    || !deck.comments(slide_id)?.is_empty())
            {
                return Err(bad("deleting a non-empty slide requires confirm: true"));
            }
            DeleteSlide { slide_id }
        }
        ("slide", "reorder") => ReorderSlide {
            slide_id: slide()?,
            index: get(a, "index")?,
        },
        ("slide", "hidden") => SetSlideHidden {
            slide_id: slide()?,
            hidden: get(a, "hidden")?,
        },
        ("slide", "background") => SetSlideBackground {
            slide_id: slide()?,
            fill: fill(&get::<String>(a, "fill")?)?,
        },
        ("slide", "layout") => SetSlideLayout {
            slide_id: slide()?,
            layout_part: get(a, "layout_part")?,
        },
        ("slide", "size") => SetSlideSize(slide_size(&get::<String>(a, "preset")?)?),
        ("slide", "header-footer") => {
            let slide_id = get(a, "slide_id")?;
            let mut spec = deck.header_footer(slide_id)?;
            if let Some(v) = get::<Option<String>>(a, "footer")? {
                spec.ftr = !v.is_empty();
                spec.ftr_text = spec.ftr.then_some(v);
            }
            if let Some(v) = get::<Option<String>>(a, "date")? {
                spec.dt = !v.is_empty();
                spec.dt_text = spec.dt.then_some(v);
            }
            if let Some(v) = a["slide_number"].as_bool() {
                spec.sld_num = v
            }
            SetHeaderFooter { slide_id, spec }
        }
        ("slide", "animation") => return animation(deck, a),
        ("slide", "delete-animation") => DeleteAnimation {
            slide_id: slide()?,
            ctn_id: get(a, "ctn_id")?,
        },
        ("slide", "master") => UpdateMasterLayout {
            part: get(a, "layout_part")?,
            name: get(a, "name")?,
            background: a["fill"].as_str().map(fill).transpose()?,
            shapes: vec![],
        },
        ("slide", "transition") | ("transition", _) => SetTransition {
            slide_id: slide()?,
            transition: get(a, "transition")?,
        },
        ("group", _) => return shape(scope, deck, action, a),
        ("connector" | "picture", _) => return shape(scope, deck, name, a),
        ("table", _) => return table(deck, action, a),
        ("comment", "add") => AddComment {
            slide_id: slide()?,
            author: get(a, "author")?,
            text: get(a, "text")?,
            anchor: get::<Option<u32>>(a, "shape_id")?
                .map_or(CommentAnchor::Slide, CommentAnchor::Shape),
        },
        ("comment", "reply") => ReplyComment {
            slide_id: slide()?,
            id: get(a, "id")?,
            author: get(a, "author")?,
            text: get(a, "text")?,
        },
        ("comment", "resolve") => ResolveComment {
            slide_id: slide()?,
            id: get(a, "id")?,
            resolved: a["resolved"].as_bool().unwrap_or(true),
        },
        ("comment", "edit") => EditComment {
            slide_id: slide()?,
            id: get(a, "id")?,
            text: get(a, "text")?,
        },
        ("comment", "delete") => DeleteComment {
            slide_id: slide()?,
            id: get(a, "id")?,
        },
        ("section", "upsert") => UpsertSection(SectionInfo {
            id: get(a, "id")?,
            name: get(a, "name")?,
            slide_ids: get(a, "slide_ids")?,
        }),
        ("section", "delete") => DeleteSection { id: get(a, "id")? },
        ("theme", _) => ApplyTheme {
            master_part: get(a, "master_part")?,
            theme_xml: get(a, "theme_xml")?,
        },
        ("sanitize", _) => Sanitize {
            doc_props: a["doc_props"] == true,
            thumbnail: a["thumbnail"] == true,
            comments: a["comments"] == true,
            notes: a["notes"] == true,
            hidden_slides: a["hidden_slides"] == true,
        },
        ("shape", _) => return shape(scope, deck, action, a),
        ("chart", _) => return chart(deck, action, a),
        ("text", "set") => {
            let (slide_id, shape_id) = (slide()?, shape_id()?);
            let text = if a.get("text").is_some() {
                body(a)?
            } else {
                let shape =
                    find(deck.shapes(slide_id)?, shape_id).ok_or_else(|| bad("shape not found"))?;
                let ShapeKind::Shape {
                    text: Some(text), ..
                } = shape.kind
                else {
                    return Err(bad("shape has no text to restyle"));
                };
                let mut text = *text;
                restyle(a, &mut text)?;
                text
            };
            SetText {
                slide_id,
                shape_id,
                text,
            }
        }
        ("text", "replace") | ("replace", _) => ReplaceText {
            find: get(a, "find")?,
            replace: get(a, "replace")?,
        },
        ("text", "hyperlink") | ("hyperlink", _) => {
            let action = match (get(a, "url")?, get(a, "target_slide_id")?) {
                (Some(url), None) => Some(HyperlinkAction::External(url)),
                (None, Some(target_slide_id)) => Some(HyperlinkAction::SlideJump {
                    rel_id: String::new(),
                    target_slide_id,
                }),
                (None, None) => None,
                _ => return Err(bad("choose url or target_slide_id")),
            };
            SetHyperlink {
                slide_id: slide()?,
                shape_id: shape_id()?,
                paragraph: a["paragraph"].as_u64().unwrap_or(0) as usize,
                run: a["run"].as_u64().unwrap_or(0) as usize,
                action,
            }
        }
        ("notes", "set") => SetNotes {
            slide_id: slide()?,
            body: body(a)?,
        },
        ("notes", "clear") => ClearNotes { slide_id: slide()? },
        ("fill", _) => FillTemplate {
            values: a["values"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| Ok((get(v, "key")?, get(v, "value")?)))
                .collect::<Result<_>>()?,
        },
        _ => return Err(bad("unknown edit")),
    })
}

/// Edits and the index in `edits` of the op each comes from.
type Batch = [(usize, PptxEdit)];

/// The engine edit of a `raw-set` or `add-part` op that follows `batch`, where
/// `attr_value_from_op` counts edits instead of ops.
fn raw_edit(op: &str, a: &Value, batch: &Batch) -> Result<PptxEdit> {
    if op == "add-part" {
        let bytes = STANDARD.decode(get::<String>(a, "bytes_base64")?);
        return Ok(PptxEdit::AddPart(AddPart {
            parent_part: get(a, "parent_part")?,
            part_path: get(a, "part_path")?,
            content_type: get(a, "content_type")?,
            rel_type: get(a, "rel_type")?,
            bytes: bytes.map_err(|e| bad(format!("bytes_base64: {e}")))?,
        }));
    }
    let mut raw: RawSet = serde_json::from_value(a.clone()).map_err(bad)?;
    if let Some(from) = raw.attr_value_from_op {
        let added = |(op, e): &(usize, _)| *op == from && matches!(e, PptxEdit::AddPart(_));
        let why = || {
            bad(format!(
                "attr_value_from_op {from} is not an earlier add_part"
            ))
        };
        raw.attr_value_from_op = Some(batch.iter().position(added).ok_or_else(why)?);
    }
    Ok(PptxEdit::RawSet(raw))
}

/// The edit since which the first slide list entry that leads to no slide after `edits` has been
/// broken. The engine words that failure alike for every such entry and refuses the batch, but it
/// reads only the first slide list: with an empty one put before it, the batch passes and shows
/// every entry and relationship as the edits left them.
fn broken_entry_since(deck: &PptxDeck, edits: &[PptxEdit], opts: &EditOptions) -> Option<usize> {
    let main = deck.main_part();
    let broken = |count: usize| -> Option<Vec<Option<String>>> {
        let list = "/p:presentation/p:sldIdLst";
        let mut raw = RawSet::new(main, list, RawAction::InsertBefore);
        raw.xml_fragment = Some("<p:sldIdLst/>".into());
        let asked = [&edits[..count], &[PptxEdit::RawSet(raw)]].concat();
        let (patch, _) = deck.apply_edits(&asked, opts).ok()?;
        let package = deck.package().apply_patch_in_memory(&patch).ok()?;
        let w = WorkingParts::new(&package);
        let rels = w.read_rels(main).ok()?;
        let leads = |entry: &Element| {
            let id = entry.attr_ns(NS_REL, "id").unwrap_or_default();
            rels.iter().any(|r| {
                (r.id == id && r.rel_type == REL_SLIDE && !r.is_external())
                    && w.has_part(&resolve_part(main, &r.target))
            })
        };
        let root = xml_util::parse(&w.read_utf8(main).ok()?).ok()?;
        let lists = root.children.iter().filter(|e| e.is(NS_PML, "sldIdLst"));
        let entries = lists.flat_map(|l| l.children.iter().filter(|e| e.is(NS_PML, "sldId")));
        let lost = entries.filter(|e| !leads(e));
        Some(lost.map(|e| e.attr("id").map(str::to_owned)).collect())
    };
    let first = broken(edits.len())?.into_iter().next()?;
    let since = (1..=edits.len())
        .rev()
        .take_while(|n| broken(*n).is_some_and(|ids| ids.contains(&first)))
        .last()?;
    Some(since - 1)
}

/// Applies `batch` as one engine batch, which is what ties `attr_value_from_op` to its part.
/// It replaces the shorter batch `applied` says is the latest step of `session`. On failure
/// `failed` gets the index of the op.
fn run_batch(
    session: &mut DeckSession,
    batch: &Batch,
    applied: &mut bool,
    opts: &EditOptions,
    failed: &mut Option<usize>,
) -> Result<()> {
    if std::mem::take(applied) {
        session.undo()?;
    }
    let edits: Vec<_> = batch.iter().map(|(_, e)| e.clone()).collect();
    let error = match session.apply_edits(&edits, opts) {
        Ok(changed) => {
            *applied = changed;
            return Ok(());
        }
        Err(e) => e,
    };
    // The engine does not tell the edit. A later edit may repair what an earlier one broke, so it
    // is the first to fail this way after the longest batch that passes.
    let message = error.to_string();
    let mut last = edits.len() - 1;
    for n in (1..edits.len()).rev() {
        match session.deck().apply_edits(&edits[..n], opts) {
            Ok(_) => break,
            Err(e) if e.to_string() == message => last = n - 1,
            Err(_) => {}
        }
    }
    if matches!(error, OpsError::NotFound(_)) {
        last = broken_entry_since(session.deck(), &edits, opts).unwrap_or(last);
    }
    *failed = Some(batch[last].0);
    if let PptxEdit::RawSet(RawSet {
        attr_value_from_op: Some(from),
        ..
    }) = &edits[last]
    {
        let counted = format!("edit {last} (0-based): attr_value_from_op {from} ");
        if message.contains(&counted) {
            let named = format!("attr_value_from_op {} ", batch[*from].0);
            return Err(bad(message.replace(&counted, &named)));
        }
    }
    Err(error)
}

/// The only slide of `deck` when it is still exactly the one a new deck starts with. Shapes,
/// background, transitions and visibility live in the slide part; layout, notes and comments in
/// its relationships. The layout and master it shows must be the original ones too, since imported
/// slides may use another layout.
fn untouched_blank_slide(deck: &PptxDeck) -> Result<Option<u32>> {
    let [slide] = deck.slides() else {
        return Ok(None);
    };
    let blank = PptxDeck::blank()?;
    let first = &blank.slides()[0];
    let part = &first.part_path;
    if slide.part_path != *part || !deck.sections().is_empty() || !deck.custom_shows().is_empty() {
        return Ok(None);
    }
    let mut parts = Vec::new();
    for part in [Some(part), first.layout_part.as_ref()]
        .into_iter()
        .flatten()
    {
        let (dir, file) = part.rsplit_once('/').unwrap_or_default();
        parts.extend([part.clone(), format!("{dir}/_rels/{file}.rels")]);
    }
    parts.extend(blank.masters().iter().map(|m| m.part_path.clone()));
    for part in &parts {
        let (old, new) = (deck.package(), blank.package());
        if !old.has_part(part)
            || old.read_part(part).map_err(bad)? != new.read_part(part).map_err(bad)?
        {
            return Ok(None);
        }
    }
    Ok(Some(slide.slide_id))
}

/// Runs a write op. `extras.failed` holds the index of the edit being applied until all are in.
pub fn run(
    scope: &PathScope,
    path: &Path,
    name: &str,
    a: &Value,
    extras: &mut Extras,
) -> Result<Value> {
    if matches!(name, "sanitize" | "print") && a["confirm"] != true {
        return Err(bad(format!("{name} requires confirm: true")));
    }
    if name == "index" {
        if !path.is_dir() {
            return Err(bad("index path must be a directory"));
        }
        let mut db = index::open_index_rw(&index::default_db_path())?;
        return Ok(json!(index::index_root(&mut db, path)?));
    }
    let mut session = if name == "new" || (name == "import-markdown" && !path.try_exists()?) {
        DeckSession::blank()?
    } else {
        DeckSession::open(path)?
    };
    if matches!(name, "export" | "print") {
        let options = ExportOptions {
            dpi: a["dpi"].as_u64().map_or(150, |n| n as u32),
            layout: get::<Option<_>>(a, "layout")?.unwrap_or_default(),
            slide_ids: get(a, "slide_ids")?,
            overwrite: a["overwrite"] == true,
            skip_hidden: a["skip_hidden"] == true,
            paper_size: get::<Option<_>>(a, "paper_size")?.unwrap_or_default(),
            landscape: a["landscape"] == true,
        };
        let deck = session.deck();
        if name == "print" {
            let pdf = export::print_deck_pdf(deck, &options)?;
            let mut out = json!({"printed":true});
            if !pdf.warnings.is_empty() {
                out["warnings"] = json!(pdf.warnings);
            }
            return Ok(out);
        }
        let out = a["output_path"]
            .as_str()
            .map(|s| scope.resolve(s))
            .transpose()?;
        if let Some(path) = &out {
            session.check_export_path(path)?;
        }
        let dest = || out.as_deref().ok_or_else(|| bad("missing output_path"));
        return match a["format"].as_str() {
            Some("pdf") => Ok(json!(export::export_pdf(deck, dest()?, &options)?)),
            Some("png") => {
                let mut images = Vec::new();
                let result = match extras.grid {
                    Some(grid) => {
                        let (result, png) =
                            export::export_contact_sheet(deck, dest()?, &options, grid)?;
                        images.push(png);
                        result
                    }
                    None => {
                        let images = extras.inline_image.then_some(&mut images);
                        export::export_pngs_with(deck, dest()?, &options, images)?
                    }
                };
                if extras.inline_image {
                    extras.images = images;
                }
                Ok(json!(result))
            }
            Some("html") => Ok(json!(export::export_html_deck(deck, dest()?, &options)?)),
            Some("svg") => Ok(json!(export::export_svg_slides(deck, dest()?, &options)?)),
            _ => Ok(json!(export::export_markdown(
                deck,
                out.as_deref(),
                &options
            )?)),
        };
    }
    let opts = EditOptions {
        strip_signatures: a["strip_signatures"] == true,
        strip_macros: a["strip_macros"] == true,
        force_unprotect: a["force_unprotect"] == true,
    };
    let plan_op = |deck: &PptxDeck, op: &str, item: &Value| -> Result<Vec<PptxEdit>> {
        let mut edits = match op {
            "align" => align(deck, item)?,
            "import-markdown" => {
                let markdown = match (item["markdown"].as_str(), item["markdown_path"].as_str()) {
                    (Some(text), None) => text.to_owned(),
                    (None, Some(raw)) => {
                        String::from_utf8(read_bounded(&scope.resolve(raw)?, 16 * 1024 * 1024)?)
                            .map_err(bad)?
                    }
                    _ => return Err(bad("choose markdown or markdown_path")),
                };
                let mut edits = export::import_markdown_edits(deck, &markdown)?;
                if let Some(slide_id) = untouched_blank_slide(deck)? {
                    edits.push(PptxEdit::DeleteSlide { slide_id });
                }
                edits
            }
            _ => vec![plan(scope, deck, op, item, a["confirm"] == true)?],
        };
        if op == "picture" && item.get("shape_id").is_some() && item.get("xfrm").is_some() {
            edits.push(shape(scope, deck, "move", item)?);
        }
        Ok(edits)
    };
    // The edits from the first raw op on, and whether `session` lacks the latest of them.
    let (mut batch, mut pending, mut applied) = (Vec::new(), false, false);
    if name == "edit" {
        for (i, item) in a["edits"].as_array().unwrap().iter().enumerate() {
            extras.failed = Some(i);
            let op = item["op"].as_str().unwrap();
            if matches!(op, "raw-set" | "add-part") {
                batch.push((i, raw_edit(op, item, &batch)?));
                pending = true;
                continue;
            }
            if std::mem::take(&mut pending) {
                run_batch(
                    &mut session,
                    &batch,
                    &mut applied,
                    &opts,
                    &mut extras.failed,
                )?;
            }
            let edits = plan_op(session.deck(), op, item)?;
            if batch.is_empty() {
                session.apply_edits(&edits, &opts)?;
            } else {
                batch.extend(edits.into_iter().map(|e| (i, e)));
                pending = true;
            }
        }
        if pending {
            run_batch(
                &mut session,
                &batch,
                &mut applied,
                &opts,
                &mut extras.failed,
            )?;
        }
    } else if name != "new" {
        extras.failed = Some(0);
        let edits = plan_op(session.deck(), name, a)?;
        session.apply_edits(&edits, &opts)?;
    }
    extras.failed = None;
    let added = if applied {
        session.last_added_parts().to_vec()
    } else {
        Vec::new()
    };
    let target = a["output_path"]
        .as_str()
        .unwrap_or(a["path"].as_str().unwrap());
    let dst = scope.resolve(target)?;
    if a.get("output_path").is_none() && dst != path {
        return Err(ops::OpsError::Conflict(
            "source path changed while editing".into(),
        ));
    }
    session.save_as(
        dst,
        SaveOptions {
            strip_signatures: opts.strip_signatures,
            strip_macros: opts.strip_macros,
            allow_macro_loss: a["allow_macro_loss"] == true,
            ..Default::default()
        },
    )?;
    // Saving may have stripped macro parts.
    let kept = |part: &AddedPart| -> Result<bool> {
        let saved = WorkingParts::new(session.deck().package());
        let rels = saved.read_rels(&part.parent_part)?;
        let mut targets = (rels.iter().filter(|r| r.id == part.rel_id))
            .map(|r| resolve_part(&part.parent_part, &r.target));
        Ok(saved.has_part(&part.part_path)
            && targets.any(|t| t.eq_ignore_ascii_case(&part.part_path)))
    };
    let mut added_parts = Vec::new();
    for part in &added {
        let adds = |e: &PptxEdit| match e {
            PptxEdit::AddPart(a) => {
                let path = a.part_path.trim_start_matches('/');
                path.eq_ignore_ascii_case(&part.part_path)
            }
            _ => false,
        };
        if kept(part)? {
            let op = batch.iter().rev().find(|(_, e)| adds(e)).map(|(i, _)| i);
            added_parts.push(json!({"op_index":op,"parent_part":part.parent_part,
                "part_path":part.part_path,"r_id":part.rel_id}));
        }
    }
    let mut out = json!({"saved":true,"slide_count":session.deck().slides().len()});
    if !added_parts.is_empty() {
        out["added_parts"] = json!(added_parts);
    }
    Ok(out)
}
