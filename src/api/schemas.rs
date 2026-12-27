use crate::ops::{bad, Result};
use bitefoundry_mcp::McpToolDef;
use serde_json::{json, Value};
use std::{collections::HashMap, sync::LazyLock};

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
    spec(Read, "info", "Inspect a .pptx or .pptm before editing. Returns slide size, slide and layout counts, protection, signature and macro status. Use pptx_outline for slide IDs.", "", ""),
    spec(Read, "outline", "List slide IDs, titles and layouts in deck order. Resume at next_offset. Use pptx_get for content or pptx_slide-preview for bounds.", "offset?", ""),
    spec(Read, "get", "Read one slide or the whole deck as JSON with shape IDs, notes, transitions and animations. Resume fragments with next_offset and next_char_offset as offset and char_offset.", "slide-id? offset? char-offset?", ""),
    spec(Read, "find", "Find literal text in one deck or slide without indexing. Returns snippets and byte offsets. Use pptx_search across decks.", "query case-sensitive? slide-id? offset? limit?", ""),
    spec(Read, "audit", "Check accessibility, contrast, overflow, links and unfilled placeholders before export. Returns counts and findings by slide with severity and message.", "", ""),
    spec(Read, "list-layouts", "List masters, layouts and placeholders. Pass a layout part path to pptx_slide to add a slide or change its layout.", "", ""),
    spec(Read, "list-themes", "Read theme names, RGB colors, fonts and master paths. Use master_part with pptx_theme to change a shared theme.", "", ""),
    spec(Read, "list-comments", "List comment IDs, authors and threaded replies across the deck or on one slide.", "slide-id?", ""),
    spec(Read, "list-charts", "Read all charts or filter by slide_id (unknown IDs fail). Returns a charts array with slide_id, shape_id, kind, title and series. Use pptx_chart to edit or pptx_get for full slide JSON.", "slide-id?", ""),
    spec(Read, "list-media", "Inventory embedded media without extracting files. Returns part paths, MIME types, image dimensions and referencing slide IDs.", "", ""),
    spec(Read, "list-sections", "List sections and custom shows with their slide IDs. Use the section ID with pptx_section to update or delete a section.", "", ""),
    spec(Read, "slide-preview", "Summarize one slide's layout with pixel dimensions, shape bounds and text excerpts. Use pptx_get for full JSON.", "slide-id dpi? offset? limit?", ""),
    spec(Read, "search", "Search decks under a directory indexed by pptx_index. Returns paths, snippets and next_offset, or no hits without an index. Use pptx_find for literal text in one deck.", "query offset? limit?", ""),
    spec(Write, "new", "Create a blank deck at path with one slide (slide_id 256). Refuses overwrites. Returns saved=true and slide_count=1. Use pptx_import-markdown for Markdown.", "", ""),
    spec(Write, "edit", "Batch edits atomically in one deck. Excludes new, print, export, index and sanitize. Deleting a non-empty slide requires confirm=true. Save in place or set output_path. Signed decks require a new path and strip_signatures. Saving .pptm as .pptx requires strip_macros or allow_macro_loss.", "edits confirm?", ""),
    spec(Write, "slide", "Add, duplicate, reorder or delete slides. Use slide_id and zero-based indices. Deleting a non-empty slide requires confirm=true. Use master to rename or recolor a layout by layout_part. Size presets include 16:9, 4:3, 16:10, a4, letter or WxH EMU. Animate shape_id with fade, pulse or fade-out and edit by ctn_id. Use pptx_transition for slide timing. Saves in place or to output_path and returns saved and slide_count.", "slide-id? index? layout-part? hidden? fill? transition? preset? name? footer? date? slide-number? shape-id? ctn-id? trigger? confirm?", "add duplicate delete reorder hidden background layout transition size header-footer animation delete-animation master"),
    spec(Write, "shape", "Add or edit shapes on slide_id. Update, move, lock, ungroup, z-order and delete require shape_id. Move also needs xfrm in EMUs and z-order needs index. Group needs shape_ids. Media needs media_path (audio or video). Use pptx_picture for images, pptx_connector for lines, pptx_group for grouping, pptx_align for spacing and pptx_text for text. Saves in place or to output_path and returns saved and slide_count.", "slide-id shape-id? shape-ids? index? name? preset? text? fill? color? size-pt? bold? line-color? line-width-pt? dash? head-end? tail-end? lock? alt-desc? alt-title? xfrm? picture-path? media-path? model-id? start-id? end-id? start-site? end-site?", "add update move z-order delete group ungroup picture connector lock media smartart-text"),
    spec(Write, "text", "Use slide_id and shape_id for action=set (write text or omit it to restyle) and action=hyperlink (link a run to url or target_slide_id, omit both to clear as in pptx_hyperlink). Like pptx_replace, action=replace requires find and replace for deck-wide edits. Use pptx_fill for placeholders. Saves in place or to output_path and returns saved and slide_count.", "slide-id? shape-id? text? color? size-pt? bold? italic? underline? strike? font? align? bullet? level? find? replace? url? target-slide-id? paragraph? run?", "set replace hyperlink"),
    spec(Write, "group", "Group shape_ids that share a parent on one slide or ungroup by group shape_id. Use pptx_align to position shapes independently. Saves in place or to output_path and returns saved and slide_count.", "slide-id shape-ids? shape-id?", "group ungroup"),
    spec(Write, "align", "Align or evenly space shapes within their combined bounds. Requires at least two distinct top-level shapes with bounds on one slide. Saves in place or to output_path and returns saved and slide_count.", "slide-id shape-ids", "left center right top middle bottom distribute-h distribute-v h v"),
    spec(Write, "connector", "Connect start_id and end_id on one slide with optional attachment sites. Use pptx_get for endpoint shape IDs. Supply an existing connector's shape_id to reroute it. Saves in place or to output_path and returns saved and slide_count.", "slide-id start-id end-id start-site? end-site? shape-id? xfrm? color? line-width-pt? dash? head-end? tail-end?", ""),
    spec(Write, "picture", "Insert from picture_path or update a picture by shape_id. Crop uses thousandths of a percent. SVG includes a PNG fallback. Saves in place or to output_path and returns saved and slide_count.", "slide-id picture-path? shape-id? xfrm? crop? grayscale? opacity? alt-desc? alt-title?", ""),
    spec(Write, "table", "Create a table on slide_id. Default action=set needs nonempty rectangular rows of strings. Pass shape_id to replace or edit. Use zero-based index to insert/delete or row and col for cells. Merge needs row_span and col_span. Styles default to all cells. Use pptx_shape for geometry and pptx_text for shape text. Saves in place or to output_path and returns saved and slide_count.", "slide-id rows? shape-id? xfrm? index? row? col? row-span? col-span? text? style-id? header-row? band-rows? row-height-emu? col-width-emu? fill? align? valign? line-color? line-width-pt?", "set insert-row delete-row insert-col delete-col merge unmerge set-cell style"),
    spec(Write, "chart", "Create a chart or supply shape_id to update or delete it. Find IDs with pptx_list-charts. Series update the embedded workbook. Use x_values for scatter and bubble only. Saves in place or to output_path and returns saved and slide_count.", "slide-id shape-id? xfrm? title? style? kind? grouping? legend? data-labels? series?", "upsert delete"),
    spec(Write, "notes", "Replace speaker notes on one slide with action=set and text, or remove them with action=clear. Read notes with pptx_get. Saves in place or to output_path and returns saved and slide_count.", "slide-id text?", "set clear"),
    spec(Write, "comment", "Add or reply with author and text. Use an ID from pptx_list-comments to reply, edit, delete or resolve. Set resolved=false to reopen. Saves in place or to output_path and returns saved and slide_count.", "slide-id id? author? text? shape-id? resolved?", "add reply resolve edit delete"),
    spec(Write, "hyperlink", "Link a text run to exactly one of url or target_slide_id. Omit both to clear. Zero-based paragraph and run default to 0. Saves in place or to output_path and returns saved and slide_count.", "slide-id shape-id paragraph? run? url? target-slide-id?", ""),
    spec(Write, "section", "Create or update a section with id, name and slide_ids from pptx_outline. Delete by id from pptx_list-sections. Saves in place or to output_path and returns saved and slide_count.", "id name? slide-ids?", "upsert delete"),
    spec(Write, "transition", "Set a slide transition with kind and optional timing or direction. Omit transition to clear it. Use pptx_slide for shape animations. Saves in place or to output_path and returns saved and slide_count.", "slide-id transition?", ""),
    spec(Write, "theme", "Apply theme_xml (DrawingML <a:theme> with <a:themeElements>) to all slides sharing master_part from pptx_list-themes. Rejects invalid XML or unknown masters. Saves in place or to output_path and returns saved and slide_count.", "master-part theme-xml", ""),
    spec(Write, "replace", "Replace literal text across the deck. Locate text with pptx_find or use pptx_fill for placeholders. Saves in place or to output_path and returns saved and slide_count.", "find replace", ""),
    spec(Write, "fill", "Fill {{key}} placeholders across the deck from key/value pairs. Use pptx_replace for plain text. Saves in place or to output_path and returns saved and slide_count.", "values", ""),
    spec(Write, "sanitize", "Remove selected properties, thumbnail, comments, notes or hidden slides. Requires confirm=true. Saves in place or to output_path and returns saved and slide_count.", "confirm doc-props? thumbnail? comments? notes? hidden-slides?", ""),
    spec(Write, "import-markdown", "Pass exactly one of inline markdown or a UTF-8 markdown_path. Creates a deck if path does not exist, otherwise appends slides. Saves in place or to output_path and returns saved and slide_count.", "markdown? markdown-path?", ""),
    spec(Write, "export", "Export selected slides to PDF, PNG, SVG, HTML or Markdown. Use a file for PDF, HTML or Markdown and a directory for slide images. Returns output paths. Use pptx_print to send a print job. Only Markdown can omit output_path to return text inline. Existing exports require overwrite=true.", "format output-path? dpi? layout? slide-ids? skip-hidden? paper-size? landscape? overwrite?", ""),
    spec(Write, "print", "Send slides, notes or handouts to the printer via a temporary PDF. Requires confirm=true. Returns printed=true. Use pptx_export to keep a PDF.", "confirm layout? slide-ids? skip-hidden? paper-size? landscape?", ""),
    spec(Write, "index", "Build or refresh the local FTS5 index of .pptx and .pptm files under a directory for pptx_search.", "", ""),
];

/// [bitefoundry_pptx::RawAction] names.
pub const RAW_ACTIONS: &str = "append prepend insert_before insert_after replace remove set_attr";

/// Package-level batch ops of `pptx_edit`. `edit` runs them, but its schema lists only [SPECS].
const RAW_SPECS: &[Spec] = &[
    spec(
        Write,
        "raw-set",
        "",
        "part-path xpath xml-fragment? attr-name? attr-value? attr-value-from-op?",
        RAW_ACTIONS,
    ),
    spec(
        Write,
        "add-part",
        "",
        "parent-part part-path content-type rel-type bytes-base64",
        "",
    ),
];

/// Chart families the chart tool writes, in [chart_kind] order.
pub const CHART_KINDS: &str = "col bar line area pie doughnut scatter bubble radar stock of-pie bar3d line3d area3d pie3d waterfall treemap sunburst funnel histogram box-whisker";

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

fn batch_specs() -> impl Iterator<Item = &'static Spec> {
    SPECS.iter().filter(|s| {
        s.method == Write
            && !matches!(
                s.name,
                "edit" | "new" | "print" | "export" | "index" | "sanitize"
            )
    })
}

static BATCH_OP_SCHEMAS: LazyLock<HashMap<&'static str, Value>> = LazyLock::new(|| {
    batch_specs()
        .chain(RAW_SPECS)
        .map(|s| {
            let fields = action(s).into_iter().chain(s.params.split_whitespace());
            let mut item = object(fields.chain(["op"]), s.actions);
            item["properties"]["op"] = choices(s.name);
            (s.name, item)
        })
        .collect()
});

pub(crate) fn object(fields: impl Iterator<Item = &'static str>, actions: &str) -> Value {
    let mut schema =
        json!({"type":"object","additionalProperties":false,"properties":{},"required":[]});
    for field in fields {
        let key = field.trim_end_matches('?').replace('-', "_");
        if !field.ends_with('?') {
            schema["required"].as_array_mut().unwrap().push(json!(key))
        }
        schema["properties"][&key] = match key.as_str() {
            "action" => choices(actions),
            "layout" => choices("deck notes handout2 handout3 handout4 handout6"),
            "format" => choices("pdf png markdown html svg"),
            "kind" => choices(CHART_KINDS),
            "grouping" => choices("standard clustered stacked percent-stacked"),
            "align" => choices("left center right justify"),
            "valign" => choices("top middle bottom"),
            "bullet" => choices("none bullet number"),
            "trigger" => choices("click with after"),
            "paper_size" => choices("letter a4"),
            "legend" => choices("none b l r t tr"),
            "case_sensitive" | "overwrite" | "resolved" | "doc_props" | "thumbnail"
            | "comments" | "notes" | "hidden_slides" | "confirm" | "hidden" | "bold"
            | "strip_signatures" | "strip_macros" | "allow_macro_loss" | "force_unprotect"
            | "flip_h" | "flip_v" | "advance_on_click" | "italic" | "underline" | "strike"
            | "lock" | "grayscale" | "header_row" | "band_rows" | "slide_number"
            | "skip_hidden" | "landscape" | "data_labels" | "detail" | "inline_image" => {
                json!({"type":"boolean"})
            }
            "level" => json!({"type":"integer","minimum":0,"maximum":8}),
            "opacity" => json!({"type":"number","minimum":0,"maximum":1}),
            "line_width_pt" => json!({"type":"number","minimum":0,"maximum":1584}),
            "row_height_emu" | "col_width_emu" => json!({"type":"integer","minimum":0}),
            "left" | "top" | "right" | "bottom" => json!({"type":"integer"}),
            "crop" => object("left? top? right? bottom?".split_whitespace(), ""),
            "slide_ids" | "shape_ids" => {
                json!({"type":"array","items":{"type":"integer","minimum":1}})
            }
            k if is_u32(k) => json!({"type":"integer","minimum":0}),
            "off_x" | "off_y" | "rot_60k" => json!({"type":"integer"}),
            "ext_cx" | "ext_cy" => json!({"type":"integer","minimum":0}),
            "grid" => json!({"anyOf":[choices("auto"),{"type":"integer","minimum":1}]}),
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
            "categories" => json!({"type":"array","items":{"type":"string"}}),
            "x_values" | "bubble_sizes" => numbers(),
            "vars" => json!({"type":"object","additionalProperties":{"type":"string"}}),
            "values" if actions == "series" => numbers(),
            "values" => json!({"type":"array","items":object("key value".split_whitespace(),"")}),
            "series" => {
                json!({"type":"array","items":object("name categories? values x-values? bubble-sizes? color?".split_whitespace(),"series")})
            }
            "edits" => {
                let mut item = object(["op"].into_iter(), "");
                let mut names = Vec::new();
                for spec in batch_specs() {
                    names.push(spec.name);
                    let props = &BATCH_OP_SCHEMAS[spec.name]["properties"];
                    for (k, field) in props.as_object().unwrap() {
                        item["properties"][k] = match k.as_str() {
                            "crop" | "xfrm" | "transition" | "series" | "values" => field.clone(),
                            _ => json!({}),
                        };
                    }
                }
                item["properties"]["op"] = json!({"type":"string","enum":names});
                json!({"type":"array","minItems":1,"items":item})
            }
            _ => json!({"type":"string"}),
        };
        let description = match key.as_str() {
            "path" => "Deck file or directory",
            "dir" => "Directory of decks",
            "output_path" => "Destination path",
            "slide_id" => "ID from outline",
            "shape_id" => "ID from pptx_get",
            "confirm" => "Approve this action",
            "strip_signatures" => "Remove signatures on copy",
            "strip_macros" => "Remove macros",
            "allow_macro_loss" => "Allow .pptx macro loss",
            "force_unprotect" => "Remove edit protection",
            "edits" => "Ordered operations with matching tool fields. Set deck path and save options at the root.",
            _ => continue,
        };
        schema["properties"][&key]["description"] = json!(description);
    }
    if schema["required"] == json!([]) {
        schema.as_object_mut().unwrap().remove("required");
    }
    schema
}

/// Integer fields held to the u32 range by [validate], kept out of each schema to save tokens.
fn is_u32(key: &str) -> bool {
    matches!(
        key,
        "row"
            | "col"
            | "row_span"
            | "col_span"
            | "start_site"
            | "end_site"
            | "limit"
            | "slide_id"
            | "shape_id"
            | "start_id"
            | "end_id"
            | "target_slide_id"
            | "index"
            | "paragraph"
            | "run"
            | "offset"
            | "char_offset"
            | "style"
            | "duration_ms"
            | "advance_ms"
            | "ctn_id"
            | "attr_value_from_op"
            | "slide_ids"
            | "shape_ids"
    )
}

fn numbers() -> Value {
    json!({"type":"array","items":{"anyOf":[{"type":"number"},{"type":"null"}]}})
}

pub fn tools() -> Vec<McpToolDef> {
    SPECS
        .iter()
        .map(|s| {
            let schema = object(fields(s), s.actions);
            let name = format!("pptx_{}", s.name);
            match s.method {
                Read => McpToolDef::read_only(name, s.description, schema),
                Write if !matches!(s.name, "new" | "index") => {
                    McpToolDef::destructive(name, s.description, schema)
                        .with_requires_confirm(matches!(s.name, "sanitize" | "print"))
                }
                Write => McpToolDef::write(name, s.description, schema),
            }
        })
        .collect()
}

/// Checks one item of `edits` against the schema of its op.
pub(crate) fn validate_edit(item: &Value) -> Result<()> {
    let op_schema = item["op"]
        .as_str()
        .and_then(|op| BATCH_OP_SCHEMAS.get(op))
        .ok_or_else(|| bad("unknown or non-internal edit op"))?;
    validate("edit", item, op_schema)
}

pub fn validate(key: &str, v: &Value, s: &Value) -> Result<()> {
    if key == "grid" {
        return super::grid(v).map(|_| ());
    }
    let valid = match s["type"].as_str() {
        Some("object") => {
            let map = v
                .as_object()
                .ok_or_else(|| bad(format!("{key} must be an object")))?;
            for k in s["required"].as_array().into_iter().flatten() {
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
                if key == "edits" {
                    validate_edit(value)?
                } else {
                    validate(key, value, &s["items"])?
                }
            }
            list.len() >= s["minItems"].as_u64().unwrap_or(0) as usize
        }
        Some("string") => v.is_string() && s["enum"].as_array().is_none_or(|e| e.contains(v)),
        Some("boolean") => v.is_boolean(),
        Some("integer") => {
            v.as_i64().is_some() && (!is_u32(key) || u32::try_from(v.as_i64().unwrap()).is_ok())
        }
        Some("number") => v.is_number(),
        _ => v.is_null() || v.is_number(),
    };
    if !valid
        || v.as_f64().is_some_and(|n| {
            s["minimum"].as_f64().is_some_and(|m| n < m)
                || s["maximum"].as_f64().is_some_and(|m| n > m)
        })
    {
        if let Some(values) = s["enum"].as_array() {
            let list: Vec<&str> = values.iter().filter_map(Value::as_str).collect();
            if !list.is_empty() {
                return Err(bad(format!(
                    "invalid {key} (expected one of: {})",
                    list.join(", ")
                )));
            }
        }
        return Err(bad(format!("invalid {key}")));
    }
    Ok(())
}
