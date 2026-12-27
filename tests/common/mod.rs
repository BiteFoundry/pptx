use axum::{body::Body, http::Request, Router};
use http_body_util::BodyExt;
use pptx_cli::{ops::PathScope, serve};
use serde_json::{json, Value};
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};
use tower::ServiceExt;
const BIN: &str = env!("CARGO_BIN_EXE_pptx");

// Keep the in-process router and all subprocesses on the same private index.
pub fn isolated_index(test: &str) -> anyhow::Result<bool> {
    if std::env::var_os("PPTX_INDEX_TEST_CHILD").is_some() {
        return Ok(true);
    }
    let dir = tempfile::tempdir()?;
    let status = Command::new(std::env::current_exe()?)
        .args(["--exact", test, "--nocapture"])
        .env("PPTX_INDEX_TEST_CHILD", "1")
        .env("PPTX_DATA_DIR", dir.path())
        .status()?;
    assert!(status.success());
    Ok(false)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Transport {
    Cli,
    Http,
    StdioMcp,
    Stream,
}
/// The MCP tool and arguments for a CLI or HTTP operation and its flat arguments.
pub fn mcp_call(name: &str, args: &Value) -> (String, Value) {
    const ROOT: [&str; 6] = [
        "path",
        "output_path",
        "strip_signatures",
        "strip_macros",
        "allow_macro_loss",
        "force_unprotect",
    ];
    let snake = |s: &str| s.replace('-', "_");
    let mut args = args.as_object().unwrap().clone();
    let item = |op: &str, mut params: serde_json::Map<String, Value>| {
        let mut item = json!({"op":snake(op)});
        if let Some(action) = params.remove("action") {
            item["action"] = json!(snake(action.as_str().unwrap()));
        }
        if let Some(Value::Array(values)) = params.remove("values") {
            let vars = values.iter();
            let vars = vars.map(|v| (v["key"].as_str().unwrap().to_owned(), v["value"].clone()));
            params.insert("vars".into(), Value::Object(vars.collect()));
        }
        if !params.is_empty() {
            item["params"] = Value::Object(params);
        }
        item
    };
    let read = pptx_cli::api::TOOLS
        .iter()
        .any(|t| t.is_read_only() && t.name == format!("pptx_{name}"));
    let (tool, args) = match name {
        "get" | "export" | "print" => (name, Value::Object(args)),
        "new" => (name, json!({"output_path":args["path"]})),
        "index" => ("edit", json!({"dir":args["path"],"ops":[{"op":"index"}]})),
        "edit" => {
            let edits = args.remove("edits").unwrap_or_default();
            args.insert(
                "ops".into(),
                (edits.as_array().into_iter().flatten())
                    .map(|edit| {
                        let mut edit = edit.as_object().unwrap().clone();
                        let op = edit.remove("op").unwrap();
                        item(op.as_str().unwrap(), edit)
                    })
                    .collect(),
            );
            (name, Value::Object(args))
        }
        _ if read => {
            let path = args.remove("path").unwrap();
            let mut call = item(name, args);
            call[if name == "search" { "dir" } else { "path" }] = path;
            ("inspect", call)
        }
        _ => {
            let (root, params) = args.into_iter().partition(|(k, _)| ROOT.contains(&&**k));
            let mut root = Value::Object(root);
            root["ops"] = json!([item(name, params)]);
            ("edit", root)
        }
    };
    (format!("pptx_{tool}"), args)
}

pub struct Client<'a> {
    root: &'a Path,
    app: Router,
    pub transport: Transport,
    read_only: bool,
}

impl<'a> Client<'a> {
    pub fn new(root: &'a Path, transport: Transport, read_only: bool) -> Self {
        Self {
            root,
            app: serve::router(PathScope::new(Some(root)).unwrap(), read_only),
            transport,
            read_only,
        }
    }
    pub async fn request(&self, name: &str, mut args: Value, success: bool) -> Value {
        use Transport::*;
        if args.get("path").is_none() {
            args["path"] = json!("a.pptx")
        }
        let mcp = matches!(self.transport, StdioMcp | Stream);
        let body = if mcp {
            let (tool, args) = mcp_call(name, &args);
            json!({"jsonrpc":"2.0","method":"tools/call","id":1,"params":{"name":tool,"arguments":args}})
        } else {
            args
        };
        let (ok, value): (bool, Value) = match self.transport {
            Cli | StdioMcp => {
                let mut cmd = Command::new(BIN);
                cmd.arg("--root").arg(self.root);
                if self.read_only {
                    cmd.arg("--read-only");
                }
                let output = if mcp {
                    let mut p = cmd
                        .arg("mcp")
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .spawn()
                        .unwrap();
                    writeln!(p.stdin.take().unwrap(), "{body}").unwrap();
                    p.wait_with_output().unwrap()
                } else {
                    cmd.args([name, "--json", "--args", &body.to_string()])
                        .output()
                        .unwrap()
                };
                (
                    output.status.success(),
                    serde_json::from_slice(&output.stdout)
                        .unwrap_or_else(|_| panic!("{name} {output:?}")),
                )
            }
            Http | Stream => {
                let uri = if mcp {
                    "/mcp".to_string()
                } else {
                    format!("/api/{name}")
                };
                let req = Request::post(uri)
                    .header("host", "127.0.0.1:8080")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap();
                let response = self.app.clone().oneshot(req).await.unwrap();
                let ok = response.status().is_success();
                let bytes = response.into_body().collect().await.unwrap().to_bytes();
                (ok, serde_json::from_slice(&bytes).unwrap())
            }
        };
        let passed =
            ok && (!mcp || (value.get("error").is_none() && value["result"]["isError"] != true));
        assert_eq!(
            passed, success,
            "{:?} {name} {body} -> {value}",
            self.transport
        );
        if success && mcp {
            value["result"]["structuredContent"].clone()
        } else {
            value
        }
    }
    pub async fn run(&self, name: &str, args: Value) -> Value {
        self.request(name, args, true).await
    }
    pub async fn reject(&self, name: &str, args: Value, reason: &str) {
        let result = self.request(name, args, false).await;
        assert!(
            result.to_string().contains(reason),
            "{:?} {name}: {result}",
            self.transport
        )
    }
}
