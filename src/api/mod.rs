mod read;
pub mod schemas;
mod write;

use crate::ops::{bad, PathScope, Result};
use bitefoundry_mcp::{McpToolDef, ToolCallOutput};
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

const MIN_WRITE_RESPONSE_CHARS: usize = r#"{"ok":true,"truncated":true}"#.len();

pub fn execute(scope: &PathScope, name: &str, a: &Value, max: usize) -> Result<ToolCallOutput> {
    execute_tracked(scope, name, a, max, &mut None)
}

/// [`execute`], leaving the 0-based index of the edit that failed in `failed`. Errors from
/// opening or saving the deck leave it `None`.
pub(crate) fn execute_tracked(
    scope: &PathScope,
    name: &str,
    a: &Value,
    max: usize,
    failed: &mut Option<usize>,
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
        write::run(scope, &path, name, a, failed)?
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
        return ToolCallOutput::json_structured(&serde_json::json!({"ok":true,"truncated":true}))
            .map_err(bad);
    }
    Ok(output)
}
