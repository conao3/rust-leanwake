use crate::error::{Error, Result};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Detail {
    None,
    Steps,
}

impl Detail {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Steps => "steps",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct Profile {
    pub schema_version: u32,
    pub tool: Tool,
    pub toolchain: String,
    pub conditions: Conditions,
    pub files: Vec<File>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct Tool {
    pub name: String,
    pub version: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct Conditions {
    pub r#async: bool,
    pub detail: Detail,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct File {
    pub path: String,
    pub module: String,
    pub source_sha256: String,
    pub has_errors: bool,
    pub import_elapsed_ns: u64,
    pub commands: Vec<Command>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct Command {
    pub key: String,
    pub kind: String,
    pub names: Vec<String>,
    pub range: Range,
    pub heartbeats: u64,
    pub elapsed_ns: u64,
    pub has_errors: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steps: Option<Vec<Step>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct Range {
    pub start: Position,
    pub end: Position,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct Position {
    pub line: u64,
    pub column: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct Step {
    pub class: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    pub elapsed_ns: u64,
    pub range: Option<Range>,
    pub children: Vec<Step>,
}

impl Drop for Step {
    fn drop(&mut self) {
        let mut pending = std::mem::take(&mut self.children);
        while let Some(mut step) = pending.pop() {
            pending.append(&mut step.children);
        }
    }
}

pub const SCHEMA_VERSION: u32 = 2;

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Probe {
    schema_version: serde_json::Value,
    conditions: Option<serde_json::Value>,
}

fn format_read_error(input: &str, parameter: &str, error: serde_json::Error) -> Error {
    let trimmed = input.trim();
    if !trimmed.starts_with('{') && std::path::Path::new(trimmed).exists() {
        Error::parameter(format!(
            "{parameter}: {error}; use file://{trimmed} to read from a file"
        ))
    } else {
        Error::parameter(format!("{parameter}: {error}"))
    }
}

pub fn read(input: &str, parameter: &str) -> Result<Profile> {
    match crate::json_io::read::<Profile>(input.as_bytes()) {
        Ok(profile) => {
            if profile.schema_version != SCHEMA_VERSION {
                return Err(Error::target(format!(
                    "{parameter}: unsupported SchemaVersion={}; this leanwake reads SchemaVersion={SCHEMA_VERSION}, so record the profile again",
                    profile.schema_version
                )));
            }
            Ok(profile)
        }
        Err(error) => {
            if let Ok(probe) = crate::json_io::read::<Probe>(input.as_bytes()) {
                if probe.schema_version != SCHEMA_VERSION {
                    return Err(Error::target(format!(
                        "{parameter}: unsupported SchemaVersion={}; this leanwake reads SchemaVersion={SCHEMA_VERSION}, so record the profile again",
                        probe.schema_version
                    )));
                }
                if error.to_string().contains("unknown variant")
                    && let Some(conditions) = probe.conditions
                    && conditions
                        .get("Detail")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|detail| !matches!(detail, "none" | "steps"))
                {
                    return Err(Error::target(format!(
                        "{parameter}: unsupported Conditions={}",
                        serde_json::to_string(&conditions)?
                    )));
                }
            }
            Err(format_read_error(input, parameter, error))
        }
    }
}

pub fn at_least_ms(elapsed_ns: u64, min_ms: u64) -> bool {
    elapsed_ns / 1_000_000 >= min_ms
}

impl Profile {
    pub fn ranked_commands(
        &self,
        include: impl Fn(&File, &Command) -> bool,
    ) -> Vec<(&File, &Command)> {
        let mut commands: Vec<_> = self
            .files
            .iter()
            .flat_map(|file| file.commands.iter().map(move |command| (file, command)))
            .filter(|(file, command)| include(file, command))
            .collect();
        commands.sort_by(|(af, a), (bf, b)| {
            b.elapsed_ns
                .cmp(&a.elapsed_ns)
                .then_with(|| af.path.cmp(&bf.path))
                .then_with(|| a.key.cmp(&b.key))
        });
        commands
    }

    pub fn validate(&self, side: &str) -> Result<()> {
        if self.conditions.r#async {
            return Err(Error::target(format!(
                "{side}: unsupported Conditions={}",
                serde_json::to_string(&self.conditions)?
            )));
        }
        let mut keys = BTreeSet::new();
        let mut starts = BTreeSet::new();
        for file in &self.files {
            for command in &file.commands {
                if command.steps.is_some() != (self.conditions.detail == Detail::Steps) {
                    return Err(Error::target(format!(
                        "{side}: Steps disagree with Conditions.Detail for Path {:?}, Key {:?}",
                        file.path, command.key
                    )));
                }
                if !keys.insert((file.path.as_str(), command.key.as_str())) {
                    return Err(Error::target(format!(
                        "{side}: duplicate Path {:?}, Key {:?}",
                        file.path, command.key
                    )));
                }
                let start = (
                    file.path.as_str(),
                    command.range.start.line,
                    command.range.start.column,
                );
                if !starts.insert(start) {
                    return Err(Error::target(format!(
                        "{side}: duplicate command start {}:{} in Path {:?}",
                        command.range.start.line, command.range.start.column, file.path
                    )));
                }
            }
        }
        Ok(())
    }
}
