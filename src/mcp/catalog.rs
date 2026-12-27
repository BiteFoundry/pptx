//! The 7 published MCP tools and the op catalog behind `pptx_help`, `pptx_inspect` and
//! `pptx_edit`.

use crate::api::{
    self,
    schemas::{object, RAW_ACTIONS},
};
use bitefoundry_mcp::{McpToolDef, OpCatalog, OpMode, OpSpec, ToolAnnotations};
use serde_json::{json, Value};
use std::sync::LazyLock;
use OpMode::{BatchEdit, ReadOnly, StandaloneEdit};

/// Root fields of every edit that saves a deck.
const SAVE: &str =
    "output-path? confirm? strip-signatures? strip-macros? allow-macro-loss? force-unprotect?";
const LINE: &str = "line-width-pt? dash? head-end? tail-end?";
const SHAPE: &str = "name? preset? fill? color? size-pt? bold? line-color? line-width-pt? dash? head-end? tail-end? alt-desc? alt-title?";
const TABLE: &str = "xfrm? style-id? header-row? band-rows? row-height-emu? col-width-emu? fill? align? valign? line-color? line-width-pt?";

/// `(op, category, summary, params)` for `pptx_inspect`. Params use the notation of
/// [`api::schemas::Spec`]; a trailing `+` also puts an optional one in the example.
#[rustfmt::skip]
const READS: &[(&str, &str, &str, &str)] = &[
    ("info", "deck", "Slide size, slide and layout counts, protection, signature and macro status", ""),
    ("outline", "deck", "Slide IDs, titles and layouts in deck order; resume at next_offset", "offset?"),
    ("audit", "deck", "Accessibility, contrast, overflow, link and placeholder findings by slide", ""),
    ("diff", "deck", "Changes from path to the deck at other; detail lists every change", "other detail?"),
    ("find", "search", "Literal text matches in one deck or slide with byte offsets", "query case-sensitive? slide-id? offset? limit?"),
    ("search", "search", "Matches across the decks under dir, from the index built by the index edit op", "query offset? limit?"),
    ("slide_preview", "slides", "Pixel bounds and text excerpts of the shapes at slide_id. inline_image also returns a PNG per slide; grid returns one contact sheet PNG with that many columns, or auto. Pass slide_ids in display order for several slides without shape lists, or only grid for the whole deck; dpi defaults to 150", "slide-id?+ slide-ids? dpi? offset? limit? inline-image? grid?"),
    ("list_layouts", "design", "Masters, layouts and placeholders with their part paths", ""),
    ("list_themes", "design", "Theme names, colors, fonts and master paths", ""),
    ("list_comments", "review", "Comment IDs, authors and replies", "slide-id?"),
    ("list_charts", "objects", "Charts with slide_id, shape_id, kind, title and series", "slide-id?"),
    ("list_media", "objects", "Embedded media with MIME type, size and referencing slides", ""),
    ("list_sections", "slides", "Sections and custom shows with their slide IDs", ""),
    ("raw", "package", "XML of a package part, or of the elements xpath selects such as //p:sp[2] or //p:sldId[@id='256']; resume at next_offset", "part-path xpath?+ offset? limit?"),
    ("validate", "package", "Structural errors by part and code, also for a file that does not open", ""),
    ("selection", "studio", "Slide and shapes the user has selected in the open Studio; dirty means unsaved edits are on screen", ""),
];

/// `(op, action, category, summary, params)` for `pptx_edit`. `@name` expands to a field group.
const EDITS: &[(&str, &str, &str, &str, &str)] = &[
    ("slide", "add", "slides", "Add a slide at a zero-based index, last by default", "index? layout-part?"),
    ("slide", "duplicate", "slides", "Copy a slide", "slide-id index?"),
    ("slide", "delete", "slides", "Delete a slide; one with content needs confirm: true", "slide-id confirm?+"),
    ("slide", "reorder", "slides", "Move a slide to a zero-based index", "slide-id index"),
    ("slide", "hidden", "slides", "Hide or show a slide", "slide-id hidden"),
    ("slide", "background", "slides", "Fill the background with RRGGBB or none", "slide-id fill"),
    ("slide", "layout", "slides", "Change the layout to a layout_part from list_layouts", "slide-id layout-part"),
    ("slide", "transition", "slides", "Set the transition; omit transition to clear it", "slide-id transition?+"),
    ("slide", "size", "slides", "Resize the deck to preset 16:9, 4:3, 16:10, a4, letter or WxH EMU", "preset"),
    ("slide", "header_footer", "slides", "Set footer, date and slide number; empty text removes them", "slide-id footer?+ date? slide-number?+"),
    ("slide", "animation", "slides", "Animate shape_id with preset fade, pulse or fade-out, or change ctn_id", "slide-id shape-id?+ preset?+ trigger?+ ctn-id? index?"),
    ("slide", "delete_animation", "slides", "Delete an animation", "slide-id ctn-id"),
    ("slide", "master", "slides", "Rename or recolor the layout or master at layout_part", "layout-part name?+ fill?"),
    ("shape", "add", "shapes", "Add a shape or text box; xfrm is in EMUs", "slide-id text?+ xfrm?+ @shape"),
    ("shape", "update", "shapes", "Change the given fields of a shape", "slide-id shape-id text?+ xfrm? @shape"),
    ("shape", "move", "shapes", "Move, resize or rotate a shape", "slide-id shape-id xfrm"),
    ("shape", "z_order", "shapes", "Restack a shape at index, 0 at the back", "slide-id shape-id index"),
    ("shape", "delete", "shapes", "Delete a shape", "slide-id shape-id"),
    ("shape", "group", "shapes", "Group shapes that share a parent", "slide-id shape-ids"),
    ("shape", "ungroup", "shapes", "Ungroup a group", "slide-id shape-id"),
    ("shape", "picture", "shapes", "Insert picture_path or update the picture at shape_id", "slide-id picture-path?+ shape-id? xfrm? alt-desc?+ alt-title?"),
    ("shape", "connector", "shapes", "Draw a line, optionally attached to start_id and end_id", "slide-id start-id?+ end-id?+ start-site? end-site? shape-id? xfrm? name? color? line-color? @line alt-desc? alt-title?"),
    ("shape", "lock", "shapes", "Lock a shape, or unlock it with lock: false", "slide-id shape-id lock?+"),
    ("shape", "media", "shapes", "Insert audio or video from media_path with an optional poster picture_path", "slide-id media-path picture-path? xfrm?"),
    ("shape", "smartart_text", "shapes", "Replace the text of one diagram node", "slide-id shape-id model-id text"),
    ("group", "group", "shapes", "Group shapes that share a parent", "slide-id shape-ids"),
    ("group", "ungroup", "shapes", "Ungroup a group", "slide-id shape-id"),
    ("align", "left", "shapes", "Align left edges", "slide-id shape-ids"),
    ("align", "center", "shapes", "Align horizontal centers", "slide-id shape-ids"),
    ("align", "right", "shapes", "Align right edges", "slide-id shape-ids"),
    ("align", "top", "shapes", "Align top edges", "slide-id shape-ids"),
    ("align", "middle", "shapes", "Align vertical centers", "slide-id shape-ids"),
    ("align", "bottom", "shapes", "Align bottom edges", "slide-id shape-ids"),
    ("align", "distribute_h", "shapes", "Space evenly across", "slide-id shape-ids"),
    ("align", "distribute_v", "shapes", "Space evenly down", "slide-id shape-ids"),
    ("align", "h", "shapes", "Same as distribute_h", "slide-id shape-ids"),
    ("align", "v", "shapes", "Same as distribute_v", "slide-id shape-ids"),
    ("connector", "", "shapes", "Connect two shapes, or reroute the connector at shape_id", "slide-id start-id end-id start-site? end-site? shape-id? xfrm? color? @line"),
    ("text", "set", "text", "Write shape text, or omit text to restyle it", "slide-id shape-id text?+ color? size-pt? bold?+ italic? underline? strike? font? align? bullet? level?"),
    ("text", "replace", "text", "Replace literal text across the deck", "find replace"),
    ("text", "hyperlink", "text", "Link a text run to url or target_slide_id; omit both to clear", "slide-id shape-id url?+ target-slide-id? paragraph? run?"),
    ("hyperlink", "", "text", "Link a text run to url or target_slide_id; omit both to clear", "slide-id shape-id url?+ target-slide-id? paragraph? run?"),
    ("replace", "", "text", "Replace literal text across the deck", "find replace"),
    ("fill", "", "text", "Fill {{key}} placeholders across the deck from vars", "vars"),
    ("notes", "set", "text", "Replace the speaker notes of a slide", "slide-id text"),
    ("notes", "clear", "text", "Remove the speaker notes of a slide", "slide-id"),
    ("import_markdown", "", "text", "Append slides from markdown or markdown_path, replacing an untouched blank first slide; as the only op it also creates a missing deck", "markdown?+ markdown-path?"),
    ("picture", "", "objects", "Insert picture_path or update the picture at shape_id; crop is in thousandths of a percent", "slide-id picture-path?+ shape-id? xfrm? crop? grayscale? opacity? alt-desc?+ alt-title?"),
    ("table", "set", "objects", "Create a table from rows, or replace the one at shape_id", "slide-id rows shape-id? row? col? @table"),
    ("table", "insert_row", "objects", "Insert a row at a zero-based index", "slide-id shape-id index row? col? @table"),
    ("table", "delete_row", "objects", "Delete the row at index", "slide-id shape-id index row? col? @table"),
    ("table", "insert_col", "objects", "Insert a column at a zero-based index", "slide-id shape-id index row? col? @table"),
    ("table", "delete_col", "objects", "Delete the column at index", "slide-id shape-id index row? col? @table"),
    ("table", "merge", "objects", "Merge row_span by col_span cells from row and col", "slide-id shape-id row col row-span col-span @table"),
    ("table", "unmerge", "objects", "Split the merged cell at row and col", "slide-id shape-id row col @table"),
    ("table", "set_cell", "objects", "Write the cell at row and col", "slide-id shape-id row col text @table"),
    ("table", "style", "objects", "Style the cells in row and col, all by default", "slide-id shape-id row? col? fill?+ @table"),
    ("chart", "upsert", "objects", "Create a chart, or update the one at shape_id with its workbook; x_values are for scatter and bubble", "slide-id shape-id? kind?+ title?+ series?+ xfrm? style? grouping? legend? data-labels?"),
    ("chart", "delete", "objects", "Delete a chart", "slide-id shape-id"),
    ("comment", "add", "review", "Comment on a slide or shape", "slide-id author text shape-id?"),
    ("comment", "reply", "review", "Reply to a comment ID from list_comments", "slide-id id author text"),
    ("comment", "resolve", "review", "Resolve a comment, or reopen it with resolved: false", "slide-id id resolved?+"),
    ("comment", "edit", "review", "Rewrite a comment", "slide-id id text"),
    ("comment", "delete", "review", "Delete a comment", "slide-id id"),
    ("section", "upsert", "slides", "Create or update a section", "id name slide-ids"),
    ("section", "delete", "slides", "Delete a section and keep its slides", "id"),
    ("transition", "", "slides", "Set the slide transition; omit transition to clear it", "slide-id transition?+"),
    ("theme", "", "design", "Apply DrawingML theme XML to the slides of a master_part from list_themes", "master-part theme-xml"),
    ("sanitize", "", "deck", "Remove the selected properties, thumbnail, comments, notes or hidden slides", "confirm doc-props?+ thumbnail? comments?+ notes? hidden-slides?"),
    ("index", "", "search", "Build or refresh the local search index of the decks under dir", ""),
    ("add_part", "", "package", "Add a part and its relationship from parent_part; the result lists its r_id in added_parts", "parent-part part-path content-type rel-type bytes-base64"),
    ("raw_set", "", "package", "Change the one element xpath selects. set_attr takes attr_name with attr_value, or with attr_value_from_op, the 0-based index in ops of an earlier add_part whose relationship ID to write; the other actions except remove take xml_fragment", "part-path xpath action xml-fragment? attr-name? attr-value? attr-value-from-op?"),
    ("goto", "", "studio", "Show a slide, and select shape_id, in the open Studio. Saves nothing; refused while the user is editing", "slide-id shape-id?+"),
];

fn sample(op: &str, key: &str) -> Value {
    match (op, key) {
        ("animation", "preset") => json!("fade"),
        ("master" | "section", "name") => json!("Intro"),
        (_, "slide_id") => json!(256),
        (_, "target_slide_id") => json!(257),
        (_, "shape_id" | "start_id") => json!(2),
        (_, "end_id") => json!(3),
        (_, "shape_ids") => json!([2, 3]),
        (_, "slide_ids") => json!([256]),
        (_, "ctn_id") => json!(5),
        (_, "index") => json!(1),
        (_, "row" | "col") => json!(0),
        (_, "row_span") => json!(1),
        (_, "col_span") => json!(2),
        (
            _,
            "confirm" | "hidden" | "bold" | "lock" | "slide_number" | "resolved" | "doc_props"
            | "comments",
        ) => json!(true),
        (_, "fill") => json!("F2F2F2"),
        (_, "preset") => json!("16:9"),
        (_, "trigger") => json!("click"),
        (_, "layout_part") => json!("ppt/slideLayouts/slideLayout2.xml"),
        (_, "master_part") => json!("ppt/slideMasters/slideMaster1.xml"),
        (_, "theme_xml") => {
            json!("<a:theme xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" name=\"Brand\"><a:themeElements>...</a:themeElements></a:theme>")
        }
        (_, "xfrm") => {
            json!({"off_x":914400,"off_y":914400,"ext_cx":3657600,"ext_cy":914400})
        }
        (_, "transition") => json!({"kind":"fade","duration_ms":500}),
        (_, "rows") => json!([["Region", "Sales"], ["North", "42"]]),
        (_, "kind") => json!("col"),
        (_, "series") => json!([{"name":"Sales","categories":["Q1","Q2"],"values":[12,18]}]),
        (_, "vars") => json!({"name":"Alex","quarter":"Q4"}),
        (_, "picture_path") => json!("chart.png"),
        (_, "media_path") => json!("clip.mp4"),
        (_, "url") => json!("https://example.com/"),
        (_, "markdown") => json!("## Results\n- Revenue rose\n\n## Outlook\n- Hiring"),
        (_, "other") => json!("revised.pptx"),
        (_, "author") => json!("Alex"),
        (_, "id" | "model_id") => json!("1"),
        (_, "part_path") => json!("ppt/slides/slide1.xml"),
        (_, "xpath") => json!("/p:sld/p:cSld/p:spTree"),
        (_, "find") => json!("Q3"),
        (_, "replace") => json!("Q4"),
        _ => json!("Revenue"),
    }
}

/// The params schema and sample params of one catalog row.
fn params(op: &str, action: &str, fields: &'static str) -> (Value, Value) {
    let fields = || {
        fields.split_whitespace().flat_map(|field| {
            match field {
                "@line" => LINE,
                "@shape" => SHAPE,
                "@table" => TABLE,
                field => field,
            }
            .split_whitespace()
        })
    };
    let actions = if op == "raw_set" { RAW_ACTIONS } else { "" };
    let mut schema = object(fields().map(|f| f.trim_end_matches('+')), actions);
    let needs = |key: &str| json!({"required":[key]});
    match (op, action) {
        ("raw", _) => schema["properties"]["limit"]["minimum"] = json!(1),
        ("sanitize", _) => schema["properties"]["confirm"]["const"] = json!(true),
        ("import_markdown", _) => {
            schema["oneOf"] = json!([needs("markdown"), needs("markdown_path")])
        }
        ("hyperlink", _) | (_, "hyperlink") => {
            schema["not"] = json!({"required":["url","target_slide_id"]})
        }
        ("picture", _) | (_, "picture") => {
            schema["anyOf"] = json!([needs("picture_path"), needs("shape_id")])
        }
        ("slide_preview", _) => {
            schema["anyOf"] = json!([needs("slide_id"), needs("slide_ids"), needs("grid")]);
            schema["not"] = json!({"required":["slide_id","slide_ids"]});
        }
        (_, "animation") => schema["anyOf"] = json!([needs("shape_id"), needs("ctn_id")]),
        _ => {}
    }
    let name = if op == "slide" { action } else { op };
    let example = fields()
        .filter(|f| !f.ends_with('?'))
        .map(|f| f.trim_end_matches(['?', '+']).replace('-', "_"))
        .map(|key| (key.clone(), sample(name, &key)))
        .collect();
    (schema, Value::Object(example))
}

/// Puts a 1x1 PNG on the first slide: the picture gets the relationship ID of the added part.
fn raw_example() -> Value {
    const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
    const PIC: &str = r#"<p:pic><p:nvPicPr><p:cNvPr id="90" name="Logo"/><p:cNvPicPr/><p:nvPr/></p:nvPicPr><p:blipFill><a:blip r:embed="new"/><a:stretch><a:fillRect/></a:stretch></p:blipFill><p:spPr><a:xfrm><a:off x="914400" y="914400"/><a:ext cx="914400" cy="914400"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr></p:pic>"#;
    const SLIDE: &str = "ppt/slides/slide1.xml";
    json!([
        {"op":"add_part","params":{"parent_part":SLIDE,"part_path":"ppt/media/image9.png","content_type":"image/png",
            "rel_type":"http://schemas.openxmlformats.org/officeDocument/2006/relationships/image","bytes_base64":PNG}},
        {"op":"raw_set","params":{"part_path":SLIDE,"xpath":"/p:sld/p:cSld/p:spTree","action":"append","xml_fragment":PIC}},
        {"op":"raw_set","params":{"part_path":SLIDE,"xpath":"//a:blip[@r:embed='new']","action":"set_attr",
            "attr_name":"r:embed","attr_value_from_op":0}}
    ])
}

/// Every op of `pptx_inspect` and `pptx_edit`, one spec per action.
pub static CATALOG: LazyLock<OpCatalog> = LazyLock::new(|| {
    let root = |fields: &'static str| object(fields.split_whitespace(), "");
    let reads = READS.iter().map(|&(op, category, summary, fields)| {
        let (schema, sample) = params(op, "", fields);
        let (key, target) = match op {
            "search" => ("dir", "decks"),
            _ => ("path", "deck.pptx"),
        };
        let mut example = json!({"op":op,key:target});
        if sample != json!({}) {
            example["params"] = sample;
        }
        OpSpec::new(op, category, summary, ReadOnly, root(key), schema, example)
    });
    let edits = EDITS
        .iter()
        .map(|&(op, action, category, summary, fields)| {
            let (schema, sample) = params(op, action, fields);
            let mut item = json!({"op":op});
            if !action.is_empty() {
                item["action"] = json!(action);
            }
            if sample != json!({}) {
                item["params"] = sample;
            }
            let (mode, root, example) = if op == "index" {
                let example = json!({"dir":"decks","ops":[item]});
                (StandaloneEdit, root("dir"), example)
            } else if op == "goto" {
                let example = json!({"path":"deck.pptx","ops":[item]});
                (StandaloneEdit, root("path"), example)
            } else {
                let fields = std::iter::once("path").chain(SAVE.split_whitespace());
                let mode = match op {
                    "sanitize" => StandaloneEdit,
                    _ => BatchEdit,
                };
                let ops = match op {
                    "add_part" | "raw_set" => raw_example(),
                    _ => json!([item]),
                };
                let example = json!({"path":"deck.pptx","ops":ops});
                (mode, object(fields, ""), example)
            };
            let spec = OpSpec::new(op, category, summary, mode, root, schema, example);
            if action.is_empty() {
                spec
            } else {
                spec.with_action(action)
            }
        });
    OpCatalog::new("pptx", reads.chain(edits).collect())
});

/// The tools of `tools/list`.
pub static TOOLS: LazyLock<Vec<McpToolDef>> = LazyLock::new(|| {
    let ops = |read: bool| {
        let mut names: Vec<_> = (CATALOG.specs().iter())
            .filter(|s| (s.mode == ReadOnly) == read)
            .map(|s| s.op.as_str())
            .collect();
        names.dedup();
        json!({"type":"string","enum":names})
    };
    // Reuses the schema of the CLI and HTTP operation.
    let flat = |name: &str| {
        let tool = api::TOOLS.iter().find(|t| t.name == name);
        tool.expect("operation").input_schema.clone()
    };
    let text = json!({"type":"string"});
    let mut export = flat("pptx_export");
    let extra = object(["grid?", "inline-image?"].into_iter(), "");
    for (key, field) in extra["properties"].as_object().unwrap() {
        export["properties"][key] = field.clone();
    }
    let help = json!({"type":"object","additionalProperties":false,"properties":{"op":text,"action":text}});
    let mut inspect = object("path? dir?".split_whitespace(), "");
    inspect["properties"]["op"] = ops(true);
    inspect["properties"]["action"] = text.clone();
    inspect["properties"]["params"] =
        json!({"type":"object","description":"Fields from pptx_help"});
    inspect["required"] = json!(["op"]);
    let mut edit = object(
        "path? dir?"
            .split_whitespace()
            .chain(SAVE.split_whitespace()),
        "",
    );
    edit["properties"]["confirm"]["description"] = json!("Approve deletions in ops");
    edit["properties"]["ops"] = json!({"type":"array","minItems":1,"items":{
        "type":"object","additionalProperties":false,"required":["op"],
        "properties":{"op":ops(false),"action":text,"params":{"type":"object","description":"Fields from pptx_help"}}
    }});
    edit["required"] = json!(["ops"]);
    let write = |name: &str, description: &str, schema| {
        McpToolDef::write(name, description, schema)
            .with_annotations(ToolAnnotations::write().with_idempotent(false))
    };
    let destructive = |name: &str, description: &str, schema| {
        McpToolDef::destructive(name, description, schema).with_requires_confirm(false)
    };
    vec![
        McpToolDef::read_only(
            "pptx_help",
            "List the ops of pptx_inspect and pptx_edit by category. Pass op, and action if it has any, for its params schema and a full example call.",
            help,
        ),
        McpToolDef::read_only(
            "pptx_get",
            "Read the deck, or one slide with slide_id, as JSON: shapes with IDs, text, tables, charts, notes, transitions and animations. Without slide_id, pass next_offset back as offset to page through the deck. When a slide is split into fragments, also pass next_char_offset as char_offset and join the fragments.",
            flat("pptx_get"),
        ),
        McpToolDef::read_only(
            "pptx_inspect",
            "Run one read-only op. Example: {\"op\":\"find\",\"path\":\"deck.pptx\",\"params\":{\"query\":\"revenue\"}}. Use outline for slide IDs and audit before export. All ops take path except search, which takes dir. pptx_help lists params.",
            inspect,
        ),
        write(
            "pptx_new",
            "Create a blank deck with one slide (slide_id 256) at output_path. Refuses to overwrite a file. To start from Markdown, send pptx_edit a lone import_markdown op with a new path instead.",
            object(["output-path"].into_iter(), ""),
        ),
        destructive(
            "pptx_edit",
            "Apply ops to one deck in order and save once; if any op fails the file stays unchanged and the error names its op_index. Example: {\"path\":\"deck.pptx\",\"ops\":[{\"op\":\"shape\",\"action\":\"add\",\"params\":{\"slide_id\":256,\"text\":\"Q4\"}}]}. Saves in place or to output_path. sanitize, goto and index (takes dir) must be the only op. Deleting a slide with content and sanitize need confirm: true. A signed deck needs a new output_path and strip_signatures. Saving .pptm as .pptx needs strip_macros or allow_macro_loss. pptx_help gives actions and params.",
            edit,
        ),
        destructive(
            "pptx_export",
            "Export slides to PDF, PNG, SVG, HTML or Markdown. output_path is a file for PDF, HTML and Markdown and a directory for PNG and SVG; grid (columns or auto) writes one PNG contact sheet file instead, and inline_image also returns the PNGs. Only Markdown can omit it to return the text. Replacing existing files needs overwrite: true, and the source deck is never overwritten.",
            export,
        ),
        destructive(
            "pptx_print",
            "Send slides, notes or handouts to the default printer. Prints on paper each time it is called and needs confirm: true. Use pptx_export for a PDF.",
            flat("pptx_print"),
        )
        .with_requires_confirm(true),
    ]
});
