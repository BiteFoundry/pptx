use crate::{
    api::{
        self,
        schemas::{fields, Method, SPECS},
    },
    mcp,
    ops::PathScope,
    serve,
};
use anyhow::{bail, Result};
use bitefoundry_mcp::DEFAULT_MAX_OUTPUT_CHARS;
use clap::{Arg, ArgAction, ArgMatches, Command, CommandFactory};
use serde_json::{json, Value};
use std::path::PathBuf;

pub struct Cli;
impl CommandFactory for Cli {
    fn command() -> Command {
        let flag = |k: &'static str| Arg::new(k).long(k).action(ArgAction::SetTrue).global(true);
        let mut cmd = Command::new("pptx")
            .version(env!("CARGO_PKG_VERSION"))
            .about(env!("CARGO_PKG_DESCRIPTION"))
            .arg(flag("json").help("Print compact JSON"))
            .arg(flag("read-only").help("Disable file writes"))
            .arg(
                Arg::new("root")
                    .long("root")
                    .global(true)
                    .value_parser(clap::value_parser!(PathBuf)),
            )
            .arg(
                Arg::new("max-output-chars")
                    .long("max-output-chars")
                    .global(true)
                    .value_parser(clap::value_parser!(usize)),
            )
            .subcommand(
                Command::new("open")
                    .arg(Arg::new("file"))
                    .about("Interactive Slide Studio preview"),
            )
            .subcommand(Command::new("mcp").about("Run stdio MCP"))
            .subcommand(
                Command::new("serve")
                    .about("Run loopback HTTP and MCP")
                    .arg(Arg::new("host").long("host").default_value("127.0.0.1"))
                    .arg(
                        Arg::new("port")
                            .long("port")
                            .default_value("0")
                            .value_parser(clap::value_parser!(u16)),
                    ),
            );
        for (i, s) in SPECS.iter().enumerate() {
            let mut sub = Command::new(s.name).about(s.description).arg(
                Arg::new("args")
                    .long("args")
                    .value_name("JSON")
                    .help("Tool arguments as one JSON object"),
            );
            for field in fields(s) {
                let k = field.trim_end_matches('?');
                let mut arg = Arg::new(k);
                if k != "path" {
                    arg = arg.long(k);
                    let prop = &api::TOOLS[i].input_schema["properties"][k.replace('-', "_")];
                    match prop["type"].as_str() {
                        Some("boolean") => {
                            arg = arg
                                .num_args(0..=1)
                                .require_equals(true)
                                .default_missing_value("true")
                        }
                        Some("array" | "object") => arg = arg.value_name("JSON"),
                        _ => {}
                    }
                    if k == "action" {
                        arg = arg.help(s.actions)
                    }
                }
                sub = sub.arg(arg)
            }
            cmd = cmd.subcommand(sub);
        }
        cmd
    }

    fn command_for_update() -> Command {
        Self::command()
    }
}

pub async fn run(cli: ArgMatches) -> Result<()> {
    let root = cli.get_one::<PathBuf>("root").map(PathBuf::as_path);
    let ro = cli.get_flag("read-only");
    let max = *cli
        .get_one::<usize>("max-output-chars")
        .unwrap_or(&DEFAULT_MAX_OUTPUT_CHARS);
    let (name, m) = match cli.subcommand() {
        None | Some(("open", _)) => {
            println!("Interactive HiDPI Slide Studio arrives in v0.2.0. Run pptx --help for presentation commands.");
            return Ok(());
        }
        Some(("mcp", _)) => return mcp::run(ro, root, max).await,
        Some(("serve", s)) => {
            return serve::run(
                s.get_one::<String>("host").unwrap().clone(),
                *s.get_one::<u16>("port").unwrap(),
                ro,
                root,
                max,
            )
            .await
        }
        Some(pair) => pair,
    };
    let (i, s) = SPECS
        .iter()
        .enumerate()
        .find(|(_, s)| s.name == name)
        .unwrap();
    if ro && s.method == Method::Write {
        bail!("writes disabled by --read-only")
    }
    let mut args = m
        .get_one::<String>("args")
        .map(|s| serde_json::from_str::<Value>(s))
        .transpose()?
        .unwrap_or(json!({}));
    if !args.is_object() {
        bail!("--args expects an object")
    }
    for field in fields(s) {
        let k = field.trim_end_matches('?');
        if let Some(raw) = m.get_one::<String>(k) {
            let key = k.replace('-', "_");
            if args.get(&key).is_some() {
                bail!("duplicate argument {key}")
            }
            args[&key] = if api::TOOLS[i].input_schema["properties"][&key]["type"] == "string" {
                json!(raw)
            } else {
                serde_json::from_str(raw)?
            };
        }
    }
    let out = api::execute(&PathScope::new(root)?, name, &args, max)?;
    if !cli.get_flag("json") {
        let pretty = serde_json::to_string_pretty(&out.structured_content)?;
        if pretty.chars().count() <= max {
            println!("{pretty}");
            return Ok(());
        }
    }
    println!("{}", out.text);
    Ok(())
}
