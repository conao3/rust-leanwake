mod cli;
mod compare;
mod error;
mod hotspots;
mod json_io;
mod model;
mod process;
mod project;
mod rules;
mod steps;

use clap::Parser;
use cli::{Cli, Command, Output, ProfileCommand, QueryFilters};
use error::{Error, Result};
use model::Profile;
use serde_json::{Value, json};
use std::io::Write;

fn load_profile(input: &str) -> Result<Profile> {
    let profile = model::read(input, "--profile")?;
    profile.validate("--profile")?;
    Ok(profile)
}

impl QueryFilters {
    fn includes_module(&self, module: &str) -> bool {
        self.module.as_deref().is_none_or(|name| name == module)
    }

    fn includes_cost(&self, elapsed_ns: u64, heartbeats: u64) -> bool {
        model::at_least_ms(elapsed_ns, self.min_ms) && heartbeats >= self.min_heartbeats
    }
}

fn file_rows(profile: &Profile, filters: &QueryFilters) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    for file in &profile.files {
        if !filters.includes_module(&file.module) {
            continue;
        }
        let sum = |f: fn(&model::Command) -> u64, field: &str| {
            file.commands
                .iter()
                .try_fold(0u64, |total, command| total.checked_add(f(command)))
                .ok_or_else(|| {
                    Error::target(format!(
                        "{field} total exceeds 64-bit integers for {:?}",
                        file.path
                    ))
                })
        };
        let elapsed_ns = sum(|c| c.elapsed_ns, "ElapsedNs")?;
        let heartbeats = sum(|c| c.heartbeats, "Heartbeats")?;
        if filters.includes_cost(elapsed_ns, heartbeats) {
            rows.push(json!({
                "Path": file.path, "Module": file.module, "Commands": file.commands.len(),
                "Heartbeats": heartbeats, "ElapsedNs": elapsed_ns,
                "ImportElapsedNs": file.import_elapsed_ns, "HasErrors": file.has_errors,
            }));
        }
    }
    Ok(rows)
}

fn emit(value: &Value, rows: &[Value], output: Output) -> Result<()> {
    let mut stdout = std::io::stdout().lock();
    match output {
        Output::Json => writeln!(stdout, "{}", serde_json::to_string_pretty(value)?)?,
        Output::Text | Output::Table => {
            let command_rows = value.get("Commands").is_some();
            let fields: &[&str] = if command_rows {
                &["ElapsedNs", "Heartbeats", "Path", "Key", "HasErrors"]
            } else {
                &[
                    "Path",
                    "Module",
                    "Commands",
                    "Heartbeats",
                    "ElapsedNs",
                    "HasErrors",
                ]
            };
            if matches!(output, Output::Table) {
                writeln!(stdout, "{}", fields.join("\t"))?;
            }
            for row in rows {
                let values: Vec<_> = fields
                    .iter()
                    .map(|key| match &row[*key] {
                        Value::String(text) => text.clone(),
                        value => value.to_string(),
                    })
                    .collect();
                writeln!(stdout, "{}", values.join("\t"))?;
            }
        }
    }
    Ok(())
}

fn run(cli: Cli) -> Result<u8> {
    process::DEBUG.store(cli.debug, std::sync::atomic::Ordering::Relaxed);
    let Command::Profile { command } = cli.command;
    match command {
        ProfileCommand::ListHotspots(options) => hotspots::run(options, cli.output),
        ProfileCommand::ListSteps {
            profile,
            path,
            key,
            limit,
            min_ms,
        } => steps::run(
            &load_profile(&profile)?,
            &path,
            &key,
            limit,
            min_ms,
            cli.output,
        ),
        ProfileCommand::CompareProfiles(options) => compare::run(options, cli.output),
        ProfileCommand::RecordProfile(options) => {
            let staged = if let Some(path) = &options.output_file {
                if path.as_os_str().is_empty() {
                    return Err(Error::parameter("--output-file must not be empty"));
                }
                if path.is_dir() {
                    return Err(Error::internal(format!(
                        "{}: is a directory",
                        path.display()
                    )));
                }
                let Some(file_name) = path.file_name() else {
                    return Err(Error::internal(format!(
                        "{}: invalid output file path",
                        path.display()
                    )));
                };
                let parent = path
                    .parent()
                    .filter(|dir| !dir.as_os_str().is_empty())
                    .unwrap_or_else(|| std::path::Path::new("."));
                let name = file_name.to_string_lossy();
                let mut opened = None;
                for attempt in 0..64usize {
                    let temp = parent.join(format!(".{name}.{}.{attempt}.tmp", std::process::id()));
                    match std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&temp)
                    {
                        Ok(file) => {
                            opened = Some((path, temp, file));
                            break;
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                        Err(e) => return Err(Error::internal(format!("{}: {e}", path.display()))),
                    }
                }
                let Some(staged) = opened else {
                    return Err(Error::internal(format!(
                        "{}: cannot allocate temporary output file",
                        path.display()
                    )));
                };
                Some(staged)
            } else {
                None
            };
            let record_result = project::record(&options, None);
            let profile = match record_result {
                Ok(profile) => profile,
                Err(error) => {
                    if let Some((_, temp, file)) = staged {
                        drop(file);
                        let _ = std::fs::remove_file(temp);
                    }
                    return Err(error);
                }
            };
            let failed = profile.files.iter().any(|file| file.has_errors);
            if let Some((path, temp, file)) = staged {
                let write_result = (|| -> Result<()> {
                    let mut writer = std::io::BufWriter::new(file);
                    json_io::write(&profile, &mut writer)?;
                    writer.flush()?;
                    let inner = writer
                        .into_inner()
                        .map_err(|e| Error::internal(e.to_string()))?;
                    inner.sync_all()?;
                    std::fs::rename(&temp, path)?;
                    Ok(())
                })();
                if let Err(error) = write_result {
                    let _ = std::fs::remove_file(&temp);
                    return Err(Error::internal(format!("{}: {error}", path.display())));
                }
            } else if matches!(cli.output, Output::Json) {
                json_io::write(&profile, std::io::stdout().lock())?;
            } else {
                emit(
                    &json!({}),
                    &file_rows(&profile, &QueryFilters::default())?,
                    cli.output,
                )?;
            }
            Ok(if failed { 254 } else { 0 })
        }
        ProfileCommand::ListFiles { profile, filters } => {
            let rows = file_rows(&load_profile(&profile)?, &filters)?;
            emit(&json!({"Files": rows}), &rows, cli.output)?;
            Ok(0)
        }
        ProfileCommand::ListCommands {
            profile,
            limit,
            filters,
        } => {
            let profile = load_profile(&profile)?;
            let mut commands = profile.ranked_commands(|file, command| {
                filters.includes_module(&file.module)
                    && filters.includes_cost(command.elapsed_ns, command.heartbeats)
            });
            if let Some(limit) = limit {
                commands.truncate(limit);
            }
            if matches!(cli.output, Output::Json) {
                #[derive(serde::Serialize)]
                #[serde(rename_all = "PascalCase")]
                struct Row<'a> {
                    path: &'a str,
                    module: &'a str,
                    #[serde(flatten)]
                    command: &'a model::Command,
                }
                #[derive(serde::Serialize)]
                #[serde(rename_all = "PascalCase")]
                struct Listing<'a> {
                    commands: Vec<Row<'a>>,
                }
                let listing = Listing {
                    commands: commands
                        .iter()
                        .map(|(file, command)| Row {
                            path: &file.path,
                            module: &file.module,
                            command,
                        })
                        .collect(),
                };
                json_io::write(&listing, std::io::stdout().lock())?;
                return Ok(0);
            }
            let rows: Vec<_> = commands
                .into_iter()
                .map(|(file, command)| {
                    json!({"Path": file.path, "Key": command.key,
                        "Heartbeats": command.heartbeats, "ElapsedNs": command.elapsed_ns,
                        "HasErrors": command.has_errors})
                })
                .collect();
            emit(&json!({"Commands": rows}), &rows, cli.output)?;
            Ok(0)
        }
    }
}

fn main() -> std::process::ExitCode {
    let mut args: Vec<_> = std::env::args_os().collect();
    cli::normalize_help(&mut args);
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(error) => {
            let code = if error.use_stderr() { 252 } else { 0 };
            let _ = error.print();
            return code.into();
        }
    };
    match run(cli) {
        Ok(code) => code.into(),
        Err(error) => {
            eprintln!("leanwake: {error}");
            error.code.into()
        }
    }
}
