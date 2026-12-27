mod read;
pub mod schemas;
mod write;

pub(crate) use read::preview_images;

use crate::ops::{bad, PathScope, Result};
use bitefoundry_mcp::{McpToolDef, ToolCallOutput};
use bitefoundry_media::contact_sheet::GridCols;
use serde_json::Value;
use std::sync::LazyLock;

pub static TOOLS: LazyLock<Vec<McpToolDef>> = LazyLock::new(schemas::tools);
pub(crate) fn parse_field(schema: &Value, key: &str, raw: &str) -> Result<Value> {
    match schema["properties"][key]["type"].as_str() {
        Some("string") => Ok(Value::String(raw.into())),
        Some(_) => serde_json::from_str(raw).map_err(bad),
        None => Err(bad(format!("unknown field {key}"))),
    }
}

/// What a call asks for and leaves behind beyond the arguments and JSON all transports share.
#[derive(Default)]
pub(crate) struct Extras {
    /// The 0-based index of the edit that failed. Errors from opening or saving the deck leave
    /// it `None`.
    pub failed: Option<usize>,
    /// Export PNG slides as one contact sheet.
    pub grid: Option<GridCols>,
    /// Keep the exported PNGs in `images`.
    pub inline_image: bool,
    pub images: Vec<Vec<u8>>,
}

/// `grid`: `"auto"` or a number of columns.
pub(crate) fn grid(v: &Value) -> Result<GridCols> {
    match v.as_u64() {
        Some(cols) => GridCols::from_usize(cols as usize).map_err(bad),
        None if v == "auto" => Ok(GridCols::Auto),
        None => Err(bad(
            "grid must be \"auto\" or a whole number of columns, 1 or more",
        )),
    }
}

const MIN_WRITE_RESPONSE_CHARS: usize = r#"{"ok":true,"truncated":true}"#.len();

pub fn execute(scope: &PathScope, name: &str, a: &Value, max: usize) -> Result<ToolCallOutput> {
    execute_with(scope, name, a, max, &mut Extras::default())
}

pub(crate) fn execute_with(
    scope: &PathScope,
    name: &str,
    a: &Value,
    max: usize,
    extras: &mut Extras,
) -> Result<ToolCallOutput> {
    let i = schemas::SPECS
        .iter()
        .position(|s| s.name == name)
        .ok_or_else(|| bad("unknown tool"))?;
    schemas::validate(name, a, &TOOLS[i].input_schema)?;
    let path = scope.resolve(a["path"].as_str().unwrap())?;
    let write = schemas::SPECS[i].method == schemas::Method::Write;
    let inline_markdown =
        name == "export" && a["format"] == "markdown" && a.get("output_path").is_none();
    const MARKDOWN_LIMIT: &str = "raise --max-output-chars or pass output_path";
    if write && max < MIN_WRITE_RESPONSE_CHARS {
        if inline_markdown {
            return Err(bad(MARKDOWN_LIMIT));
        }
        return Err(bad(format!(
            "need at least {MIN_WRITE_RESPONSE_CHARS} output characters for a write result"
        )));
    }
    let value = if write {
        write::run(scope, &path, name, a, extras)?
    } else {
        read::run(&path, name, a, max)?
    };
    let output = ToolCallOutput::json_structured(&value).map_err(bad)?;
    if output.text.chars().count() > max {
        if !write {
            return Err(bad("raise --max-output-chars for this response"));
        }
        if inline_markdown {
            return Err(bad(MARKDOWN_LIMIT));
        }
        let mut cut = serde_json::json!({"ok":true,"truncated":true});
        if let Some(warnings) = value.get("warnings") {
            cut["warnings"] = warnings.clone();
            if cut.to_string().chars().count() > max {
                cut.as_object_mut().unwrap().remove("warnings");
            }
        }
        return ToolCallOutput::json_structured(&cut).map_err(bad);
    }
    Ok(output)
}
