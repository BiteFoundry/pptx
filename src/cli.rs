use crate::{
    api::{
        self,
        schemas::{fields, Method, SPECS},
    },
    mcp,
    ops::{self, PathScope},
    render::fonts::set_font_dir,
    serve,
};
use anyhow::{bail, Result};
use bitefoundry_mcp::DEFAULT_MAX_OUTPUT_CHARS;
use bitefoundry_pptx::CoreProperties;
use clap::{Arg, ArgAction, ArgMatches, Args, Command, CommandFactory, FromArgMatches, ValueEnum};
use serde_json::{json, Value};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum ProtocolArg {
    #[default]
    Auto,
    Kitty,
    Sixel,
    Iterm2,
    Halfblock,
}

impl ProtocolArg {
    pub fn to_preference(self) -> bitefoundry_media::ImageProtocolPreference {
        use bitefoundry_media::ImageProtocolPreference as Pref;
        match self {
            Self::Auto => Pref::Auto,
            Self::Kitty => Pref::Kitty,
            Self::Sixel => Pref::Sixel,
            Self::Iterm2 => Pref::Iterm2,
            Self::Halfblock => Pref::Halfblock,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Args)]
pub struct UiFlags {
    /// Terminal image protocol for Slide Studio
    #[arg(long, value_enum, default_value_t = ProtocolArg::Auto)]
    pub protocol: ProtocolArg,
    /// Start in text view
    #[arg(long)]
    pub text_ui: bool,
    /// Use Korean menus and input
    #[arg(long)]
    pub ko: bool,
    /// Do not let local agents read the selection or move the view
    #[arg(long)]
    pub no_bridge: bool,
}

fn interactive(cmd: Command) -> Command {
    UiFlags::augment_args(
        cmd.arg(
            Arg::new("file")
                .value_name("FILE")
                .help("Presentation to open in Slide Studio"),
        ),
    )
}

const CORE_FIELDS: [&str; 7] = [
    "title",
    "subject",
    "creator",
    "keywords",
    "description",
    "category",
    "content-status",
];

/// Multi-file and package commands, outside the MCP catalog.
fn package_commands(read_only: bool) -> [Command; 5] {
    let path = || Arg::new("path").required(true);
    let output = || Arg::new("output-path").long("output-path");
    let overwrite = || {
        Arg::new("overwrite")
            .long("overwrite")
            .action(ArgAction::SetTrue)
    };
    let ids = || Arg::new("slide-ids").long("slide-ids").value_name("IDS");
    let mut core = Command::new("core-properties")
        .about("Read document properties, or set the ones given")
        .arg(path())
        .arg(output());
    for field in CORE_FIELDS {
        core = core.arg(Arg::new(field).long(field))
    }
    [
        Command::new("merge")
            .about("Insert slides from --source, all unless --slide-ids")
            .hide(read_only)
            .arg(path())
            .arg(Arg::new("source").long("source").required(true))
            .arg(ids())
            .arg(
                Arg::new("index")
                    .long("index")
                    .value_parser(clap::value_parser!(usize)),
            )
            .arg(output())
            .arg(overwrite()),
        Command::new("split")
            .about("Write slide groups to --output-dir as part-001.pptx and on")
            .hide(read_only)
            .arg(path())
            .arg(Arg::new("groups").long("groups").value_name("IDS;IDS"))
            .arg(
                Arg::new("every")
                    .long("every")
                    .value_parser(clap::value_parser!(usize)),
            )
            .arg(Arg::new("output-dir").long("output-dir").required(true))
            .arg(overwrite()),
        Command::new("diff")
            .about("Compare two decks; --detail lists every change")
            .arg(path())
            .arg(Arg::new("other").required_unless_present("other-path"))
            .arg(Arg::new("other-path").long("other").conflicts_with("other"))
            .arg(Arg::new("detail").long("detail").action(ArgAction::SetTrue)),
        core,
        Command::new("custom-show")
            .about("List, upsert or delete custom shows")
            .arg(path())
            .arg(
                Arg::new("action")
                    .long("action")
                    .value_parser(["list", "upsert", "delete"])
                    .default_value("list"),
            )
            .arg(
                Arg::new("id")
                    .long("id")
                    .value_parser(clap::value_parser!(u32)),
            )
            .arg(Arg::new("name").long("name"))
            .arg(ids())
            .arg(output()),
    ]
}

/// Slide IDs as `256,257` or `[256,257]`.
fn slide_ids(raw: &str) -> Result<Vec<u32>> {
    raw.trim_matches(|c: char| c == '[' || c == ']' || c.is_whitespace())
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| Ok(s.parse()?))
        .collect()
}

fn run_package(scope: &PathScope, name: &str, m: &ArgMatches, ro: bool) -> Result<Value> {
    let s = |k: &str| m.get_one::<String>(k).map(String::as_str);
    let ids = |k: &str| slide_ids(s(k).unwrap_or_default());
    let write = match name {
        "core-properties" => CORE_FIELDS.iter().any(|f| s(f).is_some()),
        "custom-show" => s("action") != Some("list"),
        "diff" => false,
        _ => true,
    };
    if ro && write {
        bail!("writes disabled by --read-only")
    }
    let path = s("path").unwrap();
    Ok(match name {
        "merge" => ops::merge(
            scope,
            path,
            s("source").unwrap(),
            &ids("slide-ids")?,
            m.get_one("index").copied(),
            s("output-path"),
            m.get_flag("overwrite"),
        )?,
        "split" => {
            let groups = s("groups")
                .map(|g| g.split(';').map(slide_ids).collect::<Result<_>>())
                .transpose()?
                .unwrap_or_default();
            ops::split(
                scope,
                path,
                groups,
                m.get_one("every").copied(),
                s("output-dir").unwrap(),
                m.get_flag("overwrite"),
            )?
        }
        "diff" => ops::diff(
            scope,
            path,
            s("other").or(s("other-path")).unwrap(),
            m.get_flag("detail"),
        )?,
        "core-properties" => {
            let field = |k: &str| s(k).map(String::from);
            let patch = CoreProperties {
                title: field("title"),
                subject: field("subject"),
                creator: field("creator"),
                keywords: field("keywords"),
                description: field("description"),
                category: field("category"),
                content_status: field("content-status"),
                ..Default::default()
            };
            ops::core_properties(scope, path, patch, s("output-path"))?
        }
        _ => ops::custom_show(
            scope,
            path,
            s("action").unwrap(),
            m.get_one("id").copied(),
            s("name").map(String::from),
            ids("slide-ids")?,
            s("output-path"),
        )?,
    })
}

pub struct Cli;
impl CommandFactory for Cli {
    fn command() -> Command {
        let flag = |k: &'static str| Arg::new(k).long(k).action(ArgAction::SetTrue).global(true);
        let mut cmd = interactive(Command::new("pptx"))
            .version(env!("CARGO_PKG_VERSION"))
            .about(env!("CARGO_PKG_DESCRIPTION"))
            .arg(flag("json").help("Print compact JSON"))
            .arg(flag("read-only").help("Disable file writes"))
            .arg(
                Arg::new("root")
                    .long("root")
                    .help("Restrict input and output paths to this directory")
                    .global(true)
                    .value_parser(clap::value_parser!(PathBuf)),
            )
            .arg(
                Arg::new("font-dir")
                    .long("font-dir")
                    .value_name("DIR")
                    .help("Also load the fonts in this directory [env: BITEFOUNDRY_FONT_DIR]")
                    .global(true)
                    .value_parser(clap::value_parser!(PathBuf)),
            )
            .arg(
                Arg::new("max-output-chars")
                    .long("max-output-chars")
                    .help("Limit each tool response to this many characters")
                    .global(true)
                    .value_parser(clap::value_parser!(usize)),
            )
            .subcommand(interactive(Command::new("open").about("Open Slide Studio")))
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
        let read_only = std::env::args_os().any(|arg| arg == "--read-only");
        for (i, s) in SPECS.iter().enumerate() {
            let mut sub = Command::new(s.name)
                .hide(read_only && s.method == Method::Write)
                .about(s.description)
                .arg(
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
                        arg = arg.help(s.actions);
                    } else if let Some(values) = prop["enum"].as_array() {
                        let list: Vec<&str> = values.iter().filter_map(Value::as_str).collect();
                        if !list.is_empty() {
                            arg = arg.help(list.join(" | "));
                        }
                    }
                }
                sub = sub.arg(arg)
            }
            cmd = cmd.subcommand(sub);
        }
        cmd.subcommands(package_commands(read_only))
    }

    fn command_for_update() -> Command {
        Self::command()
    }
}

/// The Studio flags of `pptx [FILE]` or `pptx open [FILE]`. `--no-bridge` counts on either side
/// of `open`.
pub fn ui_flags(cli: &ArgMatches) -> Result<UiFlags> {
    let mut flags = UiFlags::from_arg_matches(cli.subcommand_matches("open").unwrap_or(cli))?;
    flags.no_bridge |= cli.get_flag("no_bridge");
    Ok(flags)
}

pub async fn run(cli: ArgMatches) -> Result<()> {
    if cli.subcommand().is_some() && cli.contains_id("file") {
        bail!("use a file or a subcommand")
    }
    let env = || std::env::var_os("BITEFOUNDRY_FONT_DIR").filter(|dir| !dir.is_empty());
    let font_dir = cli.get_one::<PathBuf>("font-dir").cloned();
    if let Some(dir) = font_dir.or_else(|| env().map(PathBuf::from)) {
        set_font_dir(&dir)?;
    }
    let root = cli.get_one::<PathBuf>("root").map(PathBuf::as_path);
    let ro = cli.get_flag("read-only");
    let max = *cli
        .get_one::<usize>("max-output-chars")
        .unwrap_or(&DEFAULT_MAX_OUTPUT_CHARS);
    let (name, m) = match cli.subcommand() {
        None | Some(("open", _)) => {
            let args = cli.subcommand_matches("open").unwrap_or(&cli);
            let flags = ui_flags(&cli)?;
            let scope = PathScope::new(root)?;
            let file = args
                .get_one::<String>("file")
                .map(|path| scope.resolve(path))
                .transpose()?;
            if ro || root.is_some() {
                return crate::studio::run_scoped(file.as_deref(), flags, scope, ro);
            }
            return crate::studio::run_studio(file.as_deref(), flags);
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
    if package_commands(false).iter().any(|c| c.get_name() == name) {
        let value = run_package(&PathScope::new(root)?, name, m, ro)?;
        let compact = value.to_string();
        if compact.chars().count() > max {
            bail!("raise --max-output-chars for this response")
        }
        let pretty = serde_json::to_string_pretty(&value)?;
        let fits = !cli.get_flag("json") && pretty.chars().count() <= max;
        println!("{}", if fits { pretty } else { compact });
        return Ok(());
    }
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
            args[&key] = api::parse_field(&api::TOOLS[i].input_schema, &key, raw)?;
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
