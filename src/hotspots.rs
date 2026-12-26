use crate::cli::{Hotspots, Output, Record, STEP_THRESHOLD_NS, default_jobs};
use crate::error::{Error, Result};
use crate::model::{Command, Detail, File, Profile, Range, Step};
use crate::project::{self, Targets};
use serde::Serialize;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

const TACTIC: &str = "Leanwake.tactic";

const TRACED_THRESHOLD_NS: u64 = 1_000_000;
const RIGHT_ALIGNED: [usize; 3] = [0, 1, 4];

const WRAPPERS: [&str; 5] = [
    "Lean.Parser.Tactic.focus",
    "Lean.Parser.Tactic.paren",
    "Lean.Parser.Tactic.tacticSeq",
    "Lean.Parser.Tactic.tacticSeq1Indented",
    "Lean.Parser.Tactic.tacticSeqBracketed",
];

type RangeKey = (u64, u64, u64, u64);

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct Listing {
    detail: Detail,
    elapsed_ns: u64,
    commands: usize,
    files: usize,
    files_with_errors: usize,
    listed_elapsed_ns: u64,
    listed_share: f64,
    hotspots: Vec<Hotspot>,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct Hotspot {
    path: String,
    module: String,
    key: String,
    name: String,
    kind: String,
    range: Range,
    elapsed_ns: u64,
    share: f64,
    heartbeats: u64,
    has_errors: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    traced: Option<Traced>,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct Traced {
    elapsed_ns: u64,
    has_errors: bool,
    inside: Vec<Inside>,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "PascalCase")]
struct Inside {
    class: String,
    kind: Option<String>,
    range: Option<Range>,
    count: u64,
    elapsed_ns: u64,
    share: f64,
}

fn share(part: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        part as f64 / total as f64
    }
}

fn range_key(range: &Range) -> RangeKey {
    (
        range.start.line,
        range.start.column,
        range.end.line,
        range.end.column,
    )
}

fn tactic_range(step: &Step) -> Option<&Range> {
    if step.class == TACTIC {
        step.range.as_ref()
    } else {
        None
    }
}

struct IndexedStep<'a> {
    step: &'a Step,
    uniform_end: usize,
}

fn index_subtrees(steps: &[Step]) -> Vec<IndexedStep<'_>> {
    let mut nodes = Vec::new();
    let mut stack = Vec::new();
    let mut siblings = steps;
    let mut last_range = None;
    let mut range_run_start = 0;
    loop {
        if let Some((step, rest)) = siblings.split_first() {
            let index = nodes.len();
            if let Some(range) = tactic_range(step)
                && last_range != Some(range)
            {
                last_range = Some(range);
                range_run_start = index;
            }
            nodes.push(IndexedStep {
                step,
                uniform_end: index + 1,
            });
            if step.children.is_empty() {
                siblings = rest;
            } else {
                stack.push((index, rest));
                siblings = &step.children;
            }
        } else if let Some((index, rest)) = stack.pop() {
            nodes[index].uniform_end = if index >= range_run_start {
                nodes.len()
            } else {
                0
            };
            siblings = rest;
        } else {
            break;
        }
    }

    nodes
}

fn inside(steps: &[Step], total: u64) -> Vec<Inside> {
    let nodes = index_subtrees(steps);
    let mut groups = BTreeMap::new();
    let mut classes: BTreeMap<&str, (u64, u64)> = BTreeMap::new();
    let mut index = 0;
    while index < nodes.len() {
        let IndexedStep { step, uniform_end } = nodes[index];
        if uniform_end != 0
            && let Some(range) = tactic_range(step)
        {
            let kind = nodes[index..uniform_end]
                .iter()
                .map(|node| node.step)
                .find(|node| {
                    tactic_range(node).is_some()
                        && !node
                            .kind
                            .as_deref()
                            .is_some_and(|kind| WRAPPERS.contains(&kind))
                })
                .unwrap_or(step)
                .kind
                .as_deref()
                .unwrap_or_default();
            let entry = groups
                .entry((kind, range_key(range)))
                .or_insert((range, 0u64, 0u64));
            entry.1 = entry.1.saturating_add(1);
            entry.2 = entry.2.saturating_add(step.elapsed_ns);
            index = uniform_end;
            continue;
        }
        index += 1;
        let children = step
            .children
            .iter()
            .fold(0u64, |acc, child| acc.saturating_add(child.elapsed_ns));
        let entry = classes.entry(&step.class).or_default();
        entry.0 = entry.0.saturating_add(1);
        entry.1 = entry
            .1
            .saturating_add(step.elapsed_ns.saturating_sub(children));
    }
    let mut entries: Vec<Inside> = groups
        .into_iter()
        .map(|((kind, _), (range, count, elapsed_ns))| Inside {
            class: TACTIC.into(),
            kind: Some(kind.to_owned()),
            range: Some(range.clone()),
            count,
            elapsed_ns,
            share: share(elapsed_ns, total),
        })
        .chain(
            classes
                .into_iter()
                .map(|(class, (count, elapsed_ns))| Inside {
                    class: class.into(),
                    kind: None,
                    range: None,
                    count,
                    elapsed_ns,
                    share: share(elapsed_ns, total),
                }),
        )
        .collect();
    entries.sort_by(|a, b| {
        b.elapsed_ns
            .cmp(&a.elapsed_ns)
            .then_with(|| {
                a.range
                    .as_ref()
                    .map(range_key)
                    .cmp(&b.range.as_ref().map(range_key))
            })
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| a.class.cmp(&b.class))
    });
    entries
}

fn sum(mut values: impl Iterator<Item = u64>) -> Result<u64> {
    values
        .try_fold(0u64, |total, value| total.checked_add(value))
        .ok_or_else(|| Error::target("profile totals exceed 64-bit integers"))
}

fn short_kind(kind: &str) -> &str {
    kind.rsplit('.').next().unwrap_or(kind)
}

fn percent(share: f64) -> String {
    format!("{:.1}%", share * 100.0)
}

fn seconds(ns: u64) -> String {
    format!("{:.2}", ns as f64 / 1e9)
}

fn count(n: usize, noun: &str) -> String {
    if n == 1 {
        format!("1 {noun}")
    } else {
        format!("{n} {noun}s")
    }
}

fn display_name(name: &str) -> &str {
    name.strip_prefix("_private.")
        .and_then(|rest| rest.split_once(".0."))
        .map_or(name, |(_, user_name)| user_name)
}

fn describe_traced(traced: &Traced) -> String {
    let largest = traced.inside.first().map_or_else(|| "-".into(), describe);
    if traced.has_errors {
        format!("{largest} (incomplete)")
    } else {
        largest
    }
}

fn describe(entry: &Inside) -> String {
    match (&entry.kind, &entry.range) {
        (Some(kind), Some(range)) => format!(
            "{} {} x{} {}",
            short_kind(kind),
            range.display(),
            entry.count,
            percent(entry.share)
        ),
        _ => format!("{} x{} {}", entry.class, entry.count, percent(entry.share)),
    }
}

fn emit(listing: &Listing, output: Output) -> Result<()> {
    let mut stdout = std::io::stdout().lock();
    if matches!(output, Output::Json) {
        writeln!(stdout, "{}", serde_json::to_string_pretty(listing)?)?;
        return Ok(());
    }
    let steps = listing.detail == Detail::Steps;
    let mut header = vec!["Seconds", "Share", "Location", "Declaration", "Heartbeats"];
    if steps {
        header.push("Inside");
    }
    if matches!(output, Output::Table) {
        writeln!(
            stdout,
            "{} s in {} and {}; the {} listed take {}",
            seconds(listing.elapsed_ns),
            count(listing.commands, "command"),
            count(listing.files, "file"),
            listing.hotspots.len(),
            percent(listing.listed_share)
        )?;
    }
    let mut rows = Vec::new();
    for hotspot in &listing.hotspots {
        let mut fields = vec![
            seconds(hotspot.elapsed_ns),
            percent(hotspot.share),
            format!("{}:{}", hotspot.path, hotspot.range.start.line),
            hotspot.name.clone(),
            hotspot.heartbeats.to_string(),
        ];
        if steps {
            fields.push(
                hotspot
                    .traced
                    .as_ref()
                    .map_or_else(|| "-".into(), describe_traced),
            );
        }
        rows.push(fields);
    }
    crate::table::write(&mut stdout, output, &header, &rows, &RIGHT_ALIGNED)?;
    Ok(())
}

struct TracedFile {
    has_errors: bool,
    commands: BTreeMap<(u64, u64), Command>,
}

fn trace(
    lean: &mut project::LeanMetadata,
    options: &Hotspots,
    project_dir: &Path,
    listed: &[(&File, &Command)],
    expected: &Profile,
) -> Result<BTreeMap<String, TracedFile>> {
    let mut targets = Targets::new();
    for (file, command) in listed {
        targets
            .entry(file.path.clone())
            .or_default()
            .insert((command.range.start.line, command.range.start.column));
    }
    let record = Record {
        project_dir: project_dir.to_path_buf(),
        paths: targets.keys().map(PathBuf::from).collect(),
        output_file: None,
        jobs: options.jobs.unwrap_or_else(default_jobs),
        file_timeout_seconds: options.file_timeout_seconds,
        detail: Detail::Steps,
        step_threshold_ns: TRACED_THRESHOLD_NS,
        capture_threshold_ms: TRACED_THRESHOLD_NS / 1_000_000,
    };
    let profile = project::record(lean, &record, Some(&targets))?;
    if profile.toolchain != expected.toolchain || profile.conditions.r#async {
        return Err(Error::target(
            "traced measurement conditions differ from recording",
        ));
    }
    let mut traced = BTreeMap::new();
    for file in profile.files {
        let original = expected
            .files
            .iter()
            .find(|original| original.path == file.path)
            .ok_or_else(|| Error::target("traced measurement returned an unexpected file"))?;
        if file.source_sha256 != original.source_sha256 {
            return Err(Error::target(format!(
                "source changed during measurement: {}",
                file.path
            )));
        }
        let mut commands = BTreeMap::new();
        for command in file.commands {
            let start = (command.range.start.line, command.range.start.column);
            if commands.insert(start, command).is_some() {
                return Err(Error::target(format!(
                    "duplicate traced command at {}:{}:{}",
                    file.path, start.0, start.1
                )));
            }
        }
        traced.insert(
            file.path,
            TracedFile {
                has_errors: file.has_errors,
                commands,
            },
        );
    }
    Ok(traced)
}

fn breakdown(
    traced_files: &mut BTreeMap<String, TracedFile>,
    file: &File,
    command: &Command,
    failed: &mut bool,
) -> Result<Option<Traced>> {
    let path = &file.path;
    let start = (command.range.start.line, command.range.start.column);
    let traced = traced_files
        .get_mut(path)
        .ok_or_else(|| Error::target(format!("traced measurement found no file {path}")))?;
    *failed |= traced.has_errors;
    let Some(measured) = traced.commands.remove(&start) else {
        let message = format!(
            "traced measurement found no command at {path}:{}:{}",
            start.0, start.1
        );
        if traced.has_errors {
            eprintln!("leanwake: {message}; its breakdown is unavailable");
            return Ok(None);
        }
        return Err(Error::target(message));
    };
    if measured.key != command.key && !measured.has_errors {
        return Err(Error::target(format!(
            "source changed during measurement: {path} has Key {:?} instead of {:?}",
            measured.key, command.key
        )));
    }
    if measured.has_errors {
        eprintln!(
            "leanwake: traced measurement of {path}:{} {} reported errors; its breakdown is incomplete",
            start.0, command.key
        );
        *failed = true;
    }
    let steps = measured
        .steps
        .as_deref()
        .ok_or_else(|| Error::internal("traced command has no Steps"))?;
    Ok(Some(Traced {
        elapsed_ns: measured.elapsed_ns,
        has_errors: measured.has_errors,
        inside: inside(steps, measured.elapsed_ns),
    }))
}

pub fn run(options: Hotspots, output: Output) -> Result<u8> {
    let mut lean = project::LeanMetadata::default();
    let (profile, detail) = match (&options.project_dir, &options.profile) {
        (Some(project_dir), None) => {
            let record = Record {
                project_dir: project_dir.clone(),
                paths: options.paths.clone(),
                output_file: None,
                jobs: options.jobs.unwrap_or_else(default_jobs),
                file_timeout_seconds: options.file_timeout_seconds,
                detail: Detail::None,
                step_threshold_ns: STEP_THRESHOLD_NS,
                capture_threshold_ms: 0,
            };
            (
                project::record(&mut lean, &record, None)?,
                options.detail.unwrap_or(Detail::Steps),
            )
        }
        (project_dir, Some(input)) => {
            if project_dir.is_none() && options.detail == Some(Detail::Steps) {
                return Err(Error::parameter(
                    "--detail steps measures the project again; use --project-dir",
                ));
            }
            if project_dir.is_none()
                && (options.jobs.is_some() || options.file_timeout_seconds.is_some())
                || !options.paths.is_empty()
            {
                return Err(Error::parameter(
                    "--jobs, --file-timeout-seconds and --paths apply to --project-dir",
                ));
            }
            let profile = crate::model::read(input, "--profile")?;
            profile.validate("--profile")?;
            if profile.conditions.detail != Detail::None {
                return Err(Error::target(
                    "--profile: list-hotspots ranks untraced elapsed times; use a profile recorded with --detail none",
                ));
            }
            let detail = if let Some(project_dir) = project_dir {
                if options.detail == Some(Detail::None) {
                    return Err(Error::parameter(
                        "--profile with --project-dir requires --detail steps",
                    ));
                }
                project::validate_checkpoint(&mut lean, &profile, project_dir)?;
                Detail::Steps
            } else {
                Detail::None
            };
            (profile, detail)
        }
        _ => {
            return Err(Error::parameter(
                "use --project-dir, --profile, or both for checkpoint tracing",
            ));
        }
    };
    let ranked = profile.ranked_commands(|_, _| true);
    let total = sum(ranked.iter().map(|(_, command)| command.elapsed_ns))?;
    let listed: Vec<_> = ranked.into_iter().take(options.limit).collect();
    let listed_total = sum(listed.iter().map(|(_, command)| command.elapsed_ns))?;
    let files_with_errors = profile.files.iter().filter(|file| file.has_errors).count();
    let mut failed = files_with_errors > 0;
    let mut traced = match (detail, &options.project_dir) {
        (Detail::Steps, Some(project_dir)) if !listed.is_empty() => {
            Some(trace(&mut lean, &options, project_dir, &listed, &profile)?)
        }
        _ => None,
    };
    let mut hotspots = Vec::new();
    for (file, command) in &listed {
        let traced = match &mut traced {
            Some(traced) => breakdown(traced, file, command, &mut failed)?,
            None => None,
        };
        hotspots.push(Hotspot {
            path: file.path.clone(),
            module: file.module.clone(),
            key: command.key.clone(),
            name: command
                .names
                .first()
                .map_or(command.kind.as_str(), |name| display_name(name))
                .to_owned(),
            kind: command.kind.clone(),
            range: command.range.clone(),
            elapsed_ns: command.elapsed_ns,
            share: share(command.elapsed_ns, total),
            heartbeats: command.heartbeats,
            has_errors: command.has_errors,
            traced,
        });
    }
    if files_with_errors > 0 {
        eprintln!("leanwake: {files_with_errors} files have errors");
    }
    let listing = Listing {
        detail,
        elapsed_ns: total,
        commands: profile.files.iter().map(|file| file.commands.len()).sum(),
        files: profile.files.len(),
        files_with_errors,
        listed_elapsed_ns: listed_total,
        listed_share: share(listed_total, total),
        hotspots,
    };
    emit(&listing, output)?;
    Ok(if failed { 254 } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Position;

    fn span(l1: u64, c1: u64, l2: u64, c2: u64) -> Range {
        Range {
            start: Position {
                line: l1,
                column: c1,
            },
            end: Position {
                line: l2,
                column: c2,
            },
        }
    }

    fn tactic(
        kind: Option<&str>,
        range: Option<Range>,
        elapsed_ns: u64,
        children: Vec<Step>,
    ) -> Step {
        Step {
            class: TACTIC.into(),
            kind: kind.map(Into::into),
            elapsed_ns,
            range,
            children,
        }
    }

    fn trace_node(class: &str, elapsed_ns: u64, children: Vec<Step>) -> Step {
        Step {
            class: class.into(),
            kind: None,
            elapsed_ns,
            range: None,
            children,
        }
    }

    #[test]
    fn inside_matches_recursive_grouping_on_overlapping_ranges() {
        fn tree(seed: &mut u64, depth: usize) -> Step {
            *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let bits = *seed >> 32;
            let children = (0..if depth == 0 { 0 } else { bits % 4 })
                .map(|_| tree(seed, depth - 1))
                .collect();
            let elapsed = (bits >> 4) % 8;
            let column = (bits >> 8) % 3;
            let range = Some(span(1, column, 1, column + 4));
            match (bits >> 12) % 6 {
                0 => trace_node("Meta", elapsed, children),
                1 => tactic(None, None, elapsed, children),
                2 => tactic(None, range, elapsed, children),
                3 => tactic(Some(WRAPPERS[0]), range, elapsed, children),
                4 => tactic(Some("simp"), range, elapsed, children),
                _ => tactic(Some("omega"), range, elapsed, children),
            }
        }

        fn collect<'a>(step: &'a Step, tactics: &mut Vec<&'a Step>) {
            if tactic_range(step).is_some() {
                tactics.push(step);
            }
            for child in &step.children {
                collect(child, tactics);
            }
        }

        fn visit(step: &Step, entries: &mut Vec<Inside>) {
            let mut tactics = Vec::new();
            collect(step, &mut tactics);
            let range = tactic_range(step)
                .filter(|range| tactics.iter().all(|t| t.range.as_ref() == Some(range)));
            let (kind, elapsed) = if range.is_some() {
                let named = tactics
                    .into_iter()
                    .find(|t| !WRAPPERS.contains(&t.kind.as_deref().unwrap_or_default()));
                (
                    Some(named.unwrap_or(step).kind.clone().unwrap_or_default()),
                    step.elapsed_ns,
                )
            } else {
                let mut elapsed = step.elapsed_ns;
                for child in &step.children {
                    visit(child, entries);
                    elapsed = elapsed.saturating_sub(child.elapsed_ns);
                }
                (None, elapsed)
            };
            if let Some(entry) = entries
                .iter_mut()
                .find(|e| e.class == step.class && e.kind == kind && e.range.as_ref() == range)
            {
                entry.count += 1;
                entry.elapsed_ns += elapsed;
            } else {
                entries.push(Inside {
                    class: step.class.clone(),
                    kind,
                    range: range.cloned(),
                    count: 1,
                    elapsed_ns: elapsed,
                    share: 0.0,
                });
            }
        }

        let mut seed = 42;
        for total in 0..256 {
            let steps = [tree(&mut seed, 6), tree(&mut seed, 6)];
            let mut expected = Vec::new();
            for step in &steps {
                visit(step, &mut expected);
            }
            for entry in &mut expected {
                entry.share = share(entry.elapsed_ns, total);
            }
            expected.sort_by_key(|e| {
                (
                    std::cmp::Reverse(e.elapsed_ns),
                    e.range.as_ref().map(range_key),
                    e.kind.clone(),
                    e.class.clone(),
                )
            });
            assert_eq!(inside(&steps, total), expected);
        }
    }

    #[test]
    fn inside_handles_empty_zero_elapsed_and_null_range_tactics() {
        assert!(inside(&[], 0).is_empty());
        assert!(inside(&[], 1_000).is_empty());

        let r = span(2, 4, 2, 10);
        let zero = inside(
            &[tactic(
                Some("Lean.Parser.Tactic.simp"),
                Some(r.clone()),
                0,
                vec![],
            )],
            0,
        );
        assert_eq!(zero.len(), 1);
        assert_eq!(zero[0].elapsed_ns, 0);
        assert_eq!(zero[0].share, 0.0);

        let null_tactic = vec![tactic(
            Some("Lean.Parser.Tactic.simp"),
            None,
            100,
            vec![trace_node("Meta.whnf", 40, vec![])],
        )];
        let fallback = inside(&null_tactic, 100);
        assert_eq!(fallback.len(), 2);
        assert!(
            fallback
                .iter()
                .all(|e| e.kind.is_none() && e.range.is_none())
        );
        assert_eq!(fallback[0].class, TACTIC);
        assert_eq!(fallback[0].elapsed_ns, 60);
        assert_eq!(fallback[1].class, "Meta.whnf");
        assert_eq!(fallback[1].elapsed_ns, 40);
    }

    #[test]
    fn inside_unwraps_same_range_sequences_and_avoids_multi_range_double_counting() {
        let r_same = span(5, 2, 5, 16);
        let same_range_tree = vec![tactic(
            Some("Lean.Parser.Tactic.tacticSeq"),
            Some(r_same.clone()),
            500,
            vec![tactic(
                Some("Lean.Parser.Tactic.rwSeq"),
                Some(r_same.clone()),
                480,
                vec![tactic(
                    Some("Lean.Parser.Tactic.rewrite"),
                    Some(r_same.clone()),
                    450,
                    vec![],
                )],
            )],
        )];
        let unwrapped = inside(&same_range_tree, 1_000);
        assert_eq!(unwrapped.len(), 1);
        assert_eq!(
            unwrapped[0].kind.as_deref(),
            Some("Lean.Parser.Tactic.rwSeq")
        );
        assert_eq!(unwrapped[0].elapsed_ns, 500);
        assert_eq!(unwrapped[0].count, 1);

        let seq_only_tree = vec![tactic(
            Some("Lean.Parser.Tactic.tacticSeq"),
            Some(r_same.clone()),
            300,
            vec![tactic(
                Some("Lean.Parser.Tactic.tacticSeq1Indented"),
                Some(r_same.clone()),
                290,
                vec![],
            )],
        )];
        let seq_only = inside(&seq_only_tree, 300);
        assert_eq!(seq_only.len(), 1);
        assert_eq!(
            seq_only[0].kind.as_deref(),
            Some("Lean.Parser.Tactic.tacticSeq")
        );
        assert_eq!(seq_only[0].elapsed_ns, 300);

        let outer = span(3, 2, 6, 10);
        let left = span(4, 4, 4, 12);
        let right = span(5, 4, 5, 18);
        let multi = vec![tactic(
            Some("Lean.Parser.Tactic.allGoals"),
            Some(outer),
            900,
            vec![
                tactic(
                    Some("Lean.Parser.Tactic.simp"),
                    Some(left.clone()),
                    200,
                    vec![],
                ),
                tactic(
                    Some("Lean.Parser.Tactic.simp"),
                    Some(left.clone()),
                    250,
                    vec![],
                ),
                tactic(
                    Some("Lean.Parser.Tactic.omega"),
                    Some(right.clone()),
                    400,
                    vec![],
                ),
            ],
        )];
        let grouped = inside(&multi, 1_000);
        assert_eq!(grouped.len(), 3);
        assert_eq!(grouped[2].class, TACTIC);
        assert_eq!(grouped[2].kind, None);
        assert_eq!(grouped[2].elapsed_ns, 50);
        assert_eq!(grouped[0].kind.as_deref(), Some("Lean.Parser.Tactic.simp"));
        assert_eq!(grouped[0].count, 2);
        assert_eq!(grouped[0].elapsed_ns, 450);
        assert_eq!(grouped[1].kind.as_deref(), Some("Lean.Parser.Tactic.omega"));
        assert_eq!(grouped[1].count, 1);
        assert_eq!(grouped[1].elapsed_ns, 400);
    }

    #[test]
    fn inside_reports_uncovered_self_time_next_to_small_tactics() {
        let range = span(3, 4, 3, 12);
        let tree = vec![trace_node(
            "Elab.command",
            1_000,
            vec![
                trace_node(
                    "Meta.whnf",
                    900,
                    vec![tactic(
                        Some("Lean.Parser.Tactic.simp"),
                        Some(range),
                        10,
                        vec![trace_node("Meta.synthInstance", 5, vec![])],
                    )],
                ),
                trace_node("addDecl", 60, vec![]),
            ],
        )];
        let entries = inside(&tree, 1_000);
        let summary: Vec<_> = entries
            .iter()
            .map(|entry| {
                (
                    entry.class.as_str(),
                    entry.kind.as_deref(),
                    entry.elapsed_ns,
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                ("Meta.whnf", None, 890),
                ("addDecl", None, 60),
                ("Elab.command", None, 40),
                (TACTIC, Some("Lean.Parser.Tactic.simp"), 10),
            ]
        );
        assert_eq!(
            entries.iter().map(|entry| entry.elapsed_ns).sum::<u64>(),
            1_000
        );
    }

    #[test]
    fn inside_names_the_tactic_below_parentheses_and_focus() {
        let range = span(5, 2, 5, 16);
        for wrapper in ["Lean.Parser.Tactic.paren", "Lean.Parser.Tactic.focus"] {
            let tree = vec![tactic(
                Some(wrapper),
                Some(range.clone()),
                100,
                vec![tactic(
                    Some("Lean.Parser.Tactic.omega"),
                    Some(range.clone()),
                    90,
                    vec![],
                )],
            )];
            let entries = inside(&tree, 100);
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].kind.as_deref(), Some("Lean.Parser.Tactic.omega"));
            assert_eq!(entries[0].elapsed_ns, 100);
        }
    }

    #[test]
    fn display_names_drop_private_prefixes_and_mark_incomplete_breakdowns() {
        assert_eq!(display_name("_private.Hot.Slow.0.Hot.helper"), "Hot.helper");
        assert_eq!(display_name("Hot.helper"), "Hot.helper");
        assert_eq!(display_name("_private.Hot"), "_private.Hot");
        let mut traced = Traced {
            elapsed_ns: 100,
            has_errors: true,
            inside: inside(&[trace_node("addDecl", 100, vec![])], 100),
        };
        assert_eq!(describe_traced(&traced), "addDecl x1 100.0% (incomplete)");
        traced.has_errors = false;
        assert_eq!(describe_traced(&traced), "addDecl x1 100.0%");
        traced.has_errors = true;
        traced.inside.clear();
        assert_eq!(describe_traced(&traced), "- (incomplete)");
    }

    #[test]
    fn inside_saturates_near_u64_max_without_overflow() {
        let r = span(1, 0, 1, 8);
        let tactics = vec![
            tactic(
                Some("Lean.Parser.Tactic.decide"),
                Some(r.clone()),
                u64::MAX - 5,
                vec![],
            ),
            tactic(Some("Lean.Parser.Tactic.decide"), Some(r), 100, vec![]),
        ];
        let res = inside(&tactics, u64::MAX);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].count, 2);
        assert_eq!(res[0].elapsed_ns, u64::MAX);

        let non_tactics = vec![
            trace_node(
                "Kernel",
                u64::MAX,
                vec![
                    trace_node("Child", u64::MAX - 10, vec![]),
                    trace_node("Child", u64::MAX - 10, vec![]),
                ],
            ),
            trace_node("Child", 500, vec![]),
        ];
        let class_res = inside(&non_tactics, u64::MAX);
        let child = class_res.iter().find(|e| e.class == "Child").unwrap();
        assert_eq!(child.count, 3);
        assert_eq!(child.elapsed_ns, u64::MAX);
    }
}
