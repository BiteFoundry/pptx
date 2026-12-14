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

pub fn execute(scope: &PathScope, name: &str, a: &Value, max: usize) -> Result<ToolCallOutput> {
    let i = schemas::SPECS
        .iter()
        .position(|s| s.name == name)
        .ok_or_else(|| bad("unknown tool"))?;
    schemas::validate(name, a, &TOOLS[i].input_schema)?;
    let path = scope.resolve(a["path"].as_str().unwrap())?;
    let write = schemas::SPECS[i].method == schemas::Method::Write;
    if write && max < 4 {
        return Err(bad("need at least 4 output characters for a write result"));
    }
    let value = if write {
        write::run(scope, &path, name, a)?
    } else {
        read::run(&path, name, a, max)?
    };
    let output = ToolCallOutput::json_structured(&value).map_err(bad)?;
    if output.text.chars().count() > max {
        if !write {
            return Err(bad("raise --max-output-chars for this response"));
        }
        return ToolCallOutput::json_structured(&true).map_err(bad);
    }
    Ok(output)
}
