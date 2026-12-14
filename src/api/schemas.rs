use crate::ops::{bad, Result};
use bitefoundry_mcp::McpToolDef;
use serde_json::{json, Value};

#[derive(Clone, Copy, PartialEq)]
pub enum Method {
    Read,
    Write,
}
use Method::*;
pub struct Spec {
    pub name: &'static str,
    pub method: Method,
    pub description: &'static str,
    /// CLI names. A trailing question mark denotes an optional parameter.
    pub params: &'static str,
    pub actions: &'static str,
}

const fn spec(
    method: Method,
    name: &'static str,
    description: &'static str,
    params: &'static str,
    actions: &'static str,
) -> Spec {
    Spec {
        method,
        name,
        description,
        params,
        actions,
    }
}

pub const SPECS: &[Spec] = &[
    spec(Read, "info", "Inspect presentation size, layout count and protection.", "", ""),
    spec(Read, "outline", "List slides in order with IDs, titles and layout parts.", "offset?", ""),
    spec(Read, "get", "Read slide content by slide_id. Resume with next_offset and next_char_offset as offset and char_offset for large slide JSON fragments.", "slide-id? offset? char-offset?", ""),
    spec(Read, "find", "Find text in this deck.", "query case-sensitive? slide-id? offset? limit?", ""),
    spec(Read, "audit", "Check accessibility, placeholders, slide bounds, notes and contrast.", "", ""),
    spec(Read, "list-layouts", "List slide layouts and parts.", "", ""),
    spec(Read, "list-themes", "List themes and masters.", "", ""),
    spec(Read, "list-comments", "List slide comments and replies.", "slide-id?", ""),
    spec(Read, "list-charts", "List embedded charts.", "slide-id?", ""),
    spec(Read, "list-media", "List media parts.", "", ""),
    spec(Read, "list-sections", "List sections and slide IDs.", "", ""),
    spec(Read, "slide-preview", "Inspect slide dimensions, bounds and excerpts.", "slide-id dpi? offset? limit?", ""),
    spec(Read, "search", "Search indexed presentations under path.", "query offset? limit?", ""),
    spec(Write, "new", "Create a blank presentation with slide 256.", "", ""),
    spec(Write, "edit", "Apply internal edits atomically. Non-empty slide deletion requires confirm=true. Excludes print, export, index and sanitize.", "edits confirm?", ""),
    spec(Write, "slide", "Manage slides by slide_id. Indices start at zero. Deleting content requires confirm=true.", "slide-id? index? layout-part? hidden? fill? transition? confirm?", "add duplicate delete reorder hidden background layout transition"),
    spec(Write, "shape", "Edit shapes by ID. Transform coordinates are EMUs. Colors are hex RGB.", "slide-id shape-id? shape-ids? index? name? preset? text? fill? color? size-pt? bold? alt-desc? alt-title? xfrm? picture-path? start-id? end-id? start-site? end-site?", "add update move z-order delete group ungroup picture connector"),
    spec(Write, "text", "Set shape text, replace deck-wide, or link a run by zero-based paragraph and run.", "slide-id? shape-id? text? color? size-pt? bold? find? replace? url? target-slide-id? paragraph? run?", "set replace hyperlink"),
    spec(Write, "group", "Group shapes or ungroup one.", "slide-id shape-ids? shape-id?", "group ungroup"),
    spec(Write, "align", "Align or distribute selected shapes.", "slide-id shape-ids", "left center right top middle bottom distribute-h distribute-v h v"),
    spec(Write, "connector", "Connect shapes by ID.", "slide-id start-id end-id start-site? end-site? shape-id? xfrm? color?", ""),
    spec(Write, "picture", "Insert or replace a picture.", "slide-id picture-path shape-id? xfrm? alt-desc?", ""),
    spec(Write, "table", "Set string rows or edit a grid by zero-based index or row/col. Merge uses row_span and col_span.", "slide-id rows? shape-id? xfrm? index? row? col? row-span? col-span? text?", "set insert-row delete-row insert-col delete-col merge unmerge set-cell"),
    spec(Write, "chart", "Omit shape_id to create. Series update the embedded workbook. Scatter uses x_values.", "slide-id shape-id? xfrm? title? style? kind? grouping? series?", "upsert delete"),
    spec(Write, "notes", "Set or clear speaker notes.", "slide-id text?", "set clear"),
    spec(Write, "comment", "Manage comments and replies.", "slide-id id? author? text? shape-id? resolved?", "add reply resolve delete"),
    spec(Write, "hyperlink", "Link a run to a URL or slide. Omit both to clear.", "slide-id shape-id paragraph? run? url? target-slide-id?", ""),
    spec(Write, "section", "Manage slide sections.", "id name? slide-ids?", "upsert delete"),
    spec(Write, "transition", "Set slide transition or omit to clear.", "slide-id transition?", ""),
    spec(Write, "theme", "Apply theme XML to a master.", "master-part theme-xml", ""),
    spec(Write, "replace", "Replace text throughout the deck.", "find replace", ""),
    spec(Write, "fill", "Replace {{key}} placeholders using key/value pairs.", "values", ""),
    spec(Write, "sanitize", "Remove selected private data. Requires confirm=true.", "confirm doc-props? thumbnail? comments? notes? hidden-slides?", ""),
    spec(Write, "import-markdown", "Import slides from inline markdown or markdown_path.", "markdown? markdown-path?", ""),
    spec(Write, "export", "Export slides to PDF, PNG files or Markdown.", "format output-path? dpi? layout? slide-ids? overwrite?", ""),
    spec(Write, "print", "Print a temporary PDF. Requires confirm=true.", "confirm layout? slide-ids?", ""),
    spec(Write, "index", "Index presentations under path.", "", ""),
];

fn action(spec: &Spec) -> Option<&'static str> {
    (!spec.actions.is_empty()).then_some(if spec.name == "table" {
        "action?"
    } else {
        "action"
    })
}

pub fn fields(spec: &Spec) -> impl Iterator<Item = &'static str> {
    let save = if spec.method == Write && !matches!(spec.name, "new" | "export" | "print" | "index")
    {
        "output-path? strip-signatures? strip-macros? allow-macro-loss? force-unprotect?"
    } else {
        ""
    };
    std::iter::once("path")
        .chain(action(spec))
        .chain(spec.params.split_whitespace())
        .chain(save.split_whitespace())
}

fn choices(s: &str) -> Value {
    json!({"type":"string","enum":s.split_whitespace().collect::<Vec<_>>()})
}

fn object(fields: impl Iterator<Item = &'static str>, actions: &str) -> Value {
    let mut schema =
        json!({"type":"object","additionalProperties":false,"properties":{},"required":[]});
    for field in fields {
        let key = field.trim_end_matches('?').replace('-', "_");
        if !field.ends_with('?') {
            schema["required"].as_array_mut().unwrap().push(json!(key))
        }
        schema["properties"][&key] = match key.as_str() {
            "action" => choices(actions),
            "layout" => choices("deck notes handout2 handout4 handout6"),
            "format" => choices("pdf png markdown"),
            "kind" => choices("col bar line area pie doughnut scatter"),
            "grouping" => choices("standard clustered stacked percent-stacked"),
            "case_sensitive" | "overwrite" | "resolved" | "doc_props" | "thumbnail"
            | "comments" | "notes" | "hidden_slides" | "confirm" | "hidden" | "bold"
            | "strip_signatures" | "strip_macros" | "allow_macro_loss" | "force_unprotect"
            | "flip_h" | "flip_v" | "advance_on_click" => {
                json!({"type":"boolean"})
            }
            "row" | "col" | "row_span" | "col_span" | "start_site" | "end_site" | "limit"
            | "slide_id" | "shape_id" | "start_id" | "end_id" | "target_slide_id" | "index"
            | "paragraph" | "run" | "offset" | "char_offset" | "style" | "duration_ms"
            | "advance_ms" => {
                json!({"type":"integer","minimum":0,"maximum":u32::MAX})
            }
            "off_x" | "off_y" | "rot_60k" => json!({"type":"integer"}),
            "ext_cx" | "ext_cy" => json!({"type":"integer","minimum":0}),
            "dpi" => json!({"type":"integer","minimum":1,"maximum":600}),
            "size_pt" => json!({"type":"number","minimum":1,"maximum":4000}),
            "xfrm" => object(
                "off-x? off-y? ext-cx? ext-cy? rot-60k? flip-h? flip-v?".split_whitespace(),
                "",
            ),
            "transition" => {
                let mut t = object(
                    "direction? speed? duration-ms? advance-ms? advance-on-click?"
                        .split_whitespace(),
                    "",
                );
                t["properties"]["kind"] = json!({"type":"string"});
                t["required"] = json!(["kind"]);
                t
            }
            "rows" => json!({"type":"array","items":{"type":"array","items":{"type":"string"}}}),
            "slide_ids" | "shape_ids" => {
                json!({"type":"array","items":{"type":"integer","minimum":1,"maximum":u32::MAX}})
            }
            "categories" => json!({"type":"array","items":{"type":"string"}}),
            "x_values" => numbers(),
            "values" if actions == "series" => numbers(),
            "values" => json!({"type":"array","items":object("key value".split_whitespace(),"")}),
            "series" => {
                json!({"type":"array","items":object("name categories? values x-values? color?".split_whitespace(),"series")})
            }
            "edits" => {
                let variants: Vec<_> = SPECS
                    .iter()
                    .filter(|s| {
                        s.method == Write
                            && !matches!(
                                s.name,
                                "edit" | "new" | "print" | "export" | "index" | "sanitize"
                            )
                    })
                    .map(|s| {
                        let mut item = object(
                            action(s).into_iter().chain(s.params.split_whitespace()),
                            s.actions,
                        );
                        item["properties"]["op"] = choices(s.name);
                        item["required"].as_array_mut().unwrap().push(json!("op"));
                        item
                    })
                    .collect();
                json!({"type":"array","minItems":1,"items":{"oneOf":variants}})
            }
            _ => json!({"type":"string"}),
        };
    }
    schema
}

fn numbers() -> Value {
    json!({"type":"array","items":{"type":["number","null"]}})
}

pub fn tools() -> Vec<McpToolDef> {
    SPECS
        .iter()
        .map(|s| {
            let schema = object(fields(s), s.actions);
            let name = format!("pptx_{}", s.name);
            match s.method {
                Read => McpToolDef::read_only(name, s.description, schema),
                Write if matches!(s.name, "sanitize" | "print" | "slide" | "edit") => {
                    McpToolDef::destructive(name, s.description, schema)
                        .with_requires_confirm(matches!(s.name, "sanitize" | "print"))
                }
                Write => McpToolDef::write(name, s.description, schema),
            }
        })
        .collect()
}

pub fn validate(key: &str, v: &Value, s: &Value) -> Result<()> {
    if let Some(variants) = s["oneOf"].as_array() {
        let item = variants
            .iter()
            .find(|i| i["properties"]["op"]["enum"][0] == v["op"])
            .ok_or_else(|| bad("unknown or non-internal edit op"))?;
        return validate("edit", v, item);
    }
    let valid = match s["type"].as_str() {
        Some("object") => {
            let map = v
                .as_object()
                .ok_or_else(|| bad(format!("{key} must be an object")))?;
            for k in s["required"].as_array().unwrap() {
                if v.get(k.as_str().unwrap()).is_none() {
                    return Err(bad(format!("missing {k}")));
                }
            }
            for (k, value) in map {
                validate(
                    k,
                    value,
                    s["properties"]
                        .get(k)
                        .ok_or_else(|| bad(format!("unknown field {k}")))?,
                )?
            }
            true
        }
        Some("array") => {
            let list = v
                .as_array()
                .ok_or_else(|| bad(format!("{key} must be an array")))?;
            for value in list {
                validate(key, value, &s["items"])?
            }
            list.len() >= s["minItems"].as_u64().unwrap_or(0) as usize
        }
        Some("string") => v.is_string() && s["enum"].as_array().is_none_or(|e| e.contains(v)),
        Some("boolean") => v.is_boolean(),
        Some("integer") => v.as_i64().is_some(),
        Some("number") => v.is_number(),
        _ => v.is_null() || v.is_number(),
    };
    if !valid
        || v.as_f64().is_some_and(|n| {
            s["minimum"].as_f64().is_some_and(|m| n < m)
                || s["maximum"].as_f64().is_some_and(|m| n > m)
        })
    {
        return Err(bad(format!("invalid {key}")));
    }
    Ok(())
}
