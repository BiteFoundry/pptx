use crate::{
    audit::plain,
    ops::{self, bad, PathScope, Result},
    session::{DeckSession, SaveOptions},
};
use bitefoundry_pptx::{
    ChartEditPayload, ChartGrouping, ChartKind, ChartSeriesData, ColorSpec, EditOptions, FillSpec,
    HyperlinkAction, PptxDeck, PptxEdit, ShapeGeom, ShapeKind, ShapeNode, TextBody, TextParagraph,
    TextRun, TextStyle, Transform2D,
};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::{fs, path::Path};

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

fn body(a: &Value) -> Result<TextBody> {
    let style = TextStyle {
        fill: a["color"].as_str().map(fill).transpose()?,
        size_100pt: a["size_pt"].as_f64().map(|v| (100. * v).round() as u32),
        bold: a["bold"].as_bool(),
        ..Default::default()
    };
    let paragraphs = get::<String>(a, "text")?
        .split('\n')
        .map(|line| TextParagraph {
            runs: vec![TextRun {
                text: line.into(),
                style: style.clone(),
                ..Default::default()
            }],
            ..Default::default()
        })
        .collect();
    Ok(TextBody {
        paragraphs,
        ..Default::default()
    })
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
        "picture" => {
            let path = scope.resolve(&get::<String>(a, "picture_path")?)?;
            let bytes = fs::read(path)?;
            if let Some(shape_id) = get(a, "shape_id")? {
                UpdatePicture {
                    slide_id,
                    shape_id,
                    bytes: Some(bytes),
                    crop: None,
                }
            } else {
                AddPicture {
                    slide_id,
                    bytes,
                    xfrm: xfrm()?,
                    alt_desc: get(a, "alt_desc")?,
                }
            }
        }
        _ => {
            let mut s = if action == "update" {
                existing()?
            } else {
                let kind = if action == "connector" {
                    let connection = |k: &str| a[k].as_u64().map(|id| (id as u32, 0));
                    ShapeKind::Connector {
                        geom: None,
                        line: Some(Box::new(bitefoundry_pptx::LineSpec {
                            fill: fill(a["color"].as_str().unwrap_or("000000"))?,
                            width_emu: Some(12700),
                            ..Default::default()
                        })),
                        start_cxn: connection("start_id"),
                        end_cxn: connection("end_id"),
                    }
                } else {
                    ShapeKind::Shape {
                        geom: None,
                        fill: FillSpec::None,
                        line: None,
                        shadow: None,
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
                ..
            } = &mut s.kind
            {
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
                }
            }
            let shape = Box::new(s);
            match action {
                "add" => AddShape { slide_id, shape },
                "connector" => AddConnector { slide_id, shape },
                _ if matches!(shape.kind, ShapeKind::Connector { .. }) => {
                    UpdateConnector { slide_id, shape }
                }
                _ => UpdateShape { slide_id, shape },
            }
        }
    })
}

fn chart(deck: &PptxDeck, action: &str, a: &Value) -> Result<PptxEdit> {
    let slide_id = get(a, "slide_id")?;
    if action == "delete" {
        return Ok(PptxEdit::DeleteChart {
            slide_id,
            shape_id: get(a, "shape_id")?,
        });
    }
    let shape_id = get(a, "shape_id")?;
    let kind = a["kind"].as_str().map(|k| match k {
        "bar" => ChartKind::Bar,
        "line" => ChartKind::Line,
        "area" => ChartKind::Area,
        "pie" => ChartKind::Pie,
        "doughnut" => ChartKind::Doughnut,
        "scatter" => ChartKind::Scatter,
        _ => ChartKind::Col,
    });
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
                color: r["color"].as_str().map(color).transpose()?,
            };
            if actual == ChartKind::Scatter && !data.categories.is_empty()
                || actual != ChartKind::Scatter && !data.x_values.is_empty()
            {
                return Err(bad("use x_values for scatter, categories otherwise"));
            }
            series.push(data)
        }
        payload.workbook_bytes = Some(ops::chart_workbook(deck, old.as_ref(), actual, &series)?);
        payload.series = Some(series);
    }
    let xfrm = if shape_id.is_none() || a.get("xfrm").is_some() {
        Some(transform(a, None)?)
    } else {
        None
    };
    Ok(PptxEdit::UpsertChart {
        slide_id,
        shape_id,
        xfrm,
        payload,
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
        ("slide", "transition") => SetTransition {
            slide_id: slide()?,
            transition: get(a, "transition")?,
        },
        ("shape", _) => return shape(scope, deck, action, a),
        ("chart", _) => return chart(deck, action, a),
        ("text", "set") => SetText {
            slide_id: slide()?,
            shape_id: shape_id()?,
            text: body(a)?,
        },
        ("text", "replace") => ReplaceText {
            find: get(a, "find")?,
            replace: get(a, "replace")?,
        },
        ("text", "hyperlink") => {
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

pub fn run(scope: &PathScope, path: &Path, name: &str, a: &Value) -> Result<Value> {
    let pending = |op: &str| {
        !matches!(
            op,
            "new" | "edit" | "slide" | "shape" | "text" | "notes" | "chart" | "fill"
        )
    };
    if pending(name)
        || a["edits"].as_array().is_some_and(|edits| {
            edits
                .iter()
                .any(|item| pending(item["op"].as_str().unwrap()))
        })
    {
        return Err(bad("pending Wave 3 implementation"));
    }
    let mut session = if name == "new" {
        DeckSession::blank()?
    } else {
        DeckSession::open(path)?
    };
    let opts = EditOptions {
        strip_signatures: a["strip_signatures"] == true,
        strip_macros: a["strip_macros"] == true,
        force_unprotect: a["force_unprotect"] == true,
    };
    let mut apply = |op: &str, item: &Value| -> Result<()> {
        let edit = plan(scope, session.deck(), op, item, a["confirm"] == true)?;
        session.apply_edits(&[edit], &opts)?;
        Ok(())
    };
    if name == "edit" {
        for item in a["edits"].as_array().unwrap() {
            apply(item["op"].as_str().unwrap(), item)?
        }
    } else if name != "new" {
        apply(name, a)?
    }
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
        },
    )?;
    Ok(json!({"saved":true,"slide_count":session.deck().slides().len()}))
}
