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

pub const SPECS: &[Spec] = &[
    Spec {
        name: "info",
        method: Read,
        description: "Inspect presentation size, layout count and protection.",
        params: "",
        actions: "",
    },
    Spec {
        name: "outline",
        method: Read,
        description: "List slides in order with IDs, titles and layout parts.",
        params: "",
        actions: "",
    },
    Spec {
        name: "get",
        method: Read,
        description: "Read slide content by slide_id. Resume with next_offset and next_char_offset as offset and char_offset for large slide JSON fragments.",
        params: "slide-id? offset? char-offset?",
        actions: "",
    },
    Spec {
        name: "audit",
        method: Read,
        description: "Check accessibility, placeholders, slide bounds, notes and contrast.",
        params: "",
        actions: "",
    },
    Spec {
        name: "new",
        method: Write,
        description: "Create a blank presentation with slide 256.",
        params: "",
        actions: "",
    },
    Spec {
        name: "edit",
        method: Write,
        description: "Apply file-internal operations atomically, in order. Use op and action where applicable. Deleting a non-empty slide requires confirm=true.",
        params: "edits confirm?",
        actions: "",
    },
    Spec {
        name: "slide",
        method: Write,
        description: "Manage slides by slide_id. Indices start at zero. Deleting content requires confirm=true.",
        params: "slide-id? index? layout-part? hidden? fill? transition? confirm?",
        actions: "add duplicate delete reorder hidden background layout transition",
    },
    Spec {
        name: "shape",
        method: Write,
        description: "Edit shapes by ID. Transform coordinates are EMUs. Colors are hex RGB.",
        params: "slide-id shape-id? shape-ids? index? name? preset? text? fill? color? size-pt? bold? alt-desc? alt-title? xfrm? picture-path? start-id? end-id?",
        actions: "add update move z-order delete group ungroup picture connector",
    },
    Spec {
        name: "text",
        method: Write,
        description: "Set shape text, replace deck-wide, or link a run by zero-based paragraph and run.",
        params: "slide-id? shape-id? text? color? size-pt? bold? find? replace? url? target-slide-id? paragraph? run?",
        actions: "set replace hyperlink",
    },
    Spec {
        name: "notes",
        method: Write,
        description: "Set or clear speaker notes.",
        params: "slide-id text?",
        actions: "set clear",
    },
    Spec {
        name: "chart",
        method: Write,
        description: "Omit shape_id to create. Series update the embedded workbook. Scatter uses x_values.",
        params: "slide-id shape-id? xfrm? title? style? kind? grouping? series?",
        actions: "upsert delete",
    },
    Spec {
        name: "fill",
        method: Write,
        description: "Replace {{key}} placeholders using key/value pairs.",
        params: "values",
        actions: "",
    },
];
pub fn fields(spec: &Spec) -> impl Iterator<Item = &'static str> {
    let save = if spec.method == Write && spec.name != "new" {
        "output-path? strip-signatures? strip-macros? allow-macro-loss? force-unprotect?"
    } else {
        ""
    };
    std::iter::once("path")
        .chain((!spec.actions.is_empty()).then_some("action"))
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
            "kind" => choices("col bar line area pie doughnut scatter"),
            "grouping" => choices("standard clustered stacked percent-stacked"),
            "confirm" | "hidden" | "bold" | "strip_signatures" | "strip_macros"
            | "allow_macro_loss" | "force_unprotect" | "flip_h" | "flip_v" | "advance_on_click" => {
                json!({"type":"boolean"})
            }
            "slide_id" | "shape_id" | "start_id" | "end_id" | "target_slide_id" | "index"
            | "paragraph" | "run" | "offset" | "char_offset" | "style" | "duration_ms"
            | "advance_ms" => json!({"type":"integer","minimum":0,"maximum":u32::MAX}),
            "off_x" | "off_y" | "rot_60k" => json!({"type":"integer"}),
            "ext_cx" | "ext_cy" => json!({"type":"integer","minimum":0}),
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
            "shape_ids" => {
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
                    .filter(|s| s.method == Write && !matches!(s.name, "edit" | "new"))
                    .map(|s| {
                        let mut item = object(
                            (!s.actions.is_empty())
                                .then_some("action")
                                .into_iter()
                                .chain(s.params.split_whitespace()),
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
