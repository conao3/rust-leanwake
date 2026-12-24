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

impl Range {
    pub fn display(&self) -> String {
        format!(
            "{}:{}-{}:{}",
            self.start.line, self.start.column, self.end.line, self.end.column
        )
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_command(key: &str, line: u64, elapsed_ns: u64) -> Command {
        Command {
            key: key.into(),
            kind: "declaration".into(),
            names: vec![key.into()],
            range: Range {
                start: Position { line, column: 0 },
                end: Position {
                    line: line + 1,
                    column: 0,
                },
            },
            heartbeats: 10,
            elapsed_ns,
            has_errors: false,
            steps: None,
        }
    }

    #[test]
    fn at_least_ms_checks_whole_millisecond_boundaries() {
        assert!(at_least_ms(0, 0));
        assert!(!at_least_ms(999_999, 1));
        assert!(at_least_ms(1_000_000, 1));
        assert!(!at_least_ms(1_999_999, 2));
        assert!(at_least_ms(2_000_000, 2));
        assert!(at_least_ms(u64::MAX, 1_000));
    }

    #[test]
    fn ranked_commands_break_ties_by_path_and_key() {
        let profile = Profile {
            schema_version: SCHEMA_VERSION,
            tool: Tool {
                name: "leanwake".into(),
                version: "0.2.1".into(),
            },
            toolchain: "Lean (version 4.35.0, Release)".into(),
            conditions: Conditions {
                r#async: false,
                detail: Detail::None,
            },
            files: vec![
                File {
                    path: "B.lean".into(),
                    module: "B".into(),
                    source_sha256: "0".into(),
                    has_errors: false,
                    import_elapsed_ns: 0,
                    commands: vec![sample_command("z", 1, 50), sample_command("a", 3, 50)],
                },
                File {
                    path: "A.lean".into(),
                    module: "A".into(),
                    source_sha256: "0".into(),
                    has_errors: false,
                    import_elapsed_ns: 0,
                    commands: vec![sample_command("m", 1, 50), sample_command("top", 3, 100)],
                },
            ],
        };
        profile.validate("--profile").unwrap();
        let ranked: Vec<_> = profile
            .ranked_commands(|_, cmd| cmd.key != "z")
            .into_iter()
            .map(|(f, c)| (f.path.as_str(), c.key.as_str()))
            .collect();
        assert_eq!(
            ranked,
            [("A.lean", "top"), ("A.lean", "m"), ("B.lean", "a")]
        );
    }

    #[test]
    fn read_and_validate_handle_errors_deep_trees_and_duplicates() {
        assert_eq!(read("not-json", "--profile").unwrap_err().code, 252);
        assert_eq!(read("{} {}", "--profile").unwrap_err().code, 252);
        assert_eq!(
            read(
                &json!({"SchemaVersion": 1, "Obsolete": true}).to_string(),
                "--profile"
            )
            .unwrap_err()
            .code,
            254
        );
        let unknown_detail = json!({
            "SchemaVersion": 2,
            "Tool": {"Name": "leanwake", "Version": "0.2.1"},
            "Toolchain": "Lean (version 4.35.0, Release)",
            "Conditions": {"Async": false, "Detail": "custom"},
            "Files": []
        });
        assert_eq!(
            read(&unknown_detail.to_string(), "--profile")
                .unwrap_err()
                .code,
            254
        );

        let mut tree =
            String::from("{\"Class\":\"leaf\",\"ElapsedNs\":1,\"Range\":null,\"Children\":[]}");
        for _ in 0..600 {
            tree = format!(
                "{{\"Class\":\"node\",\"ElapsedNs\":1,\"Range\":null,\"Children\":[{tree}]}}"
            );
        }
        let deep = format!(
            "{{\"SchemaVersion\":2,\"Tool\":{{\"Name\":\"leanwake\",\"Version\":\"0.2.1\"}},\"Toolchain\":\"Lean\",\"Conditions\":{{\"Async\":false,\"Detail\":\"steps\"}},\"Files\":[{{\"Path\":\"A.lean\",\"Module\":\"A\",\"SourceSha256\":\"0\",\"HasErrors\":false,\"ImportElapsedNs\":0,\"Commands\":[{{\"Key\":\"k\",\"Kind\":\"d\",\"Names\":[\"k\"],\"Range\":{{\"Start\":{{\"Line\":1,\"Column\":0}},\"End\":{{\"Line\":2,\"Column\":0}}}},\"Heartbeats\":1,\"ElapsedNs\":1,\"HasErrors\":false,\"Steps\":[{tree}]}}]}}]}}"
        );
        let parsed = read(&deep, "--profile").unwrap();
        parsed.validate("--profile").unwrap();
    }
}
