use crate::cli::{Compare, Output};
use crate::error::{Error, Result};
use crate::model::{Profile, Range};
use crate::rules::core::{self, Entry, Status};
use leanfran::Nat;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::Write;

const REGRESSION: u8 = 253;

type Ranges = BTreeMap<(String, String), Range>;

fn validate(profile: Profile, side: &str) -> Result<(Vec<Entry>, Ranges)> {
    profile.validate(side)?;
    let mut entries = Vec::new();
    let mut ranges = BTreeMap::new();
    for file in profile.files {
        if file.has_errors {
            return Err(Error::target(format!(
                "{side}: HasErrors in file {:?}",
                file.path
            )));
        }
        for command in file.commands {
            if command.has_errors {
                return Err(Error::target(format!(
                    "{side}: HasErrors in file {:?}, Key {:?}",
                    file.path, command.key
                )));
            }
            let identity = (file.path.clone(), command.key.clone());
            if ranges.insert(identity, command.range).is_some() {
                return Err(Error::target(format!(
                    "{side}: duplicate Path {:?}, Key {:?}",
                    file.path, command.key
                )));
            }
            entries.push(Entry {
                path: file.path.clone(),
                key: command.key,
                heartbeats: command.heartbeats.into(),
            });
        }
    }
    Ok((entries, ranges))
}

fn summary_count(n: &Nat) -> Result<u64> {
    u64::try_from(n)
        .map_err(|_| Error::internal("comparison summary count exceeds 64-bit integers"))
}

fn command_heartbeats(n: &Nat) -> Result<u64> {
    u64::try_from(n).map_err(|_| Error::internal("comparison changed a command's heartbeat count"))
}

fn natural_json(n: &Nat) -> Result<Value> {
    Ok(serde_json::from_str(&n.to_string())?)
}

fn status(status: &Status) -> &'static str {
    match status {
        Status::Regressed => "regressed",
        Status::Improved => "improved",
        Status::Unchanged => "unchanged",
        Status::Added => "added",
        Status::Removed => "removed",
    }
}

fn rank(status: &Status) -> u8 {
    match status {
        Status::Regressed => 0,
        Status::Improved => 1,
        Status::Unchanged => 2,
        Status::Added => 3,
        Status::Removed => 4,
    }
}

struct DisplayRow {
    rank: u8,
    path: String,
    key: String,
    delta: i128,
    value: Value,
}

fn compare_profiles(
    base: Profile,
    head: Profile,
    relative_threshold_percent: u64,
    absolute_threshold_heartbeats: u64,
    added_threshold_heartbeats: Option<u64>,
) -> Result<(Value, Value, Vec<Value>, bool)> {
    let metadata = |profile: &Profile| {
        json!({
            "SchemaVersion": profile.schema_version, "Toolchain": profile.toolchain,
            "Conditions": profile.conditions,
        })
    };
    let base_metadata = metadata(&base);
    let head_metadata = metadata(&head);
    let differences: Vec<_> = ["SchemaVersion", "Toolchain", "Conditions"]
        .into_iter()
        .filter(|field| base_metadata[*field] != head_metadata[*field])
        .map(|field| {
            format!(
                "{field}: base={}, head={}",
                base_metadata[field], head_metadata[field]
            )
        })
        .collect();
    if !differences.is_empty() {
        return Err(Error::target(format!(
            "incompatible profiles: {}",
            differences.join("; ")
        )));
    }
    let (base, base_ranges) = validate(base, "base")?;
    let (head, head_ranges) = validate(head, "head")?;
    let mut groups = BTreeMap::<_, (Vec<Entry>, Vec<Entry>)>::new();
    for entry in base {
        groups
            .entry((entry.path.clone(), entry.key.clone()))
            .or_default()
            .0
            .push(entry);
    }
    for entry in head {
        groups
            .entry((entry.path.clone(), entry.key.clone()))
            .or_default()
            .1
            .push(entry);
    }
    let rows = core::match_files(
        groups.into_values().collect(),
        absolute_threshold_heartbeats.into(),
        relative_threshold_percent.into(),
    );
    let mut displayed = Vec::new();
    for row in &rows {
        if row.status == Status::Unchanged {
            continue;
        }
        let (entry, ranges) = match (&row.head, &row.base) {
            (Some(entry), _) => (entry, &head_ranges),
            (None, Some(entry)) => (entry, &base_ranges),
            (None, None) => return Err(Error::internal("comparison row has no command")),
        };
        let base = row
            .base
            .as_ref()
            .map(|e| command_heartbeats(&e.heartbeats))
            .transpose()?;
        let head = row
            .head
            .as_ref()
            .map(|e| command_heartbeats(&e.heartbeats))
            .transpose()?;
        let delta = i128::from(head.unwrap_or(0)) - i128::from(base.unwrap_or(0));
        let range = ranges
            .get(&(entry.path.clone(), entry.key.clone()))
            .ok_or_else(|| Error::internal("comparison command has no source range"))?;
        displayed.push(DisplayRow {
            rank: rank(&row.status),
            path: entry.path.clone(),
            key: entry.key.clone(),
            delta,
            value: json!({
                "Path": entry.path,
                "Key": entry.key,
                "Status": status(&row.status),
                "BaseHeartbeats": base,
                "HeadHeartbeats": head,
                "DeltaHeartbeats": delta,
                "Range": range,
            }),
        });
    }
    displayed.sort_by(|a, b| {
        a.rank
            .cmp(&b.rank)
            .then_with(|| b.delta.cmp(&a.delta))
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.key.cmp(&b.key))
    });
    let over = core::added_over(rows.clone(), added_threshold_heartbeats.map(Nat::from));
    let raw_summary = core::summarize(rows);
    let summary = json!({
        "Regressed": summary_count(&raw_summary.regressed)?,
        "Improved": summary_count(&raw_summary.improved)?,
        "Unchanged": summary_count(&raw_summary.unchanged)?,
        "Added": summary_count(&raw_summary.added)?,
        "Removed": summary_count(&raw_summary.removed)?,
        "AddedOverThreshold": summary_count(&over)?,
        "BaseHeartbeats": natural_json(&raw_summary.base_heartbeats)?,
        "HeadHeartbeats": natural_json(&raw_summary.head_heartbeats)?,
    });
    let failed = core::gate_failed(raw_summary, over);
    let commands: Vec<_> = displayed.into_iter().map(|row| row.value).collect();
    let thresholds = json!({
        "RelativeThresholdPercent": relative_threshold_percent,
        "AbsoluteThresholdHeartbeats": absolute_threshold_heartbeats,
        "AddedThresholdHeartbeats": added_threshold_heartbeats,
    });
    Ok((summary, thresholds, commands, failed))
}

pub fn run(options: Compare, output: Output) -> Result<u8> {
    let base = crate::model::read(&options.base_profile, "--base-profile")?;
    let head = crate::model::read(&options.head_profile, "--head-profile")?;
    if base.tool.version != head.tool.version {
        eprintln!(
            "leanwake: Tool.Version differs: base={}, head={}; measurements from different leanwake versions may not be comparable",
            base.tool.version, head.tool.version
        );
    }
    let (summary, thresholds, commands, failed) = compare_profiles(
        base,
        head,
        options.relative_threshold_percent,
        options.absolute_threshold_heartbeats,
        options.added_threshold_heartbeats,
    )?;
    emit(&summary, &thresholds, &commands, output)?;
    Ok(if failed { REGRESSION } else { 0 })
}

fn emit(summary: &Value, thresholds: &Value, commands: &[Value], output: Output) -> Result<()> {
    let mut stdout = std::io::stdout().lock();
    match output {
        Output::Json => writeln!(
            stdout,
            "{}",
            serde_json::to_string_pretty(&json!({
                "Summary": summary, "Thresholds": thresholds, "Commands": commands,
            }))?
        )?,
        Output::Text | Output::Table => {
            if matches!(output, Output::Table) {
                writeln!(
                    stdout,
                    "Regressed: {}  Improved: {}  Unchanged: {}  Added: {}  Removed: {}",
                    summary["Regressed"],
                    summary["Improved"],
                    summary["Unchanged"],
                    summary["Added"],
                    summary["Removed"]
                )?;
                writeln!(
                    stdout,
                    "Heartbeats: {} -> {}; thresholds: > {} heartbeats and > {}%",
                    summary["BaseHeartbeats"],
                    summary["HeadHeartbeats"],
                    thresholds["AbsoluteThresholdHeartbeats"],
                    thresholds["RelativeThresholdPercent"]
                )?;
                if !thresholds["AddedThresholdHeartbeats"].is_null() {
                    writeln!(
                        stdout,
                        "Added over {} heartbeats: {}",
                        thresholds["AddedThresholdHeartbeats"], summary["AddedOverThreshold"]
                    )?;
                }
            }
            let fields = [
                "Status",
                "BaseHeartbeats",
                "HeadHeartbeats",
                "DeltaHeartbeats",
                "Path",
                "Key",
            ];
            let cells: Vec<Vec<String>> = commands
                .iter()
                .map(|row| {
                    fields
                        .iter()
                        .map(|field| match &row[*field] {
                            Value::String(text) => text.clone(),
                            Value::Null => "-".into(),
                            value => value.to_string(),
                        })
                        .collect()
                })
                .collect();
            crate::table::write(&mut stdout, output, &fields, &cells, &[1, 2, 3])?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Command, Conditions, Detail, File, Position, Tool};

    fn make_profile(items: &[(&str, &str, u64, u64)]) -> Profile {
        let mut by_file: BTreeMap<&str, Vec<Command>> = BTreeMap::new();
        for &(path, key, line, heartbeats) in items {
            by_file.entry(path).or_default().push(Command {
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
                heartbeats,
                elapsed_ns: 0,
                has_errors: false,
                steps: None,
            });
        }
        Profile {
            schema_version: 2,
            tool: Tool {
                name: "leanwake".into(),
                version: "0.2.1".into(),
            },
            toolchain: "Lean (version 4.35.0, Release)".into(),
            conditions: Conditions {
                r#async: false,
                detail: Detail::None,
            },
            files: by_file
                .into_iter()
                .map(|(path, commands)| File {
                    path: path.into(),
                    module: "M".into(),
                    source_sha256: "0".into(),
                    has_errors: false,
                    import_elapsed_ns: 0,
                    commands,
                })
                .collect(),
        }
    }

    #[test]
    fn compare_profiles_orders_statuses_deltas_and_preserves_json_shape() {
        let base = make_profile(&[
            ("B.lean", "reg_small", 1, 10_000),
            ("A.lean", "reg_big", 1, 10_000),
            ("A.lean", "imp", 3, 20_000),
            ("A.lean", "same", 5, 5_000),
            ("A.lean", "rem", 7, 400),
        ]);
        let head = make_profile(&[
            ("B.lean", "reg_small", 10, 12_000),
            ("A.lean", "reg_big", 20, 15_000),
            ("A.lean", "imp", 30, 10_000),
            ("A.lean", "same", 50, 5_000),
            ("A.lean", "add", 70, 900),
        ]);
        let (summary, thresholds, commands, failed) =
            compare_profiles(base, head, 1, 1_000, Some(899)).unwrap();
        assert!(failed);
        assert_eq!(
            thresholds,
            json!({"RelativeThresholdPercent": 1, "AbsoluteThresholdHeartbeats": 1000, "AddedThresholdHeartbeats": 899})
        );
        assert_eq!(
            summary,
            json!({
                "Regressed": 2,
                "Improved": 1,
                "Unchanged": 1,
                "Added": 1,
                "Removed": 1,
                "AddedOverThreshold": 1,
                "BaseHeartbeats": 45_400,
                "HeadHeartbeats": 42_900,
            })
        );
        let statuses: Vec<_> = commands
            .iter()
            .map(|c| (c["Status"].as_str().unwrap(), c["Key"].as_str().unwrap()))
            .collect();
        assert_eq!(
            statuses,
            [
                ("regressed", "reg_big"),
                ("regressed", "reg_small"),
                ("improved", "imp"),
                ("added", "add"),
                ("removed", "rem"),
            ]
        );
        assert_eq!(commands[0]["Range"]["Start"]["Line"], 20);
        assert_eq!(commands[3]["BaseHeartbeats"], Value::Null);
        assert_eq!(commands[4]["HeadHeartbeats"], Value::Null);
        assert_eq!(commands[4]["Range"]["Start"]["Line"], 7);
    }
}
