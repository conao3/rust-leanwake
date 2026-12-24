pub use crate::model::Detail;
use clap::{ArgGroup, Args, CommandFactory, Parser, Subcommand, ValueEnum};
use std::ffi::OsString;
use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

static STDIN_READ: AtomicBool = AtomicBool::new(false);

fn read_stdin(path: &str) -> Result<String, String> {
    if STDIN_READ.swap(true, Ordering::Relaxed) {
        return Err(format!("{path}: standard input can only be read once"));
    }
    let mut text = String::new();
    std::io::stdin()
        .lock()
        .read_to_string(&mut text)
        .map_err(|error| format!("{path}: {error}"))?;
    Ok(text)
}

pub fn value(input: &str) -> Result<String, String> {
    if let Some(path) = input.strip_prefix("file://") {
        if matches!(path, "/dev/stdin" | "/dev/fd/0") {
            read_stdin(path)
        } else {
            let meta = std::fs::metadata(path).map_err(|error| format!("{path}: {error}"))?;
            if !meta.is_file() {
                return Err(format!("{path}: not a regular file"));
            }
            std::fs::read_to_string(path).map_err(|error| format!("{path}: {error}"))
        }
    } else {
        Ok(input.to_owned())
    }
}

fn identifier(input: &str) -> Result<String, String> {
    value(input).map(|s| s.trim_end_matches(['\n', '\r']).to_owned())
}

fn path(input: &str) -> Result<PathBuf, String> {
    if input.starts_with("file://") {
        return Err("filesystem path options do not expand file:// URIs".into());
    }
    Ok(PathBuf::from(input))
}

fn natural(input: &str) -> Result<u64, String> {
    value(input)?
        .trim()
        .parse::<u64>()
        .map_err(|e| e.to_string())
}

fn positive(input: &str) -> Result<usize, String> {
    let n = value(input)?
        .trim()
        .parse::<usize>()
        .map_err(|e| e.to_string())?;
    if n == 0 {
        Err("value must be positive".into())
    } else {
        Ok(n)
    }
}

fn seconds(input: &str) -> Result<u64, String> {
    positive(input).and_then(|n| u64::try_from(n).map_err(|e| e.to_string()))
}

pub fn default_jobs() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get().min(MAX_DEFAULT_JOBS))
}

fn output(input: &str) -> Result<Output, String> {
    Output::from_str(value(input)?.trim(), false)
}

fn detail(input: &str) -> Result<Detail, String> {
    Detail::from_str(value(input)?.trim(), false)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum)]
pub enum Output {
    Json,
    Text,
    Table,
}

#[derive(Parser)]
#[command(
    version,
    propagate_version = true,
    about = "Find the slowest proofs in Lean 4.35.0 Lake projects"
)]
pub struct Cli {
    #[arg(long, global = true, default_value = "json", value_name = "json|text|table", value_parser = output, help = "Output format")]
    pub output: Output,
    #[arg(
        long,
        global = true,
        overrides_with = "no_debug",
        help = "Print subprocess commands and stderr"
    )]
    pub debug: bool,
    #[arg(
        long,
        global = true,
        overrides_with = "debug",
        help = "Suppress debug subprocess logging"
    )]
    pub no_debug: bool,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    #[command(about = "Find slow declarations, record and compare elaboration profiles")]
    Profile {
        #[command(subcommand)]
        command: ProfileCommand,
    },
}

#[derive(Subcommand)]
pub enum ProfileCommand {
    #[command(about = "List the declarations that take the most elaboration time")]
    ListHotspots(Hotspots),
    #[command(about = "Record command costs in a Lake project")]
    RecordProfile(Record),
    #[command(about = "List commands in descending elapsed time order")]
    ListCommands {
        #[arg(long, value_name = "FILE_OR_JSON", value_parser = value, help = "Recorded profile JSON or file://PATH")]
        profile: String,
        #[arg(long, value_name = "N", value_parser = positive, help = "Maximum number of commands to list")]
        limit: Option<usize>,
        #[command(flatten)]
        filters: QueryFilters,
    },
    #[command(about = "List a command's trace nodes in descending elapsed time order")]
    ListSteps {
        #[arg(long, value_name = "FILE_OR_JSON", value_parser = value, help = "Recorded profile JSON or file://PATH")]
        profile: String,
        #[arg(long, value_name = "PATH", value_parser = identifier, help = "Relative Lean source path in the profile")]
        path: String,
        #[arg(long, value_name = "KEY", value_parser = identifier, help = "Command key in the profile")]
        key: String,
        #[arg(long, value_name = "N", value_parser = positive, help = "Maximum number of steps to list")]
        limit: Option<usize>,
        #[arg(long, default_value = "0", value_parser = natural, help = "Minimum step elapsed time in whole milliseconds")]
        min_ms: u64,
    },
    #[command(about = "Compare profiles using verified heartbeat rules")]
    CompareProfiles(Compare),
    #[command(about = "List totals for each file")]
    ListFiles {
        #[arg(long, value_name = "FILE_OR_JSON", value_parser = value, help = "Recorded profile JSON or file://PATH")]
        profile: String,
        #[command(flatten)]
        filters: QueryFilters,
    },
}

#[derive(Args, Default)]
pub struct QueryFilters {
    #[arg(long, value_name = "MODULE", value_parser = identifier, help = "Exact Lean module name")]
    pub module: Option<String>,
    #[arg(long, default_value = "0", value_parser = natural, help = "Minimum elapsed time in whole milliseconds")]
    pub min_ms: u64,
    #[arg(long, default_value = "0", value_parser = natural, help = "Minimum raw heartbeat count")]
    pub min_heartbeats: u64,
}

#[derive(Args)]
pub struct Record {
    #[arg(long, value_name = "DIR", value_parser = path, help = "Lake project root directory")]
    pub project_dir: PathBuf,
    #[arg(long, num_args = 1.., value_name = "PATH", value_parser = path, help = "Relative source files or directories to record")]
    pub paths: Vec<PathBuf>,
    #[arg(long, value_name = "FILE", value_parser = path, help = "Write JSON profile atomically to FILE")]
    pub output_file: Option<PathBuf>,
    #[arg(long, default_value_t = default_jobs(), value_name = "N", value_parser = positive, help = "Maximum parallel file workers; the default is the available CPUs, at most 4")]
    pub jobs: usize,
    #[arg(long, value_name = "SECONDS", value_parser = seconds, help = "Stop a file after this many seconds and record it with errors; unlimited by default")]
    pub file_timeout_seconds: Option<u64>,
    #[arg(long, default_value = "none", value_name = "none|steps", value_parser = detail, help = "Trace detail level")]
    pub detail: Detail,
    #[arg(long, default_value_t = STEP_THRESHOLD_NS, value_name = "NS", value_parser = natural, help = "Minimum non-tactic trace node duration to keep in nanoseconds")]
    pub step_threshold_ns: u64,
    #[arg(skip)]
    pub capture_threshold_ms: u64,
}

pub const STEP_THRESHOLD_NS: u64 = 100_000;
pub const MAX_DEFAULT_JOBS: usize = 4;

#[derive(Args)]
#[command(group(ArgGroup::new("input").required(true).multiple(true).args(["project_dir", "profile"])))]
pub struct Hotspots {
    #[arg(long, value_name = "DIR", value_parser = path, help = "Lake project root directory to measure or trace")]
    pub project_dir: Option<PathBuf>,
    #[arg(long, num_args = 1.., value_name = "PATH", value_parser = path, help = "Relative source files or directories to measure")]
    pub paths: Vec<PathBuf>,
    #[arg(long, value_name = "N", value_parser = positive, help = "Maximum parallel file workers; the default is the available CPUs, at most 4")]
    pub jobs: Option<usize>,
    #[arg(long, value_name = "SECONDS", value_parser = seconds, help = "Stop a file after this many seconds and report it with errors; unlimited by default")]
    pub file_timeout_seconds: Option<u64>,
    #[arg(long, value_name = "FILE_OR_JSON", value_parser = value, help = "Existing detail=none profile JSON or file://PATH")]
    pub profile: Option<String>,
    #[arg(long, default_value = "10", value_name = "N", value_parser = positive, help = "Maximum number of hotspots to list")]
    pub limit: usize,
    #[arg(long, value_name = "none|steps", value_parser = detail, help = "Whether to run the traced tactic breakdown")]
    pub detail: Option<Detail>,
}

#[derive(Args)]
pub struct Compare {
    #[arg(long, value_name = "FILE_OR_JSON", value_parser = value, help = "Baseline profile JSON or file://PATH")]
    pub base_profile: String,
    #[arg(long, value_name = "FILE_OR_JSON", value_parser = value, help = "Candidate profile JSON or file://PATH")]
    pub head_profile: String,
    #[arg(long, default_value = "1", value_name = "PERCENT", value_parser = natural, help = "Strict relative heartbeat growth threshold in percent")]
    pub relative_threshold_percent: u64,
    #[arg(long, default_value = "1000", value_name = "HEARTBEATS", value_parser = natural, help = "Strict absolute heartbeat growth threshold")]
    pub absolute_threshold_heartbeats: u64,
    #[arg(long, value_name = "HEARTBEATS", value_parser = natural, help = "Fail when an added command exceeds this many heartbeats; unlimited by default")]
    pub added_threshold_heartbeats: Option<u64>,
}

pub fn normalize_help(args: &mut [OsString]) {
    let mut command = Cli::command();
    command.build();
    let mut current = &command;
    let mut remaining = 0usize;
    let mut required = 0usize;
    for arg in args.iter_mut().skip(1) {
        let Some(text) = arg.to_str() else {
            remaining = remaining.saturating_sub(1);
            required = required.saturating_sub(1);
            continue;
        };
        if text == "--" {
            return;
        }
        if let Some(option) = text.strip_prefix("--") {
            if required > 0 {
                return;
            }
            let (name, inline) = option
                .split_once('=')
                .map_or((option, false), |(name, _)| (name, true));
            let Some(parameter) = current
                .get_arguments()
                .find(|parameter| parameter.get_long() == Some(name))
            else {
                return;
            };
            let values = parameter.get_num_args().unwrap_or_default();
            remaining = values.max_values().saturating_sub(usize::from(inline));
            required = values.min_values().saturating_sub(usize::from(inline));
        } else if text.starts_with('-') {
            return;
        } else if remaining > 0 {
            remaining -= 1;
            required = required.saturating_sub(1);
        } else if text == "help" {
            *arg = "--help".into();
            return;
        } else if let Some(subcommand) = current.find_subcommand(text) {
            current = subcommand;
        } else {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn normalized(items: &[&str]) -> Vec<String> {
        let mut args: Vec<OsString> = items.iter().map(OsString::from).collect();
        normalize_help(&mut args);
        args.into_iter().map(|a| a.into_string().unwrap()).collect()
    }

    #[test]
    fn normalize_help_handles_globals_values_and_unknown_subcommands() {
        assert_eq!(normalized(&["leanwake", "help"]), ["leanwake", "--help"]);
        assert_eq!(
            normalized(&[
                "leanwake", "--debug", "profile", "--output", "table", "help"
            ]),
            [
                "leanwake", "--debug", "profile", "--output", "table", "--help"
            ]
        );
        assert_eq!(
            normalized(&[
                "leanwake",
                "profile",
                "list-hotspots",
                "--output=text",
                "help"
            ]),
            [
                "leanwake",
                "profile",
                "list-hotspots",
                "--output=text",
                "--help"
            ]
        );
        assert_eq!(
            normalized(&["leanwake", "profile", "list-files", "--profile", "help"]),
            ["leanwake", "profile", "list-files", "--profile", "help"]
        );
        assert_eq!(
            normalized(&["leanwake", "profile", "record-profile", "--paths", "help"]),
            ["leanwake", "profile", "record-profile", "--paths", "help"]
        );
        assert_eq!(
            normalized(&["leanwake", "--", "help"]),
            ["leanwake", "--", "help"]
        );
        assert_eq!(
            normalized(&["leanwake", "unknown", "help"]),
            ["leanwake", "unknown", "help"]
        );
    }

    #[test]
    fn parsers_enforce_regular_files_uri_rejection_and_identifier_trimming() {
        assert!(path("file:///tmp/out.json").is_err());
        assert_eq!(path("out.json").unwrap(), PathBuf::from("out.json"));
        assert!(positive("0").is_err());
        assert_eq!(positive("3").unwrap(), 3);
        let dir = std::env::temp_dir().join(format!("leanwake-cli-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(value(&format!("file://{}", dir.display())).is_err());
        let key_file = dir.join("key.txt");
        std::fs::write(&key_file, "  Sample.heavy\r\n").unwrap();
        assert_eq!(
            identifier(&format!("file://{}", key_file.display())).unwrap(),
            "  Sample.heavy"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
