//! The command line: `ciplink-server run | dump-tags | types | service`.

use std::path::{Path, PathBuf};

use clap::{Parser, Subcommand, ValueEnum};

use std::collections::HashMap;

use serde_json::{Map, Value as Json, json};

use crate::plc::{Catalog, Kind, Node};
use crate::{codegen, config, logging, service};

#[derive(Parser)]
#[command(
    name = "ciplink-server",
    version,
    about = "Serves PLC tag values to web apps over a WebSocket"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Serve tag values over a WebSocket.
    Run {
        #[arg(long, default_value = "tagserver.toml")]
        config: PathBuf,
        /// Serve fake values from each PLC's mock_tags file.
        #[arg(long)]
        mock: bool,
        /// Write logs to this file (rotated at 10 MB, 5 kept) instead of the console.
        #[arg(long)]
        log_file: Option<PathBuf>,
    },
    /// Run at Windows startup (install and remove need an administrator terminal).
    Service {
        #[arg(value_enum)]
        action: ServiceAction,
        #[arg(long, default_value = "tagserver.toml")]
        config: PathBuf,
        /// Task Scheduler task name.
        #[arg(long, default_value = "ciplink-server")]
        name: String,
        /// Default: tagserver.log next to the config.
        #[arg(long)]
        log_file: Option<PathBuf>,
    },
    /// Write a PLC's tag list as a mock_tags file.
    DumpTags {
        #[arg(long, default_value = "tagserver.toml")]
        config: PathBuf,
        #[arg(long)]
        plc: String,
        #[arg(long)]
        out: PathBuf,
    },
    /// Write the typed tag tree of a running server as a TypeScript module.
    Types {
        #[arg(long, default_value = "http://127.0.0.1:8765")]
        url: String,
        #[arg(long)]
        token: String,
        /// Repeat for several PLCs; names are then qualified as PLC/tag.
        #[arg(long)]
        plc: Vec<String>,
        /// tree: interfaces and a tagTree const per PLC; names: the 0.2 union of tag names.
        #[arg(long, value_enum, default_value_t = Format::Tree)]
        format: Format,
        #[arg(long)]
        out: PathBuf,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum ServiceAction {
    Install,
    Remove,
    Status,
    Run,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Format {
    Tree,
    Names,
}

/// The CLI on these arguments (the program name first), as the `ciplink-server` executable.
pub fn main(args: impl IntoIterator<Item = std::ffi::OsString>) -> Result<u8, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    main_as(args, &[exe.display().to_string()])
}

/// The CLI on these arguments; `launcher` is how a Task Scheduler task starts this CLI again (the program and its
/// first arguments, e.g. `python -m ciplink.server` for the Python package).
pub fn main_as(
    args: impl IntoIterator<Item = std::ffi::OsString>,
    launcher: &[String],
) -> Result<u8, String> {
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(err) => {
            let _ = err.print();
            return Ok(if err.use_stderr() { 2 } else { 0 });
        }
    };
    match cli.command {
        Command::Run {
            config,
            mock,
            log_file,
        } => {
            logging::init(log_file.as_deref())?;
            crate::run(&config, mock)?;
        }
        Command::Service {
            action,
            config,
            name,
            log_file,
        } => {
            let (config, log_file) = service_paths(&config, log_file.as_deref())?;
            return Ok(match action {
                ServiceAction::Install => service::install(&name, launcher, &config, &log_file),
                ServiceAction::Remove => service::remove(&name),
                ServiceAction::Status => service::status(&name),
                ServiceAction::Run => {
                    logging::init(Some(&log_file))?;
                    service::supervise(|| crate::run(&config, false));
                    0
                }
            });
        }
        Command::DumpTags { config, plc, out } => {
            logging::init(None)?;
            dump_tags(&config, &plc, &out)?;
        }
        Command::Types {
            url,
            token,
            plc,
            format,
            out,
        } => {
            let plcs: Vec<Option<String>> = if plc.is_empty() {
                vec![None]
            } else {
                plc.into_iter().map(Some).collect()
            };
            let bodies = plcs
                .iter()
                .map(|p| codegen::fetch_tags(&url, &token, p.as_deref()))
                .collect::<Result<Vec<_>, _>>()?;
            let (text, summary) = match format {
                Format::Tree => {
                    let names: Vec<&str> = bodies
                        .iter()
                        .map(|b| {
                            b.get("plc")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("?")
                        })
                        .collect();
                    (
                        codegen::tree_module(&bodies, plcs.len() > 1)?,
                        format!("wrote the tag tree of {}", names.join(", ")),
                    )
                }
                Format::Names => {
                    let text = codegen::names_module(&bodies, &plcs);
                    let count = text.matches("\n  | ").count();
                    (text, format!("wrote {count} tag names"))
                }
            };
            std::fs::write(&out, text).map_err(|e| format!("{}: {e}", out.display()))?;
            println!("{summary} to {}", out.display());
        }
    }
    Ok(0)
}

/// The absolute config and log file paths of `service`; the log is tagserver.log next to the config by default.
fn service_paths(config: &Path, log_file: Option<&Path>) -> Result<(PathBuf, PathBuf), String> {
    let config = std::path::absolute(config).map_err(|e| e.to_string())?;
    let log_file = match log_file {
        Some(f) => std::path::absolute(f).map_err(|e| e.to_string())?,
        None => config.with_file_name("tagserver.log"),
    };
    Ok((config, log_file))
}

/// Uploads the tag list of one PLC (reads only) and writes it in the mock_tags format.
fn dump_tags(config_path: &Path, plc: &str, out: &Path) -> Result<(), String> {
    let config = config::load_config(config_path)?;
    let cfg = config
        .plcs
        .get(plc)
        .ok_or_else(|| format!("no PLC {plc} in {}", config_path.display()))?;
    let mut driver = crate::real_plc(cfg)?;
    driver.open()?;
    let catalog = driver.catalog();
    driver.close();
    let file = if cfg.protocol == "s7plus" {
        // its tags are data blocks: their structure is the point, so the structured form
        structured(&catalog)
    } else {
        let tags: Map<String, Json> = catalog
            .tags
            .iter()
            .map(|(name, node)| {
                let dims = node.client_dims();
                let type_ = match dims.as_slice() {
                    [n] => format!("{}[{n}]", node.client_type()),
                    _ => node.client_type().to_owned(),
                };
                (name.clone(), Json::String(type_))
            })
            .collect();
        Json::Object(tags)
    };
    let count = file
        .get("tags")
        .unwrap_or(&file)
        .as_object()
        .map_or(0, Map::len);
    let text = serde_json::to_string_pretty(&file).map_err(|e| e.to_string())?;
    std::fs::write(out, text).map_err(|e| format!("{}: {e}", out.display()))?;
    println!("wrote {count} tags to {}", out.display());
    Ok(())
}

/// The structured mock_tags form of a catalog: `{"types": {T: {member: type}}, "tags": {tag: type}}`. Type names
/// become identifiers the mock reads (a data block's type, `0x92000001`, is `DB_<name>`), a multi-dimensional array
/// one dimension of all its elements, and every string type `STRING`. The mock indexes arrays from 0.
fn structured(catalog: &Catalog) -> Json {
    let mut names: HashMap<&str, String> = HashMap::new();
    for (tag, node) in &catalog.tags {
        if node.kind == Kind::Struct && node.type_name.starts_with("0x") {
            names
                .entry(node.type_name.as_str())
                .or_insert_with(|| identifier(&format!("DB_{tag}")));
        }
    }
    let type_of = |node: &Node| {
        let name = match node.kind {
            Kind::String => "STRING".to_owned(),
            Kind::Struct => names
                .get(node.type_name.as_str())
                .cloned()
                .unwrap_or_else(|| identifier(&node.type_name)),
            Kind::Atomic => identifier(&node.type_name),
        };
        match node.dims.iter().product::<u64>() {
            _ if node.dims.is_empty() => Json::String(name),
            n => Json::String(format!("{name}[{n}]")),
        }
    };
    let types: Map<String, Json> = catalog
        .types
        .iter()
        .map(|(name, t)| {
            let members: Map<String, Json> = t
                .members
                .iter()
                .map(|(m, node)| (m.clone(), type_of(node)))
                .collect();
            let name = names
                .get(name.as_str())
                .cloned()
                .unwrap_or_else(|| identifier(name));
            (name, Json::Object(members))
        })
        .collect();
    let tags: Map<String, Json> = catalog
        .tags
        .iter()
        .map(|(name, node)| (name.clone(), type_of(node)))
        .collect();
    json!({"types": types, "tags": tags})
}

/// A type name as the mock reads it: letters, digits and `_`, not starting with a digit.
fn identifier(name: &str) -> String {
    let name: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    if name.starts_with(|c: char| c.is_ascii_digit()) || name.is_empty() {
        format!("_{name}")
    } else {
        name
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// A dump of an S7comm-plus PLC is a file `--mock` serves: its data blocks with their members.
    #[test]
    fn s7plus_dumps_load_in_the_mock() {
        use ciplink_sim::s7plus::S7PlusSimulator;
        let sim = S7PlusSimulator::from_json(
            r#"{"s7plus": {
              "types": {"Recipe": {"members": {"Speed": "REAL", "Name": "STRING[10]"}}},
              "dbs": [{"name": "Line1", "number": 5, "members": {
                "Speed": "REAL", "Grid": "ARRAY[1..2, 0..2] OF INT", "Recipe": "Recipe", "W": "WSTRING"}}]
            }}"#,
        )
        .unwrap();
        let server = sim.serve("127.0.0.1:0").unwrap();
        let cfg = config::PlcConfig {
            name: "S7".into(),
            path: format!("127.0.0.1:{}", server.port()),
            protocol: "s7plus".into(),
            ..config::PlcConfig::default()
        };
        let mut plc = crate::real_plc(&cfg).unwrap();
        plc.open().unwrap();
        let file = structured(&plc.catalog());
        plc.close();
        assert_eq!(
            file["tags"],
            json!({"Line1": "Line1"}),
            "a data block's own type is named after it"
        );
        assert_eq!(
            file["types"]["Line1"],
            json!({"Speed": "REAL", "Grid": "INT[6]", "Recipe": "Recipe", "W": "STRING"})
        );
        let dir = crate::testing::TempDir::new();
        let path = dir.path().join("S7_tags.json");
        std::fs::write(&path, file.to_string()).unwrap();
        let mock_cfg = config::PlcConfig {
            mock_tags: Some(path),
            ..cfg
        };
        let (factory, _) = crate::mock::factory();
        let mut mock = factory(&mock_cfg).unwrap();
        mock.open().unwrap();
        let r = mock
            .read(&["Line1.Speed", "Line1.Grid[5]", "Line1.Recipe.Name"])
            .unwrap();
        assert!(r.iter().all(|r| r.error.is_none()), "{r:?}");
    }

    /// test_service.py's `service run` test: the task's command line resolves to absolute paths, the log next to
    /// the config.
    #[test]
    fn service_run_paths() {
        let cwd = std::env::current_dir().unwrap();
        let (config, log_file) = service_paths(Path::new("tagserver.toml"), None).unwrap();
        assert_eq!(config, cwd.join("tagserver.toml"));
        assert_eq!(log_file, cwd.join("tagserver.log"));
        let (_, log_file) =
            service_paths(Path::new("tagserver.toml"), Some(Path::new("logs/x.log"))).unwrap();
        assert_eq!(log_file, cwd.join("logs/x.log"));
    }
}
