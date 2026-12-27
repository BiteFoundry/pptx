//! Presentation tools over stdio and HTTP MCP.
//!
//! [`catalog`] publishes 7 tools. This module rewrites their calls as the flat, kebab-case
//! operations of [`api::execute`], which the CLI and HTTP API share.

pub mod catalog;

use std::path::Path;

use crate::{
    api::{self, schemas, Extras},
    export::base64,
    ops::{self, bad, OpsError, PathScope},
};
use anyhow::Result;
use bitefoundry_mcp::{
    invalid_op_params_error, op_failed_error, run_stdio, BoxFuture, McpError, McpHandler,
    McpServerConfig, McpToolDef, OpSpec, ToolCallOutput, ToolCallResponse,
    DEFAULT_MAX_OUTPUT_CHARS,
};
use bitefoundry_serve::studio_bridge::{
    fetch_selection, post_goto, trim_text_preview, StudioClientError,
};
use catalog::{CATALOG, TOOLS};
use serde_json::{json, Map, Value};

pub const SERVER_NAME: &str = "pptx";
const INSTRUCTIONS: &str = "Reads and edits .pptx and .pptm decks. Call pptx_help for the op list, then pptx_help with op and action for a schema and a full example. Read with pptx_get and pptx_inspect; slide IDs come from pptx_inspect op=outline and shape IDs from pptx_get. Send related changes as one pptx_edit ops list, which saves once or not at all. Errors name the failing op_index.";

#[derive(Clone)]
pub struct PptxMcp {
    scope: PathScope,
    max_output_chars: usize,
}

impl PptxMcp {
    pub fn new(scope: PathScope) -> Self {
        Self {
            scope,
            max_output_chars: DEFAULT_MAX_OUTPUT_CHARS,
        }
    }

    pub fn with_max_output_chars(mut self, max: usize) -> Self {
        self.max_output_chars = max;
        self
    }

    /// The tool's JSON, and the PNGs it drew as image blocks.
    fn call(&self, name: &str, args: Value) -> Result<ToolCallResponse, McpError> {
        let mut images = Vec::new();
        let output = self.run(name, args, &mut images)?;
        let add = |r: ToolCallResponse, png: &Vec<u8>| r.with_image("image/png", base64(png));
        Ok(images.iter().fold(output.into(), add))
    }

    fn run(
        &self,
        name: &str,
        mut args: Value,
        images: &mut Vec<Vec<u8>>,
    ) -> Result<ToolCallOutput, McpError> {
        match name {
            "pptx_inspect" => return Ok(self.fit_error(self.inspect(&args, images))),
            "pptx_edit" => return Ok(self.fit_error(self.edit(args))),
            _ => {}
        }
        let tool = TOOLS
            .iter()
            .find(|t| t.name == name)
            .ok_or_else(|| McpError::unknown_tool(name))?;
        if let Err(e) = schemas::validate("arguments", &args, &tool.input_schema) {
            return Ok(ToolCallOutput::error(e.to_string()));
        }
        let op = match name {
            "pptx_help" => {
                return Ok(CATALOG.help(args["op"].as_str(), args["action"].as_str()));
            }
            "pptx_new" => {
                args = json!({"path":args["output_path"]});
                "new"
            }
            _ => name.trim_start_matches("pptx_"),
        };
        let mut call = || {
            let mut extras = if op == "export" {
                export_extras(&mut args)?
            } else {
                Extras::default()
            };
            let max = self.max_output_chars;
            let output = api::execute_with(&self.scope, op, &args, max, &mut extras)?;
            *images = extras.images;
            Ok(output)
        };
        match call() {
            Err(OpsError::BadRequest(message)) => Ok(ToolCallOutput::error(message)),
            other => other.map_err(Into::into),
        }
    }

    /// Drops the optional `error.schema` from an error over the output budget, which would
    /// otherwise be cut down to a truncation marker without `op_index`, `message` and `hint`.
    fn fit_error(&self, output: ToolCallOutput) -> ToolCallOutput {
        if !output.is_error || output.text.chars().count() <= self.max_output_chars {
            return output;
        }
        let mut content = output.structured_content.clone().unwrap_or_default();
        let error = content.get_mut("error").and_then(Value::as_object_mut);
        if error.and_then(|e| e.remove("schema")).is_none() {
            return output;
        }
        ToolCallOutput::text(content.to_string())
            .with_structured_content(content)
            .with_error(true)
    }

    fn inspect(&self, args: &Value, images: &mut Vec<Vec<u8>>) -> ToolCallOutput {
        let spec = match CATALOG.validate_inspect_request(args) {
            Ok(spec) => spec,
            Err(output) => return output,
        };
        let mut flat = flat_params(spec, &args["params"]);
        let draws = ["slide_ids", "inline_image", "grid"];
        let result = if spec.op == "slide_preview" && draws.iter().any(|k| flat.contains_key(*k)) {
            let path = self
                .scope
                .resolve(args["path"].as_str().unwrap_or_default());
            path.and_then(|p| api::preview_images(&p, &json!(flat), self.max_output_chars, images))
                .and_then(|v| ToolCallOutput::json_structured(&v).map_err(bad))
        } else if spec.op == "diff" {
            let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
            let (path, other) = (text(&args["path"]), text(&flat["other"]));
            ops::diff(
                &self.scope,
                &path,
                &other,
                flat.get("detail") == Some(&json!(true)),
            )
            .and_then(|v| ToolCallOutput::json_structured(&v).map_err(bad))
        } else if matches!(spec.op.as_str(), "raw" | "validate") {
            let path = args["path"].as_str().unwrap_or_default();
            let value = match spec.op.as_str() {
                "raw" => ops::raw(&self.scope, path, &json!(flat), self.max_output_chars),
                _ => ops::validate(&self.scope, path),
            };
            value.and_then(|v| ToolCallOutput::json_structured(&v).map_err(bad))
        } else if spec.op == "selection" {
            self.selection(&args["path"])
        } else {
            let path = args.get("dir").unwrap_or(&args["path"]);
            flat.insert("path".into(), path.clone());
            let args = Value::Object(flat);
            api::execute(&self.scope, &kebab(&spec.op), &args, self.max_output_chars)
        };
        result.unwrap_or_else(|e| failed(None, Some(spec), &e))
    }

    /// What the Studio that has `path` open shows. Over the output budget only the text shrinks.
    fn selection(&self, path: &Value) -> ops::Result<ToolCallOutput> {
        let path = self.scope.resolve(path.as_str().unwrap_or_default())?;
        let snapshot = fetch_selection("pptx", &path).map_err(studio_error)?;
        let mut value = serde_json::to_value(snapshot).map_err(bad)?;
        trim_text_preview(&mut value, self.max_output_chars);
        ToolCallOutput::json_structured(&value).map_err(bad)
    }

    /// Move the view of the Studio that has `path` open. The file is neither read nor saved.
    fn goto(&self, path: &Value, target: &Value) -> ops::Result<ToolCallOutput> {
        let path = self.scope.resolve(path.as_str().unwrap_or_default())?;
        let shown = post_goto("pptx", &path, target).map_err(studio_error)?;
        ToolCallOutput::json_structured(&shown).map_err(bad)
    }

    fn edit(&self, mut args: Value) -> ToolCallOutput {
        apply_defaults(&mut args);
        let specs = match CATALOG.validate_edit_request(&args) {
            Ok(specs) => specs,
            Err(output) => return output,
        };
        if specs[0].op == "goto" {
            let result = self.goto(&args["path"], &args["ops"][0]["params"]);
            return result.unwrap_or_else(|e| failed(Some(0), Some(specs[0]), &e));
        }
        let mut root = args.as_object().cloned().unwrap_or_default();
        let ops = root.remove("ops").unwrap_or_default();
        let mut edits: Vec<_> = (specs.iter().zip(ops.as_array().into_iter().flatten()))
            .map(|(spec, item)| flat_params(spec, &item["params"]))
            .collect();
        // These run as their own operation, the rest through one `edit` batch.
        let direct = match specs[0].op.as_str() {
            "index" | "sanitize" => true,
            "import_markdown" if specs.len() == 1 => self.is_missing(&root["path"]),
            _ => false,
        };
        let name = if direct {
            if let Some(dir) = root.remove("dir") {
                root.insert("path".into(), dir);
            }
            if specs[0].op == "import_markdown" {
                root.remove("confirm");
            }
            root.append(&mut edits[0]);
            kebab(&specs[0].op)
        } else {
            let mut items = Vec::new();
            for (i, (spec, mut item)) in specs.iter().zip(edits).enumerate() {
                item.insert("op".into(), kebab(&spec.op).into());
                let item = Value::Object(item);
                if let Err(e) = schemas::validate_edit(&item) {
                    let action = spec.action.as_deref();
                    let schema = Some(json!({"params_schema":spec.params_schema}));
                    let (message, hint) = (e.to_string(), help_hint(spec));
                    return invalid_op_params_error(
                        Some(i),
                        &spec.op,
                        action,
                        message,
                        hint,
                        schema,
                    );
                }
                items.push(item);
            }
            root.insert("edits".into(), items.into());
            "edit".into()
        };
        let mut extras = Extras::default();
        let args = Value::Object(root);
        api::execute_with(
            &self.scope,
            &name,
            &args,
            self.max_output_chars,
            &mut extras,
        )
        .unwrap_or_else(|e| {
            // A direct op is the whole request, so any failure is its own.
            let at = if direct { Some(0) } else { extras.failed };
            let only = (specs.len() == 1).then_some(0);
            failed(at, at.or(only).map(|i| specs[i]), &e)
        })
    }

    fn is_missing(&self, path: &Value) -> bool {
        let path = self.scope.resolve(path.as_str().unwrap_or_default());
        path.is_ok_and(|p| matches!(p.try_exists(), Ok(false)))
    }
}

fn studio_error(err: StudioClientError) -> OpsError {
    OpsError::Conflict(err.to_string())
}

fn kebab(name: &str) -> String {
    name.replace('_', "-")
}

/// `table` without an action means `set`, and a root `confirm` also approves `sanitize`.
fn apply_defaults(args: &mut Value) {
    let confirmed = args["confirm"] == true;
    let ops = args.get_mut("ops").and_then(Value::as_array_mut);
    for item in ops.into_iter().flatten() {
        if item["op"] == "table" && item.get("action").is_none() {
            item["action"] = json!("set");
        }
        if confirmed && item["op"] == "sanitize" {
            if let Some(params) = item.get_mut("params").and_then(Value::as_object_mut) {
                params.entry("confirm").or_insert(json!(true));
            }
        }
    }
}

/// The arguments [`api::execute`] takes for a validated `action` and `params`.
/// Takes the arguments of `pptx_export` that the CLI and HTTP operation does not have.
fn export_extras(args: &mut Value) -> ops::Result<Extras> {
    let mut take = |key: &str| args.as_object_mut().and_then(|a| a.remove(key));
    let grid = take("grid").map(|v| api::grid(&v)).transpose()?;
    let inline_image = match take("inline_image") {
        None => false,
        Some(v) => (v.as_bool()).ok_or_else(|| bad("inline_image must be true or false"))?,
    };
    if (grid.is_some() || inline_image) && args["format"] != "png" {
        return Err(bad("grid and inline_image need format png"));
    }
    Ok(Extras {
        grid,
        inline_image,
        ..Default::default()
    })
}

fn flat_params(spec: &OpSpec, params: &Value) -> Map<String, Value> {
    let mut flat = params.as_object().cloned().unwrap_or_default();
    if let Some(Value::Object(vars)) = flat.remove("vars") {
        let values = vars.into_iter();
        let values = values.map(|(key, value)| json!({"key":key,"value":value}));
        flat.insert("values".into(), values.collect());
    }
    if let Some(action) = &spec.action {
        flat.insert("action".into(), kebab(action).into());
    }
    flat
}

fn help_hint(spec: &OpSpec) -> String {
    let mut args = json!({"op":spec.op});
    if let Some(action) = &spec.action {
        args["action"] = json!(action);
    }
    format!("pptx_help {args} has the schema and a full example.")
}

/// A valid request that failed while running. Without `spec` a whole batch failed.
fn failed(op_index: Option<usize>, spec: Option<&OpSpec>, err: &OpsError) -> ToolCallOutput {
    let Some(spec) = spec else {
        let hint = "The batch failed while opening or saving, not in one op. Check path, output_path and the save flags. Create a missing deck with pptx_new or a lone import_markdown op.";
        return op_failed_error(op_index, "edit", None, err.to_string(), hint, None);
    };
    let schema =
        matches!(err, OpsError::BadRequest(_)).then(|| json!({"params_schema":spec.params_schema}));
    let (action, hint) = (spec.action.as_deref(), help_hint(spec));
    op_failed_error(op_index, &spec.op, action, err.to_string(), hint, schema)
}

impl From<OpsError> for McpError {
    fn from(err: OpsError) -> Self {
        match err {
            OpsError::Conflict(message) => Self::coded("409", message),
            other => Self::invalid_params(other.to_string()),
        }
    }
}

impl McpHandler for PptxMcp {
    fn tools(&self) -> &[McpToolDef] {
        &TOOLS
    }

    fn call_tool<'a>(
        &'a self,
        name: &'a str,
        raw: Value,
    ) -> BoxFuture<'a, Result<ToolCallOutput, McpError>> {
        Box::pin(async move {
            let response = self.call_tool_response(name, raw).await;
            response.map(ToolCallResponse::into_output)
        })
    }

    fn call_tool_response<'a>(
        &'a self,
        name: &'a str,
        raw: Value,
    ) -> BoxFuture<'a, Result<ToolCallResponse, McpError>> {
        Box::pin(async move {
            let this = self.clone();
            let name = name.to_owned();
            tokio::task::spawn_blocking(move || this.call(&name, raw))
                .await
                .map_err(|_| McpError::internal("presentation task failed"))?
        })
    }
}

/// The server configuration shared by stdio and HTTP `/mcp`.
pub fn config(read_only: bool) -> McpServerConfig {
    McpServerConfig::new(SERVER_NAME, env!("CARGO_PKG_VERSION"))
        .with_read_only(read_only)
        .with_instructions(INSTRUCTIONS)
}

pub async fn run(read_only: bool, root: Option<&Path>, max_output_chars: usize) -> Result<()> {
    let handler = PptxMcp::new(PathScope::new(root)?).with_max_output_chars(max_output_chars);
    Ok(run_stdio(
        config(read_only).with_max_output_chars(max_output_chars),
        handler,
    )
    .await?)
}
