#[cfg(unix)]
mod common;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);
static GOOD: OnceLock<(PathBuf, Value)> = OnceLock::new();
static HOTSPOTS: OnceLock<(PathBuf, Value)> = OnceLock::new();
static STEPS: OnceLock<(PathBuf, Value)> = OnceLock::new();

fn cli(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_leanwake"))
        .args(args)
        .output()
        .unwrap()
}

fn assert_code(output: &Output, code: i32) {
    assert_eq!(
        output.status.code(),
        Some(code),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn copy_tree(source: &Path, target: &Path, build: bool) {
    std::fs::create_dir_all(target).unwrap();
    for entry in std::fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        if !build && (entry.file_name() == ".lake" || entry.file_name() == "lake-manifest.json") {
            continue;
        }
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target.join(entry.file_name()), build);
        } else {
            std::fs::copy(entry.path(), target.join(entry.file_name())).unwrap();
        }
    }
}

fn copy(source: &Path, build: bool) -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!(
            "test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
    copy_tree(source, &dir, build);
    dir
}

fn fixture(name: &str) -> PathBuf {
    copy(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name),
        false,
    )
}

fn recorded(
    shared: &OnceLock<(PathBuf, Value)>,
    name: &str,
    record: impl FnOnce(&Path) -> Value,
) -> (PathBuf, Value) {
    let (root, profile) = shared.get_or_init(|| {
        let root = fixture(name);
        assert_code(&lake_build(&root), 0);
        let profile = record(&root);
        (root, profile)
    });
    (copy(root, true), profile.clone())
}

fn good() -> (PathBuf, Value) {
    recorded(&GOOD, "good", |root| record(root, 0))
}

fn hotspots_fixture() -> (PathBuf, Value) {
    recorded(&HOTSPOTS, "hotspots", |root| record(root, 0))
}

fn steps_fixture() -> (PathBuf, Value) {
    recorded(&STEPS, "steps", |root| record_steps(root, "0"))
}

fn record(root: &Path, code: i32) -> Value {
    let output = cli(&[
        "profile",
        "record-profile",
        "--project-dir",
        root.to_str().unwrap(),
        "--jobs",
        "4",
    ]);
    assert_code(&output, code);
    serde_json::from_slice(&output.stdout).unwrap()
}

fn commands(profile: &Value) -> Vec<&Value> {
    profile["Files"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|file| file["Commands"].as_array().unwrap())
        .collect()
}

fn pascal_case(value: &Value) {
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                assert!(key.chars().next().unwrap().is_ascii_uppercase(), "{key}");
                assert!(!key.contains('_'), "{key}");
                pascal_case(value);
            }
        }
        Value::Array(values) => {
            for value in values {
                pascal_case(value);
            }
        }
        _ => (),
    }
}

fn lake_build(root: &Path) -> Output {
    Command::new("lake")
        .current_dir(root)
        .args(["--no-cache", "build"])
        .output()
        .unwrap()
}

#[test]
fn help_and_syntax_follow_the_command_tree() {
    for args in [vec!["--version"], vec!["profile", "--version"]] {
        assert_code(&cli(&args), 0);
    }
    for args in [
        vec![],
        vec!["unknown"],
        vec!["profile"],
        vec!["profile", "record-profile"],
        vec![
            "profile",
            "record-profile",
            "--project-dir",
            ".",
            "--jobs",
            "0",
        ],
        vec![
            "profile",
            "record-profile",
            "--project-dir",
            ".",
            "--detail",
            "unknown",
        ],
        vec!["profile", "list-files", "bare.json"],
        vec!["profile", "list-files", "--profile", "{}"],
        vec![
            "profile",
            "list-files",
            "--profile",
            "file://missing-profile.json",
        ],
    ] {
        assert_code(&cli(&args), 252);
    }
}

#[test]
fn records_are_deterministic_and_preserve_lake_configuration() {
    let (root, first) = good();
    let second = record(&root, 0);
    pascal_case(&first);
    assert_eq!(
        first["Conditions"],
        json!({"Async": false, "Detail": "none"})
    );
    assert_eq!(first["Files"].as_array().unwrap().len(), 3);
    let signature = |profile: &Value| {
        commands(profile)
            .iter()
            .map(|row| (row["Key"].clone(), row["Heartbeats"].clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(signature(&first), signature(&second));
    for file in first["Files"].as_array().unwrap() {
        assert_eq!(file["HasErrors"], false);
        let input = std::fs::read(root.join(file["Path"].as_str().unwrap())).unwrap();
        let hash: String = Sha256::digest(input)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(file["SourceSha256"], hash);
    }
    let rows = commands(&first);
    for name in [
        "Sample.answer",
        "Sample.answer_eq",
        "Sample.Box",
        "Sample.instInhabitedBox",
        "Sample.zEven",
        "Sample.café",
        "Sample.heavy",
        "Sample.nested",
    ] {
        assert!(
            rows.iter()
                .any(|row| row["Names"].as_array().unwrap().contains(&json!(name))),
            "missing {name}: {rows:?}"
        );
    }
    for name in ["Sample.heavy", "Sample.nested"] {
        let row = rows
            .iter()
            .find(|row| row["Names"].as_array().unwrap().contains(&json!(name)))
            .unwrap();
        assert!(
            row["Heartbeats"].as_u64().unwrap() > 100_000,
            "proof work missing: {row}"
        );
    }
    let mutual = rows
        .iter()
        .find(|row| row["Kind"] == "Lean.Parser.Command.mutual")
        .unwrap();
    assert_eq!(mutual["Names"], json!(["Sample.zEven", "Sample.aOdd"]));
    assert_eq!(mutual["Key"], "Sample.zEven");
    let structure = rows.iter().find(|row| row["Key"] == "Sample.Box").unwrap();
    assert_eq!(
        structure["Names"],
        json!(["Sample.Box", "Sample.Box.mk", "Sample.Box.value"])
    );
    assert!(
        rows.iter()
            .any(|row| row["Kind"] == "Lean.Parser.Command.exit")
    );
    assert!(!rows.iter().any(|row| row["Key"] == "skippedAfterExit"));
    let examples: Vec<_> = rows
        .iter()
        .filter(|row| {
            row["Names"] == json!([]) && row["Key"].as_str().unwrap().contains("::declaration:")
        })
        .collect();
    assert_eq!(examples.len(), 2, "{examples:?}");
    let keys: Vec<_> = examples
        .iter()
        .map(|row| row["Key"].as_str().unwrap())
        .collect();
    assert_eq!(keys[0].strip_suffix("#1"), keys[1].strip_suffix("#2"));
    assert!(keys[0].ends_with("#1"));
    let source = "example : answer = 42 := rfl";
    let hash: String = Sha256::digest(source)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert!(keys[0].contains(&hash[..12]));
    for row in rows {
        assert_eq!(row["HasErrors"], false);
        assert!(row.get("Steps").is_none());
        if !row["Names"].as_array().unwrap().is_empty() {
            assert_eq!(row["Key"], row["Names"][0]);
        }
        assert!(row["Range"]["Start"]["Line"].as_u64().unwrap() > 0);
    }
    let output_file = root.join("profile.json");
    let output = cli(&[
        "profile",
        "record-profile",
        "--project-dir",
        root.to_str().unwrap(),
        "--paths",
        "Sample/Basic.lean",
        "--output-file",
        output_file.to_str().unwrap(),
    ]);
    assert_code(&output, 0);
    assert!(output.stdout.is_empty());
    let uri = format!("file://{}", output_file.display());
    let output = cli(&[
        "profile",
        "list-commands",
        "--profile",
        &uri,
        "--limit",
        "2",
    ]);
    assert_code(&output, 0);
    let listed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(listed["Commands"].as_array().unwrap().len(), 2);
    assert!(
        listed["Commands"][0]["ElapsedNs"].as_u64() >= listed["Commands"][1]["ElapsedNs"].as_u64()
    );
    for format in ["json", "text", "table"] {
        let output = cli(&[
            "profile",
            "list-files",
            "--profile",
            &uri,
            "--output",
            format,
        ]);
        assert_code(&output, 0);
        assert!(!output.stdout.is_empty());
    }
}

#[test]
fn errors_are_recorded_without_stopping_other_files() {
    let root = fixture("errors");
    assert!(!lake_build(&root).status.success());
    let profile = record(&root, 254);
    assert_eq!(profile["Files"].as_array().unwrap().len(), 5);
    assert_eq!(
        profile["Files"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|file| file["HasErrors"] == true)
            .count(),
        4
    );
    for path in ["Errors/Dependent.lean", "Errors/Missing.lean"] {
        let file = profile["Files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|file| file["Path"] == path)
            .unwrap();
        assert_eq!(file["HasErrors"], true);
        assert_eq!(file["Commands"], json!([]));
    }
    assert!(
        commands(&profile)
            .iter()
            .any(|row| row["Key"] == "afterError" && row["HasErrors"] == false)
    );
    assert!(
        commands(&profile)
            .iter()
            .any(|row| row["Key"] == "valid" && row["HasErrors"] == false)
    );
    assert!(
        commands(&profile)
            .iter()
            .any(|row| row["HasErrors"] == true)
    );
}

#[test]
fn adapter_crash_is_recorded_without_stopping_other_files() {
    let root = fixture("errors");
    std::fs::write(
        root.join("Errors/Exit.lean"),
        "#eval (IO.Process.exit 3 : IO Unit)\n",
    )
    .unwrap();
    let profile = record(&root, 254);
    assert_eq!(profile["Files"].as_array().unwrap().len(), 6);
    let crashed = profile["Files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|file| file["Path"] == "Errors/Exit.lean")
        .unwrap();
    assert_eq!(crashed["HasErrors"], true);
    assert_eq!(crashed["Commands"], json!([]));
    assert!(
        commands(&profile)
            .iter()
            .any(|row| row["Key"] == "valid" && row["HasErrors"] == false)
    );
    assert!(
        commands(&profile)
            .iter()
            .any(|row| row["Key"] == "afterError" && row["HasErrors"] == false)
    );
}

#[test]
fn heartbeat_limits_match_lake_build() {
    let root = fixture("budget");
    assert!(!lake_build(&root).status.success());
    let profile = record(&root, 254);
    assert!(
        commands(&profile)
            .iter()
            .any(|row| row["HasErrors"] == true)
    );
    let config = root.join("lakefile.toml");
    let text = std::fs::read_to_string(&config)
        .unwrap()
        .replace("maxHeartbeats = 1", "maxHeartbeats = 200000");
    std::fs::write(config, text).unwrap();
    assert_code(&lake_build(&root), 0);
    assert_eq!(record(&root, 0)["Files"][0]["HasErrors"], false);
}

#[test]
fn changing_lake_options_changes_elaboration_success() {
    let root = fixture("good");
    let config = root.join("lakefile.toml");
    let original = std::fs::read_to_string(&config).unwrap();
    for (from, to) in [
        ("autoImplicit = false", "autoImplicit = true"),
        ("maxRecDepth=1234", "maxRecDepth=1235"),
        (
            "linter.unusedVariables=false",
            "linter.unusedVariables=true",
        ),
    ] {
        std::fs::write(&config, original.replace(from, to)).unwrap();
        assert!(!lake_build(&root).status.success(), "mutation {from}");
        let profile = record(&root, 254);
        assert!(
            profile["Files"]
                .as_array()
                .unwrap()
                .iter()
                .any(|file| file["HasErrors"] == true)
        );
    }
    std::fs::write(config, original).unwrap();
    assert_code(&lake_build(&root), 0);
    record(&root, 0);
}

#[test]
fn default_targets_include_executables_and_use_lake_source_paths_and_plugins() {
    let root = fixture("layout");
    assert_code(&lake_build(&root), 0);
    let profile = record(&root, 0);
    let paths: Vec<_> = profile["Files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["Path"].as_str().unwrap())
        .collect();
    assert!(paths.contains(&"src/App.lean"));
    assert!(paths.contains(&"src/First.lean"));
    assert!(paths.contains(&"src/First/More.lean"));
    assert!(!paths.contains(&"src/Unused.lean"));
    assert!(commands(&profile).iter().any(|row| row["Key"] == "first"));
    let setup = Command::new("lake")
        .current_dir(&root)
        .args(["--no-cache", "-J", "query", "+First:setup"])
        .output()
        .unwrap();
    assert_code(&setup, 0);
    let setup: Value = serde_json::from_slice(&setup.stdout).unwrap();
    assert!(!setup["plugins"].as_array().unwrap().is_empty());
    let selected = cli(&[
        "profile",
        "record-profile",
        "--project-dir",
        root.to_str().unwrap(),
        "--paths",
        "src/Unused.lean",
    ]);
    assert_code(&selected, 254);
    let selected: Value = serde_json::from_slice(&selected.stdout).unwrap();
    assert_eq!(selected["Files"][0]["Path"], "src/Unused.lean");
    assert_eq!(selected["Files"][0]["HasErrors"], true);
}

#[test]
fn explicit_paths_skip_hidden_files_and_symlinks_and_support_external_modules() {
    let root = fixture("good");
    let dir = root.join("scratch");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("One.lean"), "def externalValue : Nat := 3\n").unwrap();
    std::fs::write(dir.join(".Hidden.lean"), "invalid syntax\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(dir.join("One.lean"), dir.join("Link.lean")).unwrap();
    let out = cli(&[
        "profile",
        "record-profile",
        "--project-dir",
        root.to_str().unwrap(),
        "--paths",
        "scratch",
    ]);
    assert_code(&out, 0);
    let profile: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(profile["Files"].as_array().unwrap().len(), 1);
    assert_eq!(profile["Files"][0]["Path"], "scratch/One.lean");
    assert_eq!(profile["Files"][0]["Commands"][0]["Key"], "externalValue");
    let out = cli(&[
        "profile",
        "record-profile",
        "--project-dir",
        root.to_str().unwrap(),
        "--paths",
        "scratch/.Hidden.lean",
        "scratch/One.lean",
    ]);
    assert_code(&out, 0);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        stderr
            .matches("skipped because it is a hidden path")
            .count(),
        1
    );
    assert!(!stderr.contains("symbolic link"), "{stderr}");
    let profile: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(profile["Files"].as_array().unwrap().len(), 1);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&dir, root.join("linked")).unwrap();
        let out = cli(&[
            "profile",
            "record-profile",
            "--project-dir",
            root.to_str().unwrap(),
            "--paths",
            "linked/One.lean",
        ]);
        assert_code(&out, 252);
        assert!(String::from_utf8_lossy(&out.stderr).contains("symbolic link"));
    }
    let out = cli(&[
        "profile",
        "record-profile",
        "--project-dir",
        root.to_str().unwrap(),
        "--paths",
        "../..",
    ]);
    assert_code(&out, 252);
}

#[test]
fn stdin_profiles_and_file_parameters_work() {
    use std::io::Write;
    use std::process::Stdio;
    let input = json!({"SchemaVersion":2,"Tool":{"Name":"leanwake","Version":"0.2.0"},"Toolchain":"test","Conditions":{"Async":false,"Detail":"none"},"Files":[]});
    let mut child = Command::new(env!("CARGO_BIN_EXE_leanwake"))
        .args(["profile", "list-files", "--profile", "file:///dev/stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_code(&out, 0);
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap(),
        json!({"Files": []})
    );
    let out = cli(&[
        "profile",
        "list-commands",
        "--profile",
        &input.to_string(),
        "--output",
        "table",
    ]);
    assert_code(&out, 0);
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "ElapsedNs  Heartbeats  Path  Key  HasErrors\n"
    );
}

#[cfg(unix)]
#[test]
fn stdin_parameter_reads_inherited_socket_without_reopening() {
    use std::io::Write;
    use std::net::Shutdown;
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    use std::process::Stdio;
    let input = json!({"SchemaVersion":2,"Tool":{"Name":"leanwake","Version":"0.2.0"},"Toolchain":"test","Conditions":{"Async":false,"Detail":"none"},"Files":[]});
    for uri in ["file:///dev/stdin", "file:///dev/fd/0"] {
        let (reader, mut writer) = UnixStream::pair().unwrap();
        writer.write_all(input.to_string().as_bytes()).unwrap();
        writer.shutdown(Shutdown::Write).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_leanwake"))
            .args(["profile", "list-files", "--profile", uri])
            .stdin(Stdio::from(OwnedFd::from(reader)))
            .output()
            .unwrap();
        assert_code(&out, 0);
        assert_eq!(
            serde_json::from_slice::<Value>(&out.stdout).unwrap(),
            json!({"Files": []})
        );
    }
    let (reader, mut writer) = UnixStream::pair().unwrap();
    writer.write_all(input.to_string().as_bytes()).unwrap();
    writer.shutdown(Shutdown::Write).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_leanwake"))
        .args([
            "profile",
            "compare-profiles",
            "--base-profile",
            "file:///dev/stdin",
            "--head-profile",
            "file:///dev/stdin",
        ])
        .stdin(Stdio::from(OwnedFd::from(reader)))
        .output()
        .unwrap();
    assert_code(&out, 252);
}

#[test]
fn module_realization_snapshots_preserve_success_and_unchanged_comparisons() {
    let root = fixture("modules");
    assert_code(&lake_build(&root), 0);
    let first = record(&root, 0);
    let second = record(&root, 0);
    let rows = commands(&first);
    let theorem = rows
        .iter()
        .find(|row| row["Key"] == "yearStart_decomp")
        .unwrap();
    assert_eq!(theorem["HasErrors"], false);
    assert!(theorem["Heartbeats"].as_u64().unwrap() > 100_000);
    let non_public = rows
        .iter()
        .find(|row| {
            row["Names"]
                .as_array()
                .unwrap()
                .iter()
                .any(|n| n.as_str().unwrap().ends_with("nonPublicDecomp"))
        })
        .unwrap();
    assert_eq!(non_public["Key"], non_public["Names"][0]);
    let private_def = rows
        .iter()
        .find(|row| {
            row["Names"]
                .as_array()
                .unwrap()
                .iter()
                .any(|n| n.as_str().unwrap().ends_with("privateHelper"))
        })
        .unwrap();
    assert_eq!(private_def["Key"], private_def["Names"][0]);
    let keys = |profile: &Value| {
        commands(profile)
            .iter()
            .map(|row| row["Key"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(keys(&first), keys(&second));
    let result = comparison(&first, &second, &[], 0);
    assert_eq!(result["Summary"]["Unchanged"], rows.len());
    assert_eq!(result["Summary"]["Regressed"], 0);
    assert_eq!(result["Summary"]["Improved"], 0);
    assert_eq!(result["Summary"]["Added"], 0);
    assert_eq!(result["Summary"]["Removed"], 0);
}

#[cfg(target_os = "linux")]
#[test]
fn child_process_dies_when_host_is_killed() {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let root = fixture("good");
    let bin = root.join("bin");
    std::fs::create_dir(&bin).unwrap();
    let shell = Command::new("sh")
        .args(["-c", "command -v sh"])
        .output()
        .unwrap();
    assert_code(&shell, 0);
    let shell = String::from_utf8(shell.stdout).unwrap();
    let fake_lean = bin.join("lean");
    common::executable(
        &fake_lean,
        format!(
            "#!{}\necho $$ > \"$LEANWAKE_TEST_PID\"\nexec sleep 3600\n",
            shell.trim()
        )
        .as_bytes(),
    );
    let pid_file = root.join("child.pid");
    let mut paths = vec![bin];
    paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
    let mut host = Command::new(env!("CARGO_BIN_EXE_leanwake"))
        .args(["profile", "record-profile", "--project-dir"])
        .arg(&root)
        .env("PATH", std::env::join_paths(paths).unwrap())
        .env("LEANWAKE_TEST_PID", &pid_file)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(120);
    let pid = loop {
        if let Ok(text) = std::fs::read_to_string(&pid_file)
            && let Ok(pid) = text.trim().parse::<i32>()
        {
            break Some(pid);
        }
        if Instant::now() >= deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    host.kill().unwrap();
    host.wait().unwrap();
    let pid = pid.expect("host did not start the child");
    let running = || {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| {
                stat.rsplit_once(") ")
                    .map(|(_, tail)| !tail.starts_with('Z'))
            })
            .unwrap_or(false)
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    while running() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let leaked = running();
    if leaked {
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
    assert!(!leaked, "child {pid} survived the host's SIGKILL");
}

fn compare(base: &Value, head: &Value, options: &[&str]) -> Output {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!(
            "compare-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("base.json"), base.to_string()).unwrap();
    std::fs::write(directory.join("head.json"), head.to_string()).unwrap();
    let base = format!("file://{}", directory.join("base.json").display());
    let head = format!("file://{}", directory.join("head.json").display());
    let mut args = vec![
        "profile",
        "compare-profiles",
        "--base-profile",
        &base,
        "--head-profile",
        &head,
    ];
    args.extend_from_slice(options);
    let output = cli(&args);
    std::fs::remove_dir_all(directory).unwrap();
    output
}

fn comparison(base: &Value, head: &Value, options: &[&str], code: i32) -> Value {
    let output = compare(base, head, options);
    assert_code(&output, code);
    let result = serde_json::from_slice(&output.stdout).unwrap();
    pascal_case(&result);
    result
}

fn synthetic_profile(entries: &[(&str, &str, u64)]) -> Value {
    json!({
        "SchemaVersion": 2,
        "Tool": {"Name": "leanwake", "Version": "0.2.0"},
        "Toolchain": "Lean (version 4.35.0, Release)",
        "Conditions": {"Async": false, "Detail": "none"},
        "Files": entries.iter().enumerate().map(|(index, (path, key, heartbeats))| {
            let line = (index as u64) * 2 + 1;
            json!({
                "Path": path, "Module": "Fixture", "SourceSha256": "unused",
                "HasErrors": false, "ImportElapsedNs": 0,
                "Commands": [{"Key": key, "Kind": "declaration", "Names": [key],
                    "Range": {"Start": {"Line": line, "Column": 0}, "End": {"Line": line + 1, "Column": 0}},
                    "Heartbeats": heartbeats, "ElapsedNs": 0, "HasErrors": false}]
            })
        }).collect::<Vec<_>>()
    })
}

#[test]
fn command_and_file_filters_apply_before_limit_and_use_inclusive_costs() {
    let mut profile = synthetic_profile(&[
        ("Fast.lean", "matchKey", 20),
        ("Excluded.lean", "fastest", 80),
        ("Quiet.lean", "quiet", 1),
        ("Small.lean", "small", 100),
        ("Boundary.lean", "boundary", 20),
    ]);
    let files = profile["Files"].as_array_mut().unwrap();
    files[0]["Commands"][0]["ElapsedNs"] = json!(2_000_000);
    files[1]["Commands"][0]["ElapsedNs"] = json!(8_000_000);
    files[1]["Module"] = json!("Fixture.Nested");
    files[2]["Commands"][0]["ElapsedNs"] = json!(3_000_000);
    files[3]["Commands"][0]["ElapsedNs"] = json!(1_999_999);
    files[3]["ImportElapsedNs"] = json!(10_000_000);
    files[4]["Commands"][0]["ElapsedNs"] = json!(2_000_000);
    let mut extra = files[4]["Commands"][0].clone();
    extra["Key"] = json!("extra");
    extra["Range"]["Start"]["Line"] = json!(99);
    extra["Range"]["End"]["Line"] = json!(100);
    extra["Heartbeats"] = json!(1);
    extra["ElapsedNs"] = json!(100_000);
    files[4]["Commands"].as_array_mut().unwrap().push(extra);

    let profile = profile.to_string();
    let list = |command, options: &[&str]| {
        let mut args = vec!["profile", command, "--profile", &profile];
        args.extend(options);
        cli(&args)
    };
    let filters = [
        "--module",
        "Fixture",
        "--min-ms",
        "2",
        "--min-heartbeats",
        "20",
    ];
    let mut limited = filters.to_vec();
    limited.extend(["--limit", "1"]);
    let output = list("list-commands", &limited);
    assert_code(&output, 0);
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    let rows = result["Commands"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["Key"], "boundary");
    assert_eq!(rows[0]["ElapsedNs"], 2_000_000);
    assert_eq!(rows[0]["Heartbeats"], 20);
    assert_eq!(rows[0]["Module"], "Fixture");

    let output = list("list-files", &filters);
    assert_code(&output, 0);
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    let rows = result["Files"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["Path"], "Fast.lean");
    assert_eq!(rows[1]["Path"], "Boundary.lean");
    assert_eq!(rows[1]["Commands"], 2);
    assert_eq!(rows[1]["ElapsedNs"], 2_100_000);
    assert_eq!(rows[1]["Heartbeats"], 21);

    for format in ["text", "table"] {
        let mut options = limited.clone();
        options.extend(["--output", format]);
        let output = list("list-commands", &options);
        assert_code(&output, 0);
        let text = String::from_utf8(output.stdout).unwrap();
        assert_eq!(
            text,
            if format == "table" {
                "ElapsedNs  Heartbeats  Path           Key       HasErrors\n  2000000          20  Boundary.lean  boundary  false\n"
            } else {
                "2000000\t20\tBoundary.lean\tboundary\tfalse\n"
            }
        );
    }
    let output = list("list-files", &["--min-ms", "18446744073709551615"]);
    assert_code(&output, 0);
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["Files"], json!([]));
    assert_code(&list("list-commands", &["--min-heartbeats", "-1"]), 252);
}

#[test]
fn step_duration_filter_preserves_depth_and_order() {
    let mut profile = synthetic_profile(&[("Trace.lean", "trace", 0)]);
    profile["Conditions"]["Detail"] = json!("steps");
    profile["Files"][0]["Commands"][0]["Steps"] = json!([
        {"Class":"root","ElapsedNs":5_000_000,"Range":null,"Children":[
            {"Class":"a","ElapsedNs":2_000_000,"Range":null,"Children":[]},
            {"Class":"b","ElapsedNs":2_000_000,"Range":null,"Children":[]},
            {"Class":"short","ElapsedNs":999_999,"Range":null,"Children":[]}
        ]}
    ]);
    let output = cli(&[
        "profile",
        "list-steps",
        "--profile",
        &profile.to_string(),
        "--path",
        "Trace.lean",
        "--key",
        "trace",
        "--min-ms",
        "2",
        "--limit",
        "3",
    ]);
    assert_code(&output, 0);
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    let rows = result["Steps"].as_array().unwrap();
    let actual: Vec<_> = rows
        .iter()
        .map(|row| (&row["Class"], &row["Depth"]))
        .collect();
    assert_eq!(
        actual,
        [
            (&json!("root"), &json!(0)),
            (&json!("a"), &json!(1)),
            (&json!("b"), &json!(1))
        ]
    );
}

#[test]
fn large_comparisons_match_by_file_and_key_without_losing_entries() {
    let mut base = synthetic_profile(&[]);
    base["Files"] = Value::Array(
        (0..200)
            .map(|file| {
                let path = format!("File{file:03}.lean");
                let mut profile = synthetic_profile(&[(&path, "command000", 100_000)]);
                let mut file = profile["Files"].as_array_mut().unwrap().remove(0);
                let template = file["Commands"][0].clone();
                file["Commands"] = Value::Array(
                    (0..500)
                        .map(|command| {
                            let line = (command as u64) * 2 + 1;
                            let mut entry = template.clone();
                            entry["Key"] = json!(format!("command{command:03}"));
                            entry["Range"]["Start"]["Line"] = json!(line);
                            entry["Range"]["End"]["Line"] = json!(line + 1);
                            entry
                        })
                        .collect(),
                );
                file
            })
            .collect(),
    );
    let mut head = base.clone();
    head["Files"].as_array_mut().unwrap().reverse();
    for file in head["Files"].as_array_mut().unwrap() {
        file["Commands"].as_array_mut().unwrap().reverse();
    }
    head["Files"][0]["Commands"][0]["Heartbeats"] = json!(120_000);
    head["Files"][1]["Commands"][0]["Heartbeats"] = json!(80_000);
    head["Files"][2]["Commands"][0]["Key"] = json!("renamed");
    let result = comparison(&base, &head, &[], 253);
    assert_eq!(
        result["Summary"],
        json!({
            "Regressed": 1, "Improved": 1, "Unchanged": 99_997,
            "Added": 1, "Removed": 1, "AddedOverThreshold": 0,
            "BaseHeartbeats": 10_000_000_000u64,
            "HeadHeartbeats": 10_000_000_000u64,
        })
    );
    let rows = result["Commands"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0]["Path"], "File199.lean");
    assert_eq!(rows[0]["Key"], "command499");
    assert_eq!(rows[0]["Status"], "regressed");
    assert_eq!(rows[1]["Path"], "File198.lean");
    assert_eq!(rows[1]["Status"], "improved");
    assert_eq!(rows[2]["Path"], "File197.lean");
    assert_eq!(rows[2]["Key"], "renamed");
    assert_eq!(rows[3]["Path"], "File197.lean");
    assert_eq!(rows[3]["Key"], "command499");
}

#[test]
fn comparisons_classify_every_identity_and_sort_regressions() {
    let base = synthetic_profile(&[
        ("A.lean", "same", 100_000),
        ("B.lean", "same", 200_000),
        ("A.lean", "fast", 300_000),
        ("A.lean", "stable", 10),
        ("A.lean", "gone", 20),
    ]);
    let mut head = synthetic_profile(&[
        ("A.lean", "stable", 10),
        ("A.lean", "new", 30),
        ("A.lean", "fast", 100_000),
        ("B.lean", "same", 220_000),
        ("A.lean", "same", 105_000),
    ]);
    head["Files"][3]["Commands"][0]["Range"]["Start"]["Line"] = json!(25);
    let result = comparison(&base, &head, &[], 253);
    assert_eq!(
        result["Summary"],
        json!({
            "Regressed": 2, "Improved": 1, "Unchanged": 1, "Added": 1, "Removed": 1,
            "AddedOverThreshold": 0, "BaseHeartbeats": 600030, "HeadHeartbeats": 425040,
        })
    );
    assert_eq!(
        result["Thresholds"],
        json!({
            "AbsoluteThresholdHeartbeats": 1000, "RelativeThresholdPercent": 1,
            "AddedThresholdHeartbeats": null,
        })
    );
    let rows = result["Commands"].as_array().unwrap();
    assert_eq!(rows.len(), 5);
    assert_eq!(rows[0]["Path"], "B.lean");
    assert_eq!(rows[0]["DeltaHeartbeats"], 20000);
    assert_eq!(rows[0]["Range"]["Start"]["Line"], 25);
    assert_eq!(rows[1]["Path"], "A.lean");
    assert_eq!(rows[1]["DeltaHeartbeats"], 5000);
    assert_eq!(rows[2]["Status"], "improved");
    assert_eq!(rows[2]["DeltaHeartbeats"], -200000);
    assert_eq!(rows[3]["Status"], "added");
    assert_eq!(rows[3]["BaseHeartbeats"], Value::Null);
    assert_eq!(rows[3]["DeltaHeartbeats"], 30);
    assert_eq!(rows[4]["Status"], "removed");
    assert_eq!(rows[4]["HeadHeartbeats"], Value::Null);
    assert_eq!(rows[4]["DeltaHeartbeats"], -20);
    let reverse = comparison(&head, &base, &[], 253);
    assert_eq!(reverse["Summary"]["Regressed"], 1);
    assert_eq!(reverse["Summary"]["Improved"], 2);
    for format in ["text", "table"] {
        let output = compare(&base, &head, &["--output", format]);
        assert_code(&output, 253);
        let text = String::from_utf8(output.stdout).unwrap();
        let first = text.lines().find(|line| line.starts_with("regressed"));
        if format == "table" {
            assert!(text.starts_with("Regressed: 2"), "{text}");
            assert!(text.contains("\nStatus     BaseHeartbeats  HeadHeartbeats"));
            assert!(!text.contains('\t'));
            assert!(first.unwrap().ends_with("B.lean  same"), "{text}");
        } else {
            assert_eq!(text.lines().count(), 5, "{text}");
            assert_eq!(
                text.lines().next(),
                Some("regressed\t200000\t220000\t20000\tB.lean\tsame")
            );
        }
    }
}

#[test]
fn threshold_boundaries_are_strict_and_use_exact_natural_arithmetic() {
    for (base, head, absolute, relative, expected) in [
        (100_000, 101_000, 1000, 1, "unchanged"),
        (100_000, 101_001, 1000, 1, "regressed"),
        (100_000, 101_001, 1001, 1, "unchanged"),
        (100_000, 101_001, 0, 2, "unchanged"),
        (101, 102, 0, 1, "unchanged"),
        (101, 103, 0, 1, "regressed"),
        (103, 101, 0, 1, "improved"),
        (0, 0, 0, 0, "unchanged"),
        (0, 1, 0, u64::MAX, "regressed"),
        (1, 0, 0, u64::MAX, "improved"),
        (0, u64::MAX, 0, 1, "regressed"),
        (u64::MAX, 0, 0, 1, "improved"),
        (u64::MAX / 2, u64::MAX, 0, u64::MAX, "unchanged"),
        (u64::MAX / 2, u64::MAX, 0, 99, "regressed"),
    ] {
        let b = synthetic_profile(&[("A.lean", "x", base)]);
        let h = synthetic_profile(&[("A.lean", "x", head)]);
        let result = comparison(
            &b,
            &h,
            &[
                "--absolute-threshold-heartbeats",
                &absolute.to_string(),
                "--relative-threshold-percent",
                &relative.to_string(),
            ],
            if expected == "regressed" { 253 } else { 0 },
        );
        if expected == "unchanged" {
            assert_eq!(result["Commands"], json!([]));
            assert_eq!(result["Summary"]["Unchanged"], 1);
        } else {
            assert_eq!(result["Commands"][0]["Status"], expected);
            assert_eq!(
                result["Commands"][0]["DeltaHeartbeats"].to_string(),
                (i128::from(head) - i128::from(base)).to_string()
            );
        }
    }
    let base = synthetic_profile(&[("A", "x", u64::MAX), ("B", "x", u64::MAX)]);
    let result = comparison(&base, &base, &[], 0);
    assert_eq!(
        result["Summary"]["BaseHeartbeats"].to_string(),
        "36893488147419103230"
    );
    assert_eq!(
        result["Summary"]["HeadHeartbeats"],
        result["Summary"]["BaseHeartbeats"]
    );
}

#[test]
fn invalid_comparison_inputs_are_rejected_before_results() {
    let valid = synthetic_profile(&[("A.lean", "x", 1)]);
    let result = comparison(&valid, &valid, &[], 0);
    assert_eq!(result["Summary"]["Unchanged"], 1);
    for (field, value) in [
        ("Toolchain", json!("different toolchain")),
        ("Conditions", json!({"Async": true, "Detail": "none"})),
        ("Conditions", json!({"Async": false, "Detail": "steps"})),
    ] {
        let mut invalid = valid.clone();
        invalid[field] = value.clone();
        for (base, head) in [(&valid, &invalid), (&invalid, &valid)] {
            let output = compare(base, head, &[]);
            assert_code(&output, 254);
            assert!(output.stdout.is_empty());
            let error = String::from_utf8(output.stderr).unwrap();
            assert!(error.contains(field), "{error}");
            assert!(error.contains(&format!("base={}", base[field])), "{error}");
            assert!(error.contains(&format!("head={}", head[field])), "{error}");
        }
    }
    let mut variants = Vec::new();
    let mut file_error = valid.clone();
    file_error["Files"][0]["HasErrors"] = json!(true);
    variants.push((file_error, "HasErrors"));
    let mut command_error = valid.clone();
    command_error["Files"][0]["Commands"][0]["HasErrors"] = json!(true);
    variants.push((command_error, "HasErrors"));
    let mut duplicate = valid.clone();
    let command = duplicate["Files"][0]["Commands"][0].clone();
    duplicate["Files"][0]["Commands"]
        .as_array_mut()
        .unwrap()
        .push(command);
    variants.push((duplicate, "duplicate"));
    let duplicate_files = synthetic_profile(&[("A.lean", "x", 1), ("A.lean", "x", 2)]);
    variants.push((duplicate_files, "duplicate"));
    for (invalid, expected) in variants {
        for (base, head, side) in [(&valid, &invalid, "head"), (&invalid, &valid, "base")] {
            let output = compare(base, head, &[]);
            assert_code(&output, 254);
            assert!(output.stdout.is_empty());
            let error = String::from_utf8(output.stderr).unwrap();
            assert!(
                error.contains(expected) && error.contains("A.lean") && error.contains(side),
                "{error}"
            );
            if expected == "duplicate" {
                assert!(error.contains("Key \"x\""), "{error}");
            }
        }
    }
    for parameter in [
        "--absolute-threshold-heartbeats",
        "--relative-threshold-percent",
    ] {
        for value in ["-1", "1.5", "not-a-number", "18446744073709551616"] {
            assert_code(&compare(&valid, &valid, &[parameter, value]), 252);
        }
    }
    let mut unsupported = valid.clone();
    unsupported["SchemaVersion"] = json!(1);
    for (base, head) in [(&valid, &unsupported), (&unsupported, &valid)] {
        let output = compare(base, head, &[]);
        assert_code(&output, 254);
        assert!(output.stdout.is_empty());
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(error.contains("SchemaVersion=1"), "{error}");
        assert!(error.contains("record the profile again"), "{error}");
    }
    assert_code(
        &cli(&["profile", "compare-profiles", "--base-profile", "{}"]),
        252,
    );
    assert_code(&cli(&["profile", "compare-profiles", "help"]), 0);
}

#[test]
fn empty_added_removed_and_renamed_commands_do_not_fail() {
    let empty = synthetic_profile(&[]);
    let base = synthetic_profile(&[("A.lean", "old", 2000)]);
    let head = synthetic_profile(&[("A.lean", "new", 2000)]);
    assert_eq!(
        comparison(&empty, &empty, &[], 0)["Summary"],
        json!({
            "Regressed": 0, "Improved": 0, "Unchanged": 0, "Added": 0, "Removed": 0,
            "AddedOverThreshold": 0, "BaseHeartbeats": 0, "HeadHeartbeats": 0,
        })
    );
    assert_eq!(comparison(&empty, &head, &[], 0)["Summary"]["Added"], 1);
    assert_eq!(comparison(&base, &empty, &[], 0)["Summary"]["Removed"], 1);
    let result = comparison(&base, &head, &[], 0);
    assert_eq!(result["Summary"]["Added"], 1);
    assert_eq!(result["Summary"]["Removed"], 1);
    let moved = synthetic_profile(&[("B.lean", "old", 2000)]);
    let result = comparison(&base, &moved, &[], 0);
    assert_eq!(result["Summary"]["Added"], 1);
    assert_eq!(result["Summary"]["Removed"], 1);
}

#[test]
fn added_threshold_fails_only_for_costly_added_commands() {
    let base = synthetic_profile(&[("A.lean", "old", 2000)]);
    let head = synthetic_profile(&[
        ("A.lean", "old", 2000),
        ("A.lean", "small", 500),
        ("A.lean", "large", 501),
    ]);
    let default = comparison(&base, &head, &[], 0);
    assert_eq!(
        default["Thresholds"]["AddedThresholdHeartbeats"],
        Value::Null
    );
    assert_eq!(default["Summary"]["AddedOverThreshold"], 0);
    for (limit, over) in [("0", 2), ("499", 2), ("500", 1), ("501", 0)] {
        let result = comparison(
            &base,
            &head,
            &["--added-threshold-heartbeats", limit],
            if over > 0 { 253 } else { 0 },
        );
        assert_eq!(result["Summary"]["AddedOverThreshold"], over);
        assert_eq!(result["Summary"]["Regressed"], 0);
    }
    assert_code(
        &compare(&base, &head, &["--added-threshold-heartbeats", "-1"]),
        252,
    );
    let table = compare(
        &base,
        &head,
        &["--added-threshold-heartbeats", "500", "--output", "table"],
    );
    assert_code(&table, 253);
    assert!(String::from_utf8_lossy(&table.stdout).contains("Added over 500 heartbeats: 1"));
}

#[test]
fn differing_tool_versions_warn_without_rejecting_the_comparison() {
    let base = synthetic_profile(&[("A.lean", "x", 1)]);
    let same = compare(&base, &base, &[]);
    assert_code(&same, 0);
    assert!(same.stderr.is_empty());
    let mut head = base.clone();
    head["Tool"]["Version"] = json!("0.0.1");
    let output = compare(&base, &head, &[]);
    assert_code(&output, 0);
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("Tool.Version differs: base=0.2.0, head=0.0.1")
    );
}

#[test]
fn file_timeouts_stop_one_file_and_keep_the_others() {
    let root = fixture("hotspots");
    std::fs::write(
        root.join("Hot/Quick.lean"),
        "import Lean\nrun_cmd (IO.sleep 3600000 : IO Unit)\n",
    )
    .unwrap();
    std::fs::write(
        root.join("Hot/Slow.lean"),
        "theorem unaffected : True := True.intro\n",
    )
    .unwrap();
    let output = cli(&[
        "profile",
        "record-profile",
        "--project-dir",
        root.to_str().unwrap(),
        "--paths",
        "Hot/Quick.lean",
        "Hot/Slow.lean",
        "--file-timeout-seconds",
        "20",
    ]);
    assert_code(&output, 254);
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("stopped Hot/Quick.lean after --file-timeout-seconds 20")
    );
    let profile: Value = serde_json::from_slice(&output.stdout).unwrap();
    let files = profile["Files"].as_array().unwrap();
    assert_eq!(files[0]["HasErrors"], true);
    assert_eq!(files[0]["Commands"], json!([]));
    assert_eq!(files[1]["HasErrors"], false);
    assert_eq!(files[1]["Commands"][0]["Key"], "unaffected");
}

#[test]
fn recording_resolves_an_unset_sysroot_and_warns_about_unsaved_profiles() {
    let root = fixture("hotspots");
    let record = |format: &str| {
        Command::new(env!("CARGO_BIN_EXE_leanwake"))
            .args([
                "profile",
                "record-profile",
                "--project-dir",
                root.to_str().unwrap(),
                "--paths",
                "Hot/Quick.lean",
                "--output",
                format,
            ])
            .env_remove("LEAN_SYSROOT")
            .output()
            .unwrap()
    };
    let json = record("json");
    assert_code(&json, 0);
    assert!(!String::from_utf8_lossy(&json.stderr).contains("not saved"));
    let table = record("table");
    assert_code(&table, 0);
    assert!(String::from_utf8_lossy(&table.stderr).contains("the profile is not saved"));
    assert!(String::from_utf8_lossy(&table.stdout).starts_with("Path "));
}

#[test]
fn recorded_changes_isolate_the_heavier_theorem_and_track_declarations() {
    let (root, base) = good();
    let path = root.join("Sample/Options.lean");
    let original = std::fs::read_to_string(&path).unwrap();
    std::fs::write(
        &path,
        original.replace("range 500).length = 500", "range 1500).length = 1500"),
    )
    .unwrap();
    let head = record(&root, 0);
    let result = comparison(&base, &head, &[], 253);
    assert_eq!(result["Summary"]["Regressed"], 1);
    assert_eq!(result["Summary"]["Improved"], 0);
    assert_eq!(result["Commands"].as_array().unwrap().len(), 1);
    assert_eq!(result["Commands"][0]["Key"], "Sample.heavy");
    assert_eq!(result["Commands"][0]["Path"], "Sample/Options.lean");
    assert_eq!(result["Commands"][0]["Status"], "regressed");
    let relaxed = comparison(
        &base,
        &head,
        &["--absolute-threshold-heartbeats", "18446744073709551615"],
        0,
    );
    assert_eq!(relaxed["Summary"]["Regressed"], 0);
    let relaxed = comparison(
        &base,
        &head,
        &["--relative-threshold-percent", "18446744073709551615"],
        0,
    );
    assert_eq!(relaxed["Summary"]["Regressed"], 0);
    std::fs::write(path, original).unwrap();
    let path = root.join("Sample/Basic.lean");
    let original = std::fs::read_to_string(&path).unwrap();
    std::fs::write(
        &path,
        original
            .replace("theorem answer_eq", "theorem renamed_answer_eq")
            .replace("def café : Nat := hidden", "def fresh : Nat := hidden"),
    )
    .unwrap();
    let head = record(&root, 0);
    let result = comparison(&base, &head, &[], 0);
    assert_eq!(result["Summary"]["Added"], 2);
    assert_eq!(result["Summary"]["Removed"], 2);
    for (key, status) in [
        ("Sample.answer_eq", "removed"),
        ("Sample.renamed_answer_eq", "added"),
        ("Sample.café", "removed"),
        ("Sample.fresh", "added"),
    ] {
        assert!(
            result["Commands"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["Key"] == key && row["Status"] == status)
        );
    }
    let base_path = root.join("base.json");
    let head_path = root.join("head.json");
    std::fs::write(&base_path, base.to_string()).unwrap();
    std::fs::write(&head_path, head.to_string()).unwrap();
    let threshold_path = root.join("threshold.txt");
    std::fs::write(&threshold_path, "1000\n").unwrap();
    let output = cli(&[
        "profile",
        "compare-profiles",
        "--base-profile",
        &format!("file://{}", base_path.display()),
        "--head-profile",
        &format!("file://{}", head_path.display()),
        "--absolute-threshold-heartbeats",
        &format!("file://{}", threshold_path.display()),
    ]);
    assert_code(&output, 0);
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        result
    );
}

fn flatten_steps(nodes: &[Value]) -> Vec<&Value> {
    nodes
        .iter()
        .flat_map(|node| {
            std::iter::once(node).chain(flatten_steps(node["Children"].as_array().unwrap()))
        })
        .collect()
}

fn shape(nodes: &[Value]) -> Vec<Value> {
    nodes
        .iter()
        .map(|node| {
            json!([
                node["Class"],
                node["Kind"],
                node["Range"],
                shape(node["Children"].as_array().unwrap())
            ])
        })
        .collect()
}

fn record_steps(root: &Path, threshold: &str) -> Value {
    let output = cli(&[
        "profile",
        "record-profile",
        "--project-dir",
        root.to_str().unwrap(),
        "--detail",
        "steps",
        "--step-threshold-ns",
        threshold,
    ]);
    assert_code(&output, 0);
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn steps_preserve_tactic_locations_kinds_and_repeatable_heartbeats() {
    let (root, first) = steps_fixture();
    let second = record_steps(&root, "0");
    pascal_case(&first);
    assert_eq!(
        first["Conditions"],
        json!({"Async": false, "Detail": "steps"})
    );
    let signature = |profile: &Value| {
        commands(profile)
            .iter()
            .map(|row| (row["Key"].clone(), shape(row["Steps"].as_array().unwrap())))
            .collect::<Vec<_>>()
    };
    if cfg!(target_os = "macos") {
        let tactic_summary = |profile: &Value| {
            commands(profile)
                .iter()
                .map(|row| {
                    let tactics: Vec<_> = flatten_steps(row["Steps"].as_array().unwrap())
                        .into_iter()
                        .filter(|node| node["Class"] == "Leanwake.tactic")
                        .map(|node| (node["Kind"].clone(), node["Range"].clone()))
                        .collect();
                    (row["Key"].clone(), tactics)
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(tactic_summary(&first), tactic_summary(&second));
    } else {
        assert_eq!(signature(&first), signature(&second));
    }
    let assert_repeatable_heartbeats = |a: &Value, b: &Value| {
        let ha = a["Heartbeats"].as_u64().unwrap();
        let hb = b["Heartbeats"].as_u64().unwrap();
        if cfg!(target_os = "macos") {
            assert!(
                ha.abs_diff(hb) <= ha.max(hb) / 100,
                "heartbeats drifted too far on macOS: {ha} vs {hb}"
            );
        } else {
            assert_eq!(ha, hb);
        }
    };
    for (a, b) in commands(&first).iter().zip(commands(&second).iter()) {
        assert_repeatable_heartbeats(a, b);
    }
    let rows = commands(&first);
    let repeated = rows.iter().find(|row| row["Key"] == "repeated").unwrap();
    let nodes = flatten_steps(repeated["Steps"].as_array().unwrap());
    let simp: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node["Class"] == "Leanwake.tactic" && node["Kind"] == "Lean.Parser.Tactic.simp"
        })
        .collect();
    assert_eq!(simp.len(), 2);
    for (node, line) in simp.iter().zip([5, 6]) {
        assert_eq!(
            node["Range"],
            json!({
                "Start": {"Line": line, "Column": 4},
                "End": {"Line": line, "Column": 28},
            })
        );
        assert!(node["ElapsedNs"].as_u64().unwrap() > 0);
    }
    assert!(nodes.iter().any(|node| node["Range"].is_null()));
    assert!(
        nodes
            .iter()
            .any(|node| node["Class"] == "Meta.synthInstance")
    );
    for key in [
        "configured",
        "afterOption",
        "locallyDefined",
        "simplifyMany",
    ] {
        let row = rows.iter().find(|row| row["Key"] == key).unwrap();
        let nodes = flatten_steps(row["Steps"].as_array().unwrap());
        assert!(
            nodes.iter().any(|node| {
                node["Class"] == "Leanwake.tactic"
                    && !node["Range"].is_null()
                    && node["ElapsedNs"].as_u64().unwrap() > 0
            }),
            "missing tactic trace for {key}"
        );
        if key == "locallyDefined" {
            assert!(nodes.iter().any(|node| {
                node["Kind"]
                    .as_str()
                    .is_some_and(|kind| kind.contains("LocalClose"))
            }));
        }
    }
    let conditional = rows
        .iter()
        .find(|row| row["Key"] == "simplifyConditional")
        .unwrap();
    assert!(
        flatten_steps(conditional["Steps"].as_array().unwrap())
            .iter()
            .any(|node| {
                node["Class"] == "Meta.Tactic.simp.discharge"
                    && node["ElapsedNs"].as_u64().unwrap() > 0
            })
    );
    let comparison = comparison(&first, &second, &[], 0);
    assert_eq!(comparison["Summary"]["Regressed"], 0);
    assert_eq!(comparison["Summary"]["Improved"], 0);
    let filtered = record_steps(&root, "100000");
    for (full, filtered) in commands(&first).iter().zip(commands(&filtered)) {
        assert_eq!(full["Key"], filtered["Key"]);
        assert_repeatable_heartbeats(full, filtered);
        for node in flatten_steps(filtered["Steps"].as_array().unwrap()) {
            assert!(
                node["Class"] == "Leanwake.tactic"
                    || node["ElapsedNs"].as_u64().unwrap() >= 100_000
            );
        }
    }
    let empty = record_steps(&root, "18446744073709551615");
    for row in commands(&empty) {
        assert!(
            flatten_steps(row["Steps"].as_array().unwrap())
                .iter()
                .all(|node| node["Class"] == "Leanwake.tactic")
        );
    }
}

#[test]
fn step_listings_select_one_command_sort_limit_and_validate_input() {
    let (root, profile) = steps_fixture();
    let path = root.join("profile.json");
    std::fs::write(&path, profile.to_string()).unwrap();
    let uri = format!("file://{}", path.display());
    let list = |profile: &str, path: &str, key: &str, format: &str| {
        cli(&[
            "profile",
            "list-steps",
            "--profile",
            profile,
            "--path",
            path,
            "--key",
            key,
            "--limit",
            "3",
            "--output",
            format,
        ])
    };
    let result = list(&uri, "Steps.lean", "repeated", "json");
    assert_code(&result, 0);
    let value: Value = serde_json::from_slice(&result.stdout).unwrap();
    pascal_case(&value);
    assert_eq!(value["Key"], "repeated");
    let steps = value["Steps"].as_array().unwrap();
    assert_eq!(steps.len(), 3);
    assert!(
        steps
            .windows(2)
            .all(|pair| pair[0]["ElapsedNs"].as_u64() >= pair[1]["ElapsedNs"].as_u64())
    );
    assert!(steps.iter().any(|step| step["Depth"].as_u64().unwrap() > 0));
    for format in ["text", "table"] {
        let result = list(&uri, "Steps.lean", "repeated", format);
        assert_code(&result, 0);
        assert!(String::from_utf8(result.stdout).unwrap().contains("Elab."));
    }
    assert_code(&list(&uri, "missing.lean", "repeated", "json"), 254);
    assert_code(&list(&uri, "Steps.lean", "missing", "json"), 254);
    let none = synthetic_profile(&[("Steps.lean", "repeated", 1)]);
    assert_code(
        &list(&none.to_string(), "Steps.lean", "repeated", "json"),
        254,
    );
    let mut invalid = profile.clone();
    invalid["Files"][0]["Commands"][0]
        .as_object_mut()
        .unwrap()
        .remove("Steps");
    std::fs::write(&path, invalid.to_string()).unwrap();
    assert_code(&list(&uri, "Steps.lean", "repeated", "json"), 254);
    assert_code(&compare(&invalid, &invalid, &[]), 254);
    let mut heavier = profile.clone();
    let row = heavier["Files"][0]["Commands"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|row| row["Key"] == "repeated")
        .unwrap();
    row["Heartbeats"] = json!(row["Heartbeats"].as_u64().unwrap() * 3);
    row["Steps"] = json!([]);
    let result = comparison(&profile, &heavier, &[], 253);
    assert_eq!(result["Summary"]["Regressed"], 1);
    assert_eq!(result["Commands"][0]["Key"], "repeated");
}

#[test]
fn deep_steps_can_be_read_listed_compared_and_serialized() {
    let mut profile = synthetic_profile(&[("Deep.lean", "deep", 10000)]);
    profile["Conditions"]["Detail"] = json!("steps");
    profile["Files"][0]["Commands"][0]["Steps"] = json!("TREE");
    let mut tree =
        String::from("{\"Class\":\"leaf\",\"ElapsedNs\":9999,\"Range\":null,\"Children\":[]}");
    for _ in 0..200 {
        tree = format!(
            "{{\"Class\":\"parent\",\"ElapsedNs\":1,\"Range\":null,\"Children\":[{tree}]}}"
        );
    }
    let root = fixture("steps");
    let path = root.join("deep.json");
    std::fs::write(
        &path,
        profile
            .to_string()
            .replace("\"TREE\"", &format!("[{tree}]")),
    )
    .unwrap();
    let uri = format!("file://{}", path.display());
    let listed = cli(&[
        "profile",
        "list-steps",
        "--profile",
        &uri,
        "--path",
        "Deep.lean",
        "--key",
        "deep",
        "--limit",
        "1",
    ]);
    assert_code(&listed, 0);
    let listed: Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert_eq!(listed["Steps"][0]["Depth"], 200);
    assert_eq!(listed["Steps"][0]["Class"], "leaf");
    let compared = cli(&[
        "profile",
        "compare-profiles",
        "--base-profile",
        &uri,
        "--head-profile",
        &uri,
    ]);
    assert_code(&compared, 0);
    assert_eq!(
        serde_json::from_slice::<Value>(&compared.stdout).unwrap()["Summary"]["Unchanged"],
        1
    );
    let commands = cli(&["profile", "list-commands", "--profile", &uri]);
    assert_code(&commands, 0);
    assert!(
        String::from_utf8(commands.stdout)
            .unwrap()
            .contains("\"Class\": \"leaf\"")
    );
    let mut input = std::fs::read_to_string(&path).unwrap();
    input.push_str(" {}");
    std::fs::write(&path, input).unwrap();
    assert_code(&cli(&["profile", "list-files", "--profile", &uri]), 252);
}

#[test]
fn nested_command_elaborators_preserve_synchronous_proof_costs() {
    let root = fixture("async");
    assert_code(&lake_build(&root), 0);
    let path = root.join("Probe.lean");
    let source = std::fs::read_to_string(&path).unwrap();
    for detail in ["none", "steps"] {
        std::fs::write(&path, &source).unwrap();
        let measure = || {
            let output = cli(&[
                "profile",
                "record-profile",
                "--project-dir",
                root.to_str().unwrap(),
                "--detail",
                detail,
            ]);
            assert_code(&output, 0);
            serde_json::from_slice::<Value>(&output.stdout).unwrap()
        };
        let base = measure();
        std::fs::write(&path, source.replace("500", "1500")).unwrap();
        let head = measure();
        let result = comparison(&base, &head, &[], 253);
        assert_eq!(result["Summary"]["Regressed"], 1);
        assert_eq!(result["Commands"][0]["Key"], "escaped");
        assert!(result["Commands"][0]["BaseHeartbeats"].as_u64().unwrap() > 100_000);
        assert_eq!(base["Conditions"]["Async"], false);
    }
}

#[test]
fn lazy_realization_kernel_replay_finishes_before_measurement_stops() {
    let root = fixture("async");
    std::fs::write(
        root.join("Probe.lean"),
        r#"import Lean
set_option maxRecDepth 100000
set_option maxHeartbeats 0
def seed : Nat := 0
run_meta do
  let opts ← Lean.getOptions
  Lean.setEnv (← (← Lean.getEnv).enableRealizationsForConst opts ``seed)
  Lean.Meta.realizeConst ``seed `lazyEquation do
    let zero := Lean.mkNatLit 0
    let id := Lean.mkLambda `n .default (Lean.mkConst ``Nat) (.bvar 0)
    let value := (List.range 4000).foldl (fun value _ => Lean.mkApp id value) zero
    Lean.addDecl <| .thmDecl {
      name := `lazyEquation
      levelParams := []
      type := Lean.mkApp3 (Lean.mkConst ``Eq [1]) (Lean.mkConst ``Nat) value zero
      value := Lean.mkApp2 (Lean.mkConst ``Eq.refl [1]) (Lean.mkConst ``Nat) zero
    }
    Lean.logWarning "realized lazyEquation"
def afterRealization : Nat := 1
"#,
    )
    .unwrap();
    let source = std::fs::read_to_string(root.join("Probe.lean")).unwrap();
    for detail in ["none", "steps"] {
        std::fs::write(root.join("Probe.lean"), &source).unwrap();
        let measure = || {
            cli(&[
                "profile",
                "record-profile",
                "--project-dir",
                root.to_str().unwrap(),
                "--detail",
                detail,
            ])
        };
        let output = measure();
        assert_code(&output, 0);
        let profile: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(
            profile["Files"]
                .as_array()
                .unwrap()
                .iter()
                .all(|file| file["HasErrors"] == false)
        );
        let rows = commands(&profile);
        let realization = rows
            .iter()
            .find(|row| row["Range"]["Start"]["Line"] == 5)
            .unwrap();
        assert_eq!(realization["HasErrors"], false);
        assert!(realization["ElapsedNs"].as_u64().unwrap() > 0);
        assert!(realization["Heartbeats"].as_u64().unwrap() > 0);
        assert!(rows.iter().any(|row| row["Key"] == "afterRealization"));
        if detail == "steps" {
            let nodes = flatten_steps(realization["Steps"].as_array().unwrap());
            assert!(
                nodes
                    .iter()
                    .any(|node| node["Class"] == "Meta.realizeConst")
            );
            assert!(nodes.iter().any(|node| node["Class"] == "Kernel"));
        }
        std::fs::write(
            root.join("Probe.lean"),
            source.replace("Lean.logWarning", "Lean.logError"),
        )
        .unwrap();
        let failed = measure();
        assert_code(&failed, 254);
        assert!(String::from_utf8_lossy(&failed.stderr).contains("realized lazyEquation"));
        let profile: Value = serde_json::from_slice(&failed.stdout).unwrap();
        assert_eq!(profile["Files"][0]["HasErrors"], true);
    }
}

#[test]
fn unfinished_elaboration_tasks_are_reported_as_errors() {
    let root = fixture("async");
    std::fs::write(root.join("lakefile.toml"), "name = \"pending\"\ndefaultTargets = [\"Probe\"]\n[[lean_lib]]\nname = \"Pending\"\n[[lean_lib]]\nname = \"Probe\"\n").unwrap();
    std::fs::write(
        root.join("Pending.lean"),
        r#"import Lean
initialize pendingSnapshot : IO.Ref (Option (IO.Promise Lean.Language.SnapshotTree)) ← IO.mkRef none
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("Probe.lean"),
        r#"import Pending
open Lean Elab Command
run_cmd do
  let promise ← IO.Promise.new
  pendingSnapshot.set (some promise)
  logSnapshotTask { stx? := none, cancelTk? := none, task := promise.result! }
"#,
    )
    .unwrap();
    for detail in ["none", "steps"] {
        let output = cli(&[
            "profile",
            "record-profile",
            "--project-dir",
            root.to_str().unwrap(),
            "--detail",
            detail,
        ]);
        assert_code(&output, 254);
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("unfinished elaboration task"),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let profile: Value = serde_json::from_slice(&output.stdout).unwrap();
        let file = profile["Files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|file| file["Path"] == "Probe.lean")
            .unwrap();
        assert_eq!(file["HasErrors"], true);
        assert_eq!(
            file["Commands"].as_array().unwrap().last().unwrap()["HasErrors"],
            true
        );
    }
}

#[test]
fn imported_options_are_reparsed_like_the_lean_frontend() {
    let root = fixture("options");
    let config = root.join("lakefile.toml");
    let original = std::fs::read_to_string(&config).unwrap();
    for text in [original.replace("weak.probe.", "probe."), original.clone()] {
        std::fs::write(&config, &text).unwrap();
        assert_code(&lake_build(&root), 0);
        let profile = record(&root, 0);
        let rows = commands(&profile);
        let theorem = rows.iter().find(|row| row["Key"] == "configured").unwrap();
        assert!(theorem["Heartbeats"].as_u64().unwrap() > 100_000);
    }
    for (from, to) in [
        ("probe.enabled=true", "probe.enabled=false"),
        ("probe.count=42", "probe.count=43"),
        ("probe.label=hello=world", "probe.label=other"),
    ] {
        std::fs::write(&config, original.replace(from, to)).unwrap();
        assert!(!lake_build(&root).status.success(), "mutation {from}");
        record(&root, 254);
    }
    std::fs::write(&config, original.replace("weak.unknown", "unknown")).unwrap();
    assert!(!lake_build(&root).status.success());
    let output = cli(&[
        "profile",
        "record-profile",
        "--project-dir",
        root.to_str().unwrap(),
    ]);
    assert_code(&output, 254);
    assert!(String::from_utf8_lossy(&output.stderr).contains("unknown configuration option"));
}

#[test]
fn module_linters_receive_the_parsed_commands_at_each_terminator() {
    for terminator in ["", "#exit\n"] {
        let root = fixture("async");
        std::fs::write(
            root.join("Probe.lean"),
            format!(
                r#"import Lean
open Lean Elab Command
run_cmd addModuleLinter {{ run := fun cmds => do
  unless cmds.isEmpty do logError "module contains commands" }}
def x : Nat := 1
{terminator}"#
            ),
        )
        .unwrap();
        assert!(!lake_build(&root).status.success());
        let output = cli(&[
            "profile",
            "record-profile",
            "--project-dir",
            root.to_str().unwrap(),
        ]);
        assert_code(&output, 254);
        assert!(String::from_utf8_lossy(&output.stderr).contains("module contains commands"));
        let profile: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(profile["Files"][0]["HasErrors"], true);
        let rows = commands(&profile);
        assert!(
            rows.iter()
                .any(|row| row["Key"] == "x" && row["HasErrors"] == false)
        );
        if !terminator.is_empty() {
            assert_eq!(rows.last().unwrap()["HasErrors"], true);
        }
    }
}

#[cfg(unix)]
#[test]
fn default_selection_excludes_symlink_files_and_ancestors() {
    for ancestor in [false, true] {
        let root = fixture("async");
        std::fs::write(root.join("Probe.lean"), "private def hidden : Nat := 1\n").unwrap();
        if ancestor {
            std::fs::create_dir(root.join("real")).unwrap();
            std::fs::rename(root.join("Probe.lean"), root.join("real/Probe.lean")).unwrap();
            std::os::unix::fs::symlink("real", root.join("linked")).unwrap();
            let config = root.join("lakefile.toml");
            let text = std::fs::read_to_string(&config)
                .unwrap()
                .replace("name = \"async\"", "name = \"async\"\nsrcDir = \"linked\"");
            std::fs::write(config, text).unwrap();
        } else {
            std::fs::rename(root.join("Probe.lean"), root.join("Real.lean")).unwrap();
            std::os::unix::fs::symlink("Real.lean", root.join("Probe.lean")).unwrap();
        }
        assert_code(&lake_build(&root), 0);
        let output = cli(&[
            "profile",
            "record-profile",
            "--project-dir",
            root.to_str().unwrap(),
        ]);
        assert_code(&output, 252);
        assert!(String::from_utf8_lossy(&output.stderr).contains("no Lean source files selected"));
    }
}

#[test]
fn help_accepts_global_options_without_changing_parameter_values() {
    for path in [
        vec![],
        vec!["profile"],
        vec!["profile", "list-hotspots"],
        vec!["profile", "record-profile"],
        vec!["profile", "compare-profiles"],
        vec!["profile", "list-files"],
        vec!["profile", "list-commands"],
        vec!["profile", "list-steps"],
    ] {
        for globals in [
            vec!["--debug"],
            vec!["--no-debug"],
            vec!["--output", "text"],
            vec!["--output=json"],
        ] {
            for position in 0..=path.len() + 1 {
                let mut args = path.clone();
                args.push("help");
                args.splice(position..position, globals.clone());
                let output = cli(&args);
                assert_code(&output, 0);
                assert!(String::from_utf8_lossy(&output.stdout).contains("Usage:"));
            }
        }
    }
    let profile = synthetic_profile(&[("help", "help", 1)]);
    let output = cli(&["profile", "list-files", "--profile", &profile.to_string()]);
    assert_code(&output, 0);
    assert!(String::from_utf8_lossy(&output.stdout).contains("help"));
    for parameter in ["--profile", "--profile=help"] {
        let mut args = vec!["profile", "list-files", parameter];
        if parameter == "--profile" {
            args.push("help");
        }
        let output = cli(&args);
        assert_code(&output, 252);
        assert!(!String::from_utf8_lossy(&output.stdout).contains("Usage:"));
    }
    let root = fixture("async");
    let output = cli(&[
        "profile",
        "record-profile",
        "--project-dir",
        root.to_str().unwrap(),
        "--paths",
        "help",
    ]);
    assert_code(&output, 252);
    assert!(String::from_utf8_lossy(&output.stderr).contains("help"));
    assert!(!String::from_utf8_lossy(&output.stdout).contains("Usage:"));
}

#[test]
fn single_file_comparisons_handle_twenty_thousand_commands() {
    let mut profile = synthetic_profile(&[("Large.lean", "template", 100)]);
    let template = profile["Files"][0]["Commands"][0].clone();
    profile["Files"][0]["Commands"] = Value::Array(
        (0..20_000)
            .map(|index| {
                let line = (index as u64) * 2 + 1;
                let mut command = template.clone();
                command["Key"] = json!(format!("command{index}"));
                command["Range"]["Start"]["Line"] = json!(line);
                command["Range"]["End"]["Line"] = json!(line + 1);
                command
            })
            .collect(),
    );
    let mut head = profile.clone();
    head["Files"][0]["Commands"]
        .as_array_mut()
        .unwrap()
        .reverse();
    let result = comparison(&profile, &head, &[], 0);
    assert_eq!(result["Summary"]["Unchanged"], 20_000);
    assert_eq!(result["Summary"]["BaseHeartbeats"], 2_000_000);
    assert_eq!(result["Summary"]["HeadHeartbeats"], 2_000_000);
    assert_eq!(result["Commands"], json!([]));
}

fn hotspots(args: &[&str], code: i32) -> Value {
    let mut all = vec!["profile", "list-hotspots"];
    all.extend_from_slice(args);
    let output = cli(&all);
    assert_code(&output, code);
    serde_json::from_slice(&output.stdout).unwrap()
}

fn assert_shares(listing: &Value) {
    let rows = listing["Hotspots"].as_array().unwrap();
    let total = listing["ElapsedNs"].as_u64().unwrap();
    let listed: u64 = rows
        .iter()
        .map(|row| row["ElapsedNs"].as_u64().unwrap())
        .sum();
    assert_eq!(listing["ListedElapsedNs"], listed);
    assert!(listed <= total);
    let shares: f64 = rows.iter().map(|row| row["Share"].as_f64().unwrap()).sum();
    assert!(shares <= 1.0 + 1e-9, "{shares}");
    assert!(listing["ListedShare"].as_f64().unwrap() <= 1.0);
    assert!(
        rows.windows(2)
            .all(|pair| pair[0]["ElapsedNs"].as_u64() >= pair[1]["ElapsedNs"].as_u64())
    );
    for row in rows {
        let Some(traced) = row.get("Traced") else {
            continue;
        };
        let inside = traced["Inside"].as_array().unwrap();
        let elapsed: u64 = inside
            .iter()
            .map(|entry| entry["ElapsedNs"].as_u64().unwrap())
            .sum();
        assert!(elapsed <= traced["ElapsedNs"].as_u64().unwrap(), "{row}");
        let shares: f64 = inside
            .iter()
            .map(|entry| entry["Share"].as_f64().unwrap())
            .sum();
        assert!(shares <= 1.0 + 1e-9, "{row}");
    }
}

#[test]
fn hotspots_query_lean_metadata_once_across_passes() {
    let (root, _) = hotspots_fixture();
    let bin = root.join("bin");
    std::fs::create_dir(&bin).unwrap();
    let log = root.join("queries");
    let shell = Command::new("sh")
        .args(["-c", "command -v sh"])
        .output()
        .unwrap();
    assert_code(&shell, 0);
    common::executable(
        &bin.join("lean"),
        format!(
            "#!{}\ncase \"$1\" in --version|--print-prefix) echo \"$1\" >> \"$QUERY_LOG\";; esac\nPATH=\"$REAL_PATH\" exec lean \"$@\"\n",
            String::from_utf8(shell.stdout).unwrap().trim()
        ).as_bytes(),
    );
    let path = std::env::var_os("PATH").unwrap();
    let paths = std::iter::once(bin).chain(std::env::split_paths(&path));
    let output = Command::new(env!("CARGO_BIN_EXE_leanwake"))
        .args(["profile", "list-hotspots", "--limit", "1", "--project-dir"])
        .arg(&root)
        .env_remove("LEAN_SYSROOT")
        .env("QUERY_LOG", &log)
        .env("REAL_PATH", &path)
        .env("PATH", std::env::join_paths(paths).unwrap())
        .output()
        .unwrap();
    assert_code(&output, 0);
    assert_eq!(
        std::fs::read_to_string(log).unwrap(),
        "--version\n--print-prefix\n"
    );
}

#[test]
fn hotspots_rank_the_slow_declaration_and_its_dominant_tactic() {
    let (root, _) = hotspots_fixture();
    let dir = root.to_str().unwrap();
    let listing = hotspots(&["--project-dir", dir, "--jobs", "4", "--limit", "50"], 0);
    pascal_case(&listing);
    assert_eq!(listing["Detail"], "steps");
    assert_eq!(listing["Files"], 3);
    assert_eq!(listing["Commands"], 6);
    assert_eq!(listing["FilesWithErrors"], 0);
    let rows = listing["Hotspots"].as_array().unwrap();
    assert_eq!(rows.len(), 6);
    let total: u64 = rows
        .iter()
        .map(|row| row["ElapsedNs"].as_u64().unwrap())
        .sum();
    assert_eq!(listing["ElapsedNs"], total);
    assert_shares(&listing);
    let first = &rows[0];
    assert_eq!(first["Path"], "Hot/Slow.lean");
    assert_eq!(first["Range"]["Start"], json!({"Line": 4, "Column": 0}));
    assert_eq!(first["Name"], "slow");
    assert_eq!(first["Key"], "slow");
    let inside = &first["Traced"]["Inside"][0];
    assert_eq!(inside["Class"], "Leanwake.tactic");
    assert_eq!(inside["Kind"], "Lean.Parser.Tactic.decide");
    assert_eq!(
        inside["Range"],
        json!({"Start": {"Line": 6, "Column": 4}, "End": {"Line": 6, "Column": 18}})
    );
    assert_eq!(inside["Count"], 1);
    let term = rows.iter().find(|row| row["Name"] == "termMode").unwrap();
    let entries = term["Traced"]["Inside"].as_array().unwrap();
    assert!(!entries.is_empty());
    assert!(
        entries
            .iter()
            .all(|entry| entry["Kind"].is_null() && entry["Range"].is_null())
    );
    let untraced = hotspots(&["--project-dir", dir, "--detail", "none"], 0);
    assert_eq!(untraced["Detail"], "none");
    assert!(untraced["Hotspots"][0].get("Traced").is_none());
    assert_eq!(untraced["Hotspots"][0]["Name"], "slow");
    let table = cli(&[
        "profile",
        "list-hotspots",
        "--project-dir",
        dir,
        "--limit",
        "1",
        "--output",
        "table",
    ]);
    assert_code(&table, 0);
    let table = String::from_utf8(table.stdout).unwrap();
    let lines: Vec<_> = table.lines().collect();
    assert_eq!(lines.len(), 3, "{table}");
    assert!(lines[0].contains("6 commands and 3 files"), "{table}");
    assert!(
        lines[2].contains("  Hot/Slow.lean:4  slow  ") && lines[2].ends_with("%"),
        "{table}"
    );
    assert!(lines[2].contains("  decide 6:4-6:18 x1 "), "{table}");
}

#[test]
fn hotspots_from_a_recording_follow_its_elapsed_times() {
    let (root, profile) = hotspots_fixture();
    let path = root.join("profile.json");
    std::fs::write(&path, profile.to_string()).unwrap();
    let uri = format!("file://{}", path.display());
    let listing = hotspots(&["--profile", &uri, "--limit", "50"], 0);
    pascal_case(&listing);
    assert_eq!(listing["Detail"], "none");
    let mut expected: Vec<_> = profile["Files"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|file| {
            file["Commands"]
                .as_array()
                .unwrap()
                .iter()
                .map(move |command| {
                    (
                        command["ElapsedNs"].as_u64().unwrap(),
                        file["Path"].as_str().unwrap().to_owned(),
                        command["Key"].as_str().unwrap().to_owned(),
                    )
                })
        })
        .collect();
    expected.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    let actual: Vec<_> = listing["Hotspots"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            (
                row["ElapsedNs"].as_u64().unwrap(),
                row["Path"].as_str().unwrap().to_owned(),
                row["Key"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(actual, expected);
    assert_eq!(
        listing["ElapsedNs"],
        expected.iter().map(|row| row.0).sum::<u64>()
    );
    assert_shares(&listing);
    for row in listing["Hotspots"].as_array().unwrap() {
        assert!(row.get("Traced").is_none());
        let command = profile["Files"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|file| file["Path"] == row["Path"])
            .flat_map(|file| file["Commands"].as_array().unwrap())
            .find(|command| command["Key"] == row["Key"])
            .unwrap();
        assert_eq!(row["Heartbeats"], command["Heartbeats"]);
        assert_eq!(row["Range"], command["Range"]);
    }
    let again = hotspots(&["--profile", &uri, "--limit", "50"], 0);
    assert_eq!(again, listing);
    for format in ["text", "table"] {
        let output = cli(&[
            "profile",
            "list-hotspots",
            "--profile",
            &uri,
            "--output",
            format,
        ]);
        assert_code(&output, 0);
        assert!(!output.stdout.is_empty());
    }
    let mut steps = profile.clone();
    steps["Conditions"]["Detail"] = json!("steps");
    for file in steps["Files"].as_array_mut().unwrap() {
        for command in file["Commands"].as_array_mut().unwrap() {
            command["Steps"] = json!([]);
        }
    }
    let steps_path = root.join("steps.json");
    std::fs::write(&steps_path, steps.to_string()).unwrap();
    let output = cli(&[
        "profile",
        "list-hotspots",
        "--profile",
        &format!("file://{}", steps_path.display()),
    ]);
    assert_code(&output, 254);
    assert!(output.stdout.is_empty());
    let mut old = profile.clone();
    old["SchemaVersion"] = json!(1);
    let output = cli(&["profile", "list-hotspots", "--profile", &old.to_string()]);
    assert_code(&output, 254);
    assert!(String::from_utf8_lossy(&output.stderr).contains("SchemaVersion=1"));
    let dir = root.to_str().unwrap();
    for args in [
        vec![],
        vec!["--project-dir", dir, "--profile", &uri, "--detail", "none"],
        vec!["--profile", &uri, "--detail", "steps"],
        vec!["--profile", &uri, "--jobs", "2"],
        vec!["--profile", &uri, "--file-timeout-seconds", "2"],
        vec!["--profile", &uri, "--paths", "Hot.lean"],
        vec!["--profile", &uri, "--limit", "0"],
        vec!["--project-dir", dir, "--detail", "unknown"],
    ] {
        let mut all = vec!["profile", "list-hotspots"];
        all.extend(args);
        assert_eq!(cli(&all).status.code(), Some(252), "{all:?}");
    }
    assert_code(&cli(&["profile", "list-hotspots", "help"]), 0);
}

#[test]
fn hotspots_resume_validated_checkpoints() {
    let (root, profile) = hotspots_fixture();
    let path = root.join("profile.json");
    let uri = format!("file://{}", path.display());
    let dir = root.to_str().unwrap();
    std::fs::write(&path, profile.to_string()).unwrap();
    let listing = hotspots(
        &["--profile", &uri, "--project-dir", dir, "--limit", "1"],
        0,
    );
    assert_eq!(listing["Detail"], "steps");
    assert_eq!(listing["Commands"], 6);
    assert_eq!(listing["Hotspots"].as_array().unwrap().len(), 1);
    assert_eq!(listing["Hotspots"][0]["Name"], "slow");
    assert_eq!(
        listing["Hotspots"][0]["Traced"]["Inside"][0]["Kind"],
        "Lean.Parser.Tactic.decide"
    );
    assert!(listing["ListedShare"].as_f64().unwrap() < 1.0);
    assert_shares(&listing);
    let untraced = hotspots(&["--profile", &uri, "--limit", "1"], 0);
    for field in ["Key", "Name", "ElapsedNs", "Heartbeats", "Share"] {
        assert_eq!(
            listing["Hotspots"][0][field],
            untraced["Hotspots"][0][field]
        );
    }
    for field in ["Toolchain", "Conditions", "SourceSha256", "Key"] {
        let mut changed = profile.clone();
        match field {
            "Toolchain" => changed[field] = json!("different Lean"),
            "Conditions" => changed[field]["Async"] = json!(true),
            "SourceSha256" => changed["Files"][0][field] = json!("changed"),
            "Key" => {
                for file in changed["Files"].as_array_mut().unwrap() {
                    for command in file["Commands"].as_array_mut().unwrap() {
                        command["Key"] = json!("different identity");
                    }
                }
            }
            _ => unreachable!(),
        }
        std::fs::write(&path, changed.to_string()).unwrap();
        let output = cli(&[
            "profile",
            "list-hotspots",
            "--profile",
            &uri,
            "--project-dir",
            dir,
            "--limit",
            "1",
        ]);
        assert_code(&output, 254);
        assert!(output.stdout.is_empty(), "{field}");
    }
    let mut empty = profile.clone();
    empty["Files"] = json!([]);
    std::fs::write(&path, empty.to_string()).unwrap();
    let listing = hotspots(&["--profile", &uri, "--project-dir", dir], 0);
    assert!(listing["Hotspots"].as_array().unwrap().is_empty());
    std::fs::write(&path, profile.to_string()).unwrap();
    let source = root.join("Hot/Quick.lean");
    let original = std::fs::read_to_string(&source).unwrap();
    std::fs::write(&source, format!("{original}\n")).unwrap();
    let output = cli(&[
        "profile",
        "list-hotspots",
        "--profile",
        &uri,
        "--project-dir",
        dir,
        "--limit",
        "1",
    ]);
    assert_code(&output, 254);
    assert!(String::from_utf8_lossy(&output.stderr).contains("source changed since recording"));
}

#[test]
fn hotspots_print_traced_timeouts_without_declarations() {
    let root = fixture("hotspots");
    std::fs::write(
        root.join("Hot/Burn.lean"),
        r#"import Lean
open Lean Elab Tactic
elab "burn" : tactic => do
  for _ in [:8000] do
    withTraceNode `Burn (fun _ => pure "burn") (pure ())
  evalTactic (← `(tactic| exact True.intro))
def demand (proof : True := by burn) : True := proof
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("Hot.lean"),
        r#"import Hot.Burn
set_option maxHeartbeats 20 in
def tracedTimeout : (fun (_ : True) => True) demand := True.intro
"#,
    )
    .unwrap();
    assert_code(&lake_build(&root), 0);
    let profile = record(&root, 0);
    let command = profile["Files"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|file| file["Commands"].as_array().unwrap())
        .find(|command| command["Key"] == "tracedTimeout")
        .unwrap();
    assert_eq!(command["HasErrors"], false);
    let listing = hotspots(
        &[
            "--project-dir",
            root.to_str().unwrap(),
            "--paths",
            "Hot.lean",
            "--limit",
            "50",
        ],
        254,
    );
    let row = listing["Hotspots"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["Key"] == "tracedTimeout")
        .unwrap();
    assert_eq!(row["Name"], "tracedTimeout");
    assert_eq!(row["HasErrors"], false);
    assert_eq!(row["Traced"]["HasErrors"], true);
    let output = cli(&[
        "profile",
        "list-hotspots",
        "--project-dir",
        root.to_str().unwrap(),
        "--paths",
        "Hot.lean",
        "--output",
        "table",
    ]);
    assert_code(&output, 254);
    let table = String::from_utf8(output.stdout).unwrap();
    assert!(
        table
            .lines()
            .any(|line| line.contains("tracedTimeout") && line.ends_with(" (incomplete)")),
        "{table}"
    );
    let output = cli(&[
        "profile",
        "record-profile",
        "--project-dir",
        root.to_str().unwrap(),
        "--paths",
        "Hot.lean",
        "--detail",
        "steps",
    ]);
    assert_code(&output, 254);
    assert!(String::from_utf8_lossy(&output.stderr).contains("maximum number of heartbeats"));
    let traced: Value = serde_json::from_slice(&output.stdout).unwrap();
    let failed = traced["Files"][0]["Commands"]
        .as_array()
        .unwrap()
        .iter()
        .find(|command| command["HasErrors"] == true)
        .unwrap();
    assert_ne!(failed["Key"], "tracedTimeout");
    assert!(failed["Names"].as_array().unwrap().is_empty());
}

#[test]
fn hotspots_keep_the_untraced_ranking_if_a_traced_adapter_exits() {
    let root = fixture("hotspots");
    std::fs::write(
        root.join("Hot/Quick.lean"),
        r#"import Lean
open Lean Elab Command
elab "stopWhenTraced" : command => do
  if (← getOptions).getBool `trace.profiler then
    liftIO <| IO.Process.exit 3
stopWhenTraced
theorem afterStop : True := True.intro
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("Hot/Slow.lean"),
        "theorem unaffected : True := True.intro\n",
    )
    .unwrap();
    let args = [
        "profile",
        "record-profile",
        "--project-dir",
        root.to_str().unwrap(),
        "--paths",
        "Hot/Quick.lean",
        "Hot/Slow.lean",
    ];
    let recorded = cli(&args);
    assert_code(&recorded, 0);
    let profile = String::from_utf8(recorded.stdout).unwrap();
    let ranking = hotspots(&["--profile", &profile, "--limit", "20"], 0);
    let args = [
        "profile",
        "list-hotspots",
        "--profile",
        &profile,
        "--project-dir",
        root.to_str().unwrap(),
        "--limit",
        "20",
    ];
    let output = cli(&args);
    assert_code(&output, 254);
    assert!(String::from_utf8_lossy(&output.stderr).contains("its breakdown is unavailable"));
    let mut result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["FilesWithErrors"], 0);
    assert_shares(&result);
    let rows = result["Hotspots"].as_array_mut().unwrap();
    assert!(
        rows.iter()
            .any(|row| row["Key"] == "unaffected" && row["Traced"].is_object())
    );
    assert!(
        rows.iter()
            .filter(|row| row["Path"] == "Hot/Quick.lean")
            .all(|row| row.get("Traced").is_none())
    );
    for row in rows {
        row.as_object_mut().unwrap().remove("Traced");
    }
    result["Detail"] = json!("none");
    assert_eq!(result, ranking);

    let mut table = args.to_vec();
    table.extend(["--output", "table"]);
    let output = cli(&table);
    assert_code(&output, 254);
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("Inside"));
    assert!(
        text.lines()
            .any(|line| line.contains("afterStop") && line.ends_with("  -"))
    );
}

#[test]
fn hotspots_report_files_with_errors() {
    let root = fixture("errors");
    let listing = hotspots(
        &["--project-dir", root.to_str().unwrap(), "--jobs", "4"],
        254,
    );
    assert!(listing["FilesWithErrors"].as_u64().unwrap() > 0);
    assert_shares(&listing);
}

#[test]
fn comparisons_satisfy_shuffle_invariance_and_swap_symmetry() {
    let mut state = 0x2026_1223_dead_beef_u64;
    let mut next_u64 = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let paths = ["A.lean", "B.lean", "Sub/C.lean", "Sub/D.lean"];
    let keys = ["k0", "k1", "k2", "k3", "k4", "k5"];
    let special_hb = [
        0,
        1,
        99,
        100,
        101,
        102,
        103,
        1000,
        1001,
        50_000,
        u64::MAX / 2,
        u64::MAX - 1,
        u64::MAX,
    ];
    let abs_thresholds = [0, 1, 100, 1000, u64::MAX];
    let rel_thresholds = [0, 1, 2, 50, 99, 100, u64::MAX];
    let build = |items: &[(usize, usize, u64)], order: &[usize]| -> Value {
        let mut by_file = vec![Vec::new(); paths.len()];
        for &(p, k, hb) in items {
            let line = (k as u64) * 2 + 1;
            by_file[p].push(json!({
                "Key": keys[k],
                "Kind": "declaration",
                "Names": [keys[k]],
                "Range": {
                    "Start": {"Line": line, "Column": 0},
                    "End": {"Line": line + 1, "Column": 0},
                },
                "Heartbeats": hb,
                "ElapsedNs": 0,
                "HasErrors": false,
            }));
        }
        let files: Vec<Value> = order
            .iter()
            .filter(|&&p| !by_file[p].is_empty())
            .map(|&p| {
                json!({
                    "Path": paths[p],
                    "Module": "Fixture",
                    "SourceSha256": "unused",
                    "HasErrors": false,
                    "ImportElapsedNs": 0,
                    "Commands": by_file[p].clone(),
                })
            })
            .collect();
        json!({
            "SchemaVersion": 2,
            "Tool": {"Name": "leanwake", "Version": "0.2.1"},
            "Toolchain": "Lean (version 4.35.0, Release)",
            "Conditions": {"Async": false, "Detail": "none"},
            "Files": files,
        })
    };
    let mut universe = Vec::new();
    for p in 0..paths.len() {
        for k in 0..keys.len() {
            universe.push((p, k));
        }
    }
    for _ in 0..36 {
        let mut sample_side = || {
            let mut pool = universe.clone();
            for i in (1..pool.len()).rev() {
                let j = (next_u64() as usize) % (i + 1);
                pool.swap(i, j);
            }
            let count = (next_u64() as usize) % (pool.len() + 1);
            pool.into_iter()
                .take(count)
                .map(|(p, k)| {
                    let hb = if next_u64() % 3 != 0 {
                        special_hb[(next_u64() as usize) % special_hb.len()]
                    } else {
                        next_u64() % 500_000
                    };
                    (p, k, hb)
                })
                .collect::<Vec<_>>()
        };
        let base_items = sample_side();
        let head_items = sample_side();
        let mut shuffled_base = base_items.clone();
        let mut shuffled_head = head_items.clone();
        for list in [&mut shuffled_base, &mut shuffled_head] {
            for i in (1..list.len()).rev() {
                let j = (next_u64() as usize) % (i + 1);
                list.swap(i, j);
            }
        }
        let mut file_order_a = vec![0, 1, 2, 3];
        let mut file_order_b = vec![3, 1, 0, 2];
        for i in (1..file_order_b.len()).rev() {
            let j = (next_u64() as usize) % (i + 1);
            file_order_b.swap(i, j);
            file_order_a.swap(i, (j + 1) % (i + 1));
        }
        let base = build(&base_items, &file_order_a);
        let head = build(&head_items, &file_order_a);
        let base_shuf = build(&shuffled_base, &file_order_b);
        let head_shuf = build(&shuffled_head, &file_order_b);
        let abs = abs_thresholds[(next_u64() as usize) % abs_thresholds.len()].to_string();
        let rel = rel_thresholds[(next_u64() as usize) % rel_thresholds.len()].to_string();
        let opts = [
            "--absolute-threshold-heartbeats",
            &abs,
            "--relative-threshold-percent",
            &rel,
        ];
        let forward_out = compare(&base, &head, &opts);
        let forward_code = forward_out.status.code().unwrap();
        assert!(matches!(forward_code, 0 | 253));
        let forward: Value = serde_json::from_slice(&forward_out.stdout).unwrap();
        let shuffled = comparison(&base_shuf, &head_shuf, &opts, forward_code);
        assert_eq!(forward, shuffled);

        let expected_swap_code = if forward["Summary"]["Improved"].as_u64().unwrap() > 0 {
            253
        } else {
            0
        };
        let swapped = comparison(&head, &base, &opts, expected_swap_code);
        assert_eq!(
            swapped["Summary"]["Regressed"],
            forward["Summary"]["Improved"]
        );
        assert_eq!(
            swapped["Summary"]["Improved"],
            forward["Summary"]["Regressed"]
        );
        assert_eq!(
            swapped["Summary"]["Unchanged"],
            forward["Summary"]["Unchanged"]
        );
        assert_eq!(swapped["Summary"]["Added"], forward["Summary"]["Removed"]);
        assert_eq!(swapped["Summary"]["Removed"], forward["Summary"]["Added"]);
        assert_eq!(
            swapped["Summary"]["BaseHeartbeats"],
            forward["Summary"]["HeadHeartbeats"]
        );
        assert_eq!(
            swapped["Summary"]["HeadHeartbeats"],
            forward["Summary"]["BaseHeartbeats"]
        );
        let fwd_cmds = forward["Commands"].as_array().unwrap();
        let swp_cmds = swapped["Commands"].as_array().unwrap();
        assert_eq!(fwd_cmds.len(), swp_cmds.len());
        for row in fwd_cmds {
            let partner = swp_cmds
                .iter()
                .find(|c| c["Path"] == row["Path"] && c["Key"] == row["Key"])
                .unwrap();
            let expected_status = match row["Status"].as_str().unwrap() {
                "regressed" => "improved",
                "improved" => "regressed",
                "added" => "removed",
                "removed" => "added",
                other => panic!("unexpected status {other}"),
            };
            assert_eq!(partner["Status"], expected_status);
            assert_eq!(partner["BaseHeartbeats"], row["HeadHeartbeats"]);
            assert_eq!(partner["HeadHeartbeats"], row["BaseHeartbeats"]);
            let fwd_delta: i128 = row["DeltaHeartbeats"].to_string().parse().unwrap();
            let swp_delta: i128 = partner["DeltaHeartbeats"].to_string().parse().unwrap();
            assert_eq!(swp_delta, -fwd_delta);
        }
    }
}

#[test]
fn spawned_subprocess_stdout_flows_to_stderr_without_breaking_json_protocol() {
    let root = fixture("good");
    std::fs::write(
        root.join("Sample/Noise.lean"),
        "import Lean\nrun_cmd do\n  let child <- IO.Process.spawn { cmd := \"echo\", args := #[\"noise\"] }\n  discard child.wait\ntheorem afterNoise : True := True.intro\n",
    )
    .unwrap();
    let output = cli(&[
        "profile",
        "record-profile",
        "--project-dir",
        root.to_str().unwrap(),
        "--paths",
        "Sample/Basic.lean",
        "Sample/Noise.lean",
    ]);
    assert_code(&output, 0);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("noise"), "{stderr}");
    let profile: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(profile["Files"].as_array().unwrap().len(), 2);
    assert!(
        profile["Files"]
            .as_array()
            .unwrap()
            .iter()
            .all(|file| file["HasErrors"] == false)
    );
    let rows = commands(&profile);
    assert!(rows.iter().any(|row| row["Key"] == "afterNoise"));
    assert!(rows.iter().any(|row| row["Key"] == "Sample.answer"));
}

#[cfg(unix)]
#[test]
fn adapter_version_and_protocol_mismatches_fail_while_malformed_responses_mark_failed_file() {
    let (root, _) = good();
    let real_adapter = PathBuf::from(std::env::var_os("LEANWAKE_ADAPTER").unwrap())
        .canonicalize()
        .unwrap();
    let helper_dir = root.join("mock-bin");
    std::fs::create_dir_all(&helper_dir).unwrap();
    std::os::unix::fs::symlink(
        real_adapter.parent().unwrap().join("leanwake-project"),
        helper_dir.join("leanwake-project"),
    )
    .unwrap();
    let mock_adapter = helper_dir.join("leanwake-adapter");
    let python = Command::new("sh")
        .args(["-c", "command -v python3"])
        .output()
        .unwrap();
    assert_code(&python, 0);
    let python = String::from_utf8(python.stdout).unwrap();
    let python = python.trim().to_string();
    let write_mock = |body: &str| {
        common::executable(
            &mock_adapter,
            format!("#!{python}\nimport json, os, subprocess, sys\n{body}\n").as_bytes(),
        );
    };

    write_mock(
        "req = json.loads(sys.stdin.readline())\nwith open(req['responsePath'], 'w') as f:\n    json.dump({'ProtocolVersion': 1, 'AdapterVersion': '0.0.0'}, f)",
    );
    let output = Command::new(env!("CARGO_BIN_EXE_leanwake"))
        .args([
            "profile",
            "record-profile",
            "--project-dir",
            root.to_str().unwrap(),
            "--paths",
            "Sample/Basic.lean",
        ])
        .env("LEANWAKE_ADAPTER", &mock_adapter)
        .output()
        .unwrap();
    assert_code(&output, 255);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("adapter version mismatch") && stderr.contains("0.0.0"),
        "{stderr}"
    );

    write_mock(
        "req = json.loads(sys.stdin.readline())\nwith open(req['responsePath'], 'w') as f:\n    json.dump({'ProtocolVersion': 99, 'AdapterVersion': '0.2.1'}, f)",
    );
    let output = Command::new(env!("CARGO_BIN_EXE_leanwake"))
        .args([
            "profile",
            "record-profile",
            "--project-dir",
            root.to_str().unwrap(),
            "--paths",
            "Sample/Basic.lean",
        ])
        .env("LEANWAKE_ADAPTER", &mock_adapter)
        .output()
        .unwrap();
    assert_code(&output, 255);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("adapter protocol mismatch") && stderr.contains("99"),
        "{stderr}"
    );

    let direct_resp = helper_dir.join("direct-protocol.json");
    let mut direct = Command::new(&real_adapter)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        let bad_req = json!({
            "protocolVersion": 99,
            "responsePath": direct_resp,
            "path": "Sample/Basic.lean",
            "setup": {
                "name": "Sample.Basic",
                "isModule": false,
                "imports": null,
                "importArts": {},
                "dynlibs": [],
                "plugins": [],
                "options": {}
            },
            "arguments": [],
            "weakArguments": [],
            "detail": "none",
            "stepThresholdNs": 100000,
            "captureThresholdMs": 0,
            "traceStarts": null
        });
        writeln!(direct.stdin.take().unwrap(), "{bad_req}").unwrap();
    }
    let direct_out = direct.wait_with_output().unwrap();
    assert!(!direct_out.status.success());
    assert!(
        String::from_utf8_lossy(&direct_out.stderr)
            .contains("unsupported adapter protocol version 99")
    );
    let envelope: Value = serde_json::from_slice(&std::fs::read(&direct_resp).unwrap()).unwrap();
    assert_eq!(envelope["ProtocolVersion"], 1);
    assert_eq!(envelope["AdapterVersion"], env!("CARGO_PKG_VERSION"));

    write_mock(&format!(
        "line = sys.stdin.readline()\nreq = json.loads(line)\nif req['path'] == 'Sample/Basic.lean':\n    with open(req['responsePath'], 'w') as f:\n        f.write('not-json')\nelse:\n    sys.exit(subprocess.run([r'{}'], input=line, text=True).returncode)",
        real_adapter.display()
    ));
    let output = Command::new(env!("CARGO_BIN_EXE_leanwake"))
        .args([
            "profile",
            "record-profile",
            "--project-dir",
            root.to_str().unwrap(),
        ])
        .env("LEANWAKE_ADAPTER", &mock_adapter)
        .output()
        .unwrap();
    assert_code(&output, 254);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("invalid adapter response for Sample/Basic.lean"),
        "{stderr}"
    );
    let profile: Value = serde_json::from_slice(&output.stdout).unwrap();
    let files = profile["Files"].as_array().unwrap();
    let broken = files
        .iter()
        .find(|f| f["Path"] == "Sample/Basic.lean")
        .unwrap();
    assert_eq!(broken["HasErrors"], true);
    assert_eq!(broken["Commands"], json!([]));
    assert!(
        files
            .iter()
            .any(|f| f["Path"] != "Sample/Basic.lean" && f["HasErrors"] == false)
    );
}

#[cfg(unix)]
#[test]
fn missing_helpers_and_invalid_utf8_sources_report_contextual_errors() {
    let root = fixture("good");
    let output = Command::new(env!("CARGO_BIN_EXE_leanwake"))
        .args([
            "profile",
            "record-profile",
            "--project-dir",
            root.to_str().unwrap(),
        ])
        .env_remove("LEANWAKE_ADAPTER")
        .output()
        .unwrap();
    assert_code(&output, 255);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("LEANWAKE_ADAPTER is required") && stderr.contains("make -C native build"),
        "{stderr}"
    );

    let missing_adapter = root.join("missing-leanwake-adapter");
    let output = Command::new(env!("CARGO_BIN_EXE_leanwake"))
        .args([
            "profile",
            "record-profile",
            "--project-dir",
            root.to_str().unwrap(),
        ])
        .env("LEANWAKE_ADAPTER", &missing_adapter)
        .output()
        .unwrap();
    assert_code(&output, 255);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("missing-leanwake-adapter"), "{stderr}");

    let lonely_dir = root.join("lonely-adapter");
    std::fs::create_dir_all(&lonely_dir).unwrap();
    let lonely_adapter = lonely_dir.join("leanwake-adapter");
    std::fs::write(&lonely_adapter, "#!/bin/sh\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_leanwake"))
        .args([
            "profile",
            "record-profile",
            "--project-dir",
            root.to_str().unwrap(),
        ])
        .env("LEANWAKE_ADAPTER", &lonely_adapter)
        .output()
        .unwrap();
    assert_code(&output, 255);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("leanwake-project"), "{stderr}");

    let lonely_host_dir = root.join("lonely-host");
    std::fs::create_dir_all(&lonely_host_dir).unwrap();
    let lonely_host = lonely_host_dir.join("leanwake");
    common::executable(
        &lonely_host,
        &std::fs::read(env!("CARGO_BIN_EXE_leanwake")).unwrap(),
    );
    let output = Command::new(&lonely_host)
        .args([
            "profile",
            "record-profile",
            "--project-dir",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_code(&output, 255);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("leanwake-supervisor must sit next to leanwake"),
        "{stderr}"
    );

    let latin1 = root.join("Sample/Latin1.lean");
    let raw_bytes = b"def bad : Nat := 1\n-- \xff\xfe\n";
    std::fs::write(&latin1, raw_bytes).unwrap();
    let output = cli(&[
        "profile",
        "record-profile",
        "--project-dir",
        root.to_str().unwrap(),
        "--paths",
        "Sample/Basic.lean",
        "Sample/Latin1.lean",
    ]);
    assert_code(&output, 254);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Sample/Latin1.lean") && stderr.contains("UTF-8"),
        "{stderr}"
    );
    let profile: Value = serde_json::from_slice(&output.stdout).unwrap();
    let files = profile["Files"].as_array().unwrap();
    assert_eq!(files.len(), 2);
    let bad_file = files
        .iter()
        .find(|f| f["Path"] == "Sample/Latin1.lean")
        .unwrap();
    assert_eq!(bad_file["HasErrors"], true);
    assert_eq!(bad_file["Commands"], json!([]));
    let expected_hash: String = Sha256::digest(raw_bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(bad_file["SourceSha256"], expected_hash);
    let good_file = files
        .iter()
        .find(|f| f["Path"] == "Sample/Basic.lean")
        .unwrap();
    assert_eq!(good_file["HasErrors"], false);
    assert!(!good_file["Commands"].as_array().unwrap().is_empty());
}

#[test]
fn scoped_anonymous_commands_and_multi_kind_tactics_preserve_unique_keys_and_traces() {
    let root = fixture("good");
    std::fs::write(
        root.join("Sample/Custom.lean"),
        r#"import Lean
open Lean Elab Command Tactic

namespace Alpha
scoped syntax (name := pingCmd) "ping" : command
@[scoped command_elab pingCmd] def elabPing : CommandElab := fun _ => pure ()
end Alpha

namespace Beta
scoped syntax (name := pingCmd) "ping" : command
@[scoped command_elab pingCmd] def elabPing : CommandElab := fun _ => pure ()
end Beta

section
open Alpha
ping
end

section
open Beta
ping
end

syntax (name := firstTac) "first_tac" : tactic
@[tactic firstTac] def sharedTactic : Tactic := fun _ => do
  evalTactic (← `(tactic| exact True.intro))

theorem usesFirstTac : True := by
  first_tac

syntax (name := secondTac) "second_tac" : tactic
attribute [tactic secondTac] sharedTactic

theorem usesSecondTac : True := by
  second_tac
"#,
    )
    .unwrap();
    let output = cli(&[
        "profile",
        "record-profile",
        "--project-dir",
        root.to_str().unwrap(),
        "--paths",
        "Sample/Custom.lean",
        "--detail",
        "steps",
    ]);
    assert_code(&output, 0);
    let profile: Value = serde_json::from_slice(&output.stdout).unwrap();
    let rows = commands(&profile);
    let pings: Vec<_> = rows
        .iter()
        .filter(|row| {
            row["Key"]
                .as_str()
                .unwrap()
                .contains("Sample/Custom.lean::pingCmd:")
        })
        .collect();
    assert_eq!(pings.len(), 2, "{rows:?}");
    assert!(pings[0]["Key"].as_str().unwrap().ends_with("#1"));
    assert!(pings[1]["Key"].as_str().unwrap().ends_with("#2"));
    assert_ne!(pings[0]["Kind"], pings[1]["Kind"]);

    let cmp = comparison(&profile, &profile, &[], 0);
    assert_eq!(cmp["Summary"]["Regressed"], 0);
    assert_eq!(cmp["Summary"]["Unchanged"], rows.len());

    for (thm, expected_kind) in [("usesFirstTac", "firstTac"), ("usesSecondTac", "secondTac")] {
        let row = rows.iter().find(|r| r["Key"] == thm).unwrap();
        let steps = flatten_steps(row["Steps"].as_array().unwrap());
        assert!(
            steps.iter().any(|s| {
                s["Class"] == "Leanwake.tactic"
                    && s["Kind"]
                        .as_str()
                        .is_some_and(|k| k.ends_with(expected_kind))
            }),
            "missing traced tactic {expected_kind} in {row}"
        );
    }
}

#[test]
fn lake_option_precedence_and_empty_option_names_are_enforced() {
    let root = fixture("options");
    std::fs::write(
        root.join("lakefile.toml"),
        r#"name = "options"
defaultTargets = ["Probe"]

[leanOptions.weak.probe]
enabled = false

[[lean_lib]]
name = "Config"

[[lean_lib]]
name = "Probe"
weakLeanArgs = ["-Dweak.probe.enabled=true", "-Dweak.probe.count=1"]
moreLeanArgs = ["-Dweak.maxRecDepth=1234", "-Dweak.probe.count=42", "-Dweak.probe.label=hello=world"]
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("Probe.lean"),
        r#"import Config
open Lean Elab Command
run_cmd do
  let opts ← getOptions
  unless maxRecDepth.get opts == 1234 do throwError "wrong maxRecDepth"
  if probe.enabled.get opts then throwError "weakLeanArgs overrode leanOptions"
  unless probe.count.get opts == 42 do throwError "moreLeanArgs did not override weakLeanArgs"
  unless probe.label.get opts == "hello=world" do throwError "wrong String option"
theorem configured : True := True.intro
"#,
    )
    .unwrap();
    assert_code(&lake_build(&root), 0);
    record(&root, 0);

    let broken = std::fs::read_to_string(root.join("lakefile.toml"))
        .unwrap()
        .replace("enabled = false", "enabled = true");
    std::fs::write(root.join("lakefile.toml"), broken).unwrap();
    assert!(!lake_build(&root).status.success());
    record(&root, 254);

    std::fs::write(
        root.join("lakefile.toml"),
        r#"name = "options"
defaultTargets = ["Probe"]

[[lean_lib]]
name = "Config"

[[lean_lib]]
name = "Probe"
moreLeanArgs = ["-D=bad"]
"#,
    )
    .unwrap();
    let output = cli(&[
        "profile",
        "record-profile",
        "--project-dir",
        root.to_str().unwrap(),
    ]);
    assert_code(&output, 254);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("invalid Lean option"), "{stderr}");
}

#[test]
fn checkpoint_validation_unifies_exit_codes_and_rejects_noncanonical_paths_and_duplicates() {
    let (root, profile) = hotspots_fixture();
    let profile_path = root.join("checkpoint.json");
    std::fs::write(&profile_path, profile.to_string()).unwrap();
    let uri = format!("file://{}", profile_path.display());

    let missing_dir = root.join("no-such-project");
    let out = cli(&[
        "profile",
        "list-hotspots",
        "--profile",
        &uri,
        "--project-dir",
        missing_dir.to_str().unwrap(),
    ]);
    assert_code(&out, 252);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("--project-dir") && stderr.contains("no-such-project"),
        "{stderr}"
    );

    let file_as_dir = root.join("Hot.lean");
    let out = cli(&[
        "profile",
        "list-hotspots",
        "--profile",
        &uri,
        "--project-dir",
        file_as_dir.to_str().unwrap(),
    ]);
    assert_code(&out, 252);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--project-dir"), "{stderr}");

    let abs_inside = root.canonicalize().unwrap().join("Hot.lean");
    for bad_path in [
        "./Hot.lean".to_owned(),
        "Hot/../Hot.lean".to_owned(),
        "../outside.lean".to_owned(),
        "Hot/Deleted.lean".to_owned(),
        abs_inside.to_string_lossy().into_owned(),
        "/etc/hosts".to_owned(),
    ] {
        let mut mutated = profile.clone();
        mutated["Files"][0]["Path"] = json!(bad_path);
        let bad_file = root.join("bad-checkpoint.json");
        std::fs::write(&bad_file, mutated.to_string()).unwrap();
        let out = cli(&[
            "profile",
            "list-hotspots",
            "--profile",
            &format!("file://{}", bad_file.display()),
            "--project-dir",
            root.to_str().unwrap(),
        ]);
        assert_code(&out, 254);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("--profile:"), "{bad_path}: {stderr}");
    }

    let toolchain_file = root.join("lean-toolchain");
    let saved_toolchain = std::fs::read_to_string(&toolchain_file).unwrap();
    std::fs::remove_file(&toolchain_file).unwrap();
    let out = cli(&[
        "profile",
        "list-hotspots",
        "--profile",
        &uri,
        "--project-dir",
        root.to_str().unwrap(),
    ]);
    assert_code(&out, 254);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("lean-toolchain"), "{stderr}");
    std::fs::write(&toolchain_file, saved_toolchain).unwrap();

    let mut dup_key = synthetic_profile(&[("A.lean", "same", 10), ("A.lean", "same", 20)]);
    let mut dup_start = synthetic_profile(&[("A.lean", "first", 10), ("A.lean", "second", 20)]);
    dup_start["Files"][1]["Commands"][0]["Range"]["Start"] = json!({"Line": 1, "Column": 0});
    for (bad, expected_fragment) in [
        (&mut dup_key, "duplicate Path"),
        (&mut dup_start, "duplicate command start"),
    ] {
        let text = bad.to_string();
        for args in [
            vec!["profile", "list-files", "--profile", &text],
            vec!["profile", "list-commands", "--profile", &text],
            vec!["profile", "list-hotspots", "--profile", &text],
            vec![
                "profile",
                "compare-profiles",
                "--base-profile",
                &text,
                "--head-profile",
                &text,
            ],
        ] {
            let out = cli(&args);
            assert_code(&out, 254);
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(stderr.contains(expected_fragment), "{args:?}: {stderr}");
        }
        let mut steps_bad = bad.clone();
        steps_bad["Conditions"]["Detail"] = json!("steps");
        for file in steps_bad["Files"].as_array_mut().unwrap() {
            for cmd in file["Commands"].as_array_mut().unwrap() {
                cmd["Steps"] = json!([]);
            }
        }
        let steps_text = steps_bad.to_string();
        let out = cli(&[
            "profile",
            "list-steps",
            "--profile",
            &steps_text,
            "--path",
            "A.lean",
            "--key",
            "first",
        ]);
        assert_code(&out, 254);
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(expected_fragment),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let legacy_with_unknown = json!({
        "SchemaVersion": 1,
        "LegacyField": "kept-in-v1",
        "Files": []
    });
    let out = cli(&[
        "profile",
        "list-files",
        "--profile",
        &legacy_with_unknown.to_string(),
    ]);
    assert_code(&out, 254);
    assert!(String::from_utf8_lossy(&out.stderr).contains("SchemaVersion=1"));

    let mut unknown_detail = synthetic_profile(&[("A.lean", "k", 1)]);
    unknown_detail["Conditions"]["Detail"] = json!("bogus");
    let out = cli(&[
        "profile",
        "list-files",
        "--profile",
        &unknown_detail.to_string(),
    ]);
    assert_code(&out, 254);
    assert!(String::from_utf8_lossy(&out.stderr).contains("unsupported Conditions="));
}

#[cfg(unix)]
#[test]
fn worker_aborts_unstarted_files_when_source_changes_during_measurement() {
    let (root, _) = good();
    let real_adapter = PathBuf::from(std::env::var_os("LEANWAKE_ADAPTER").unwrap())
        .canonicalize()
        .unwrap();
    let helper_dir = root.join("abort-bin");
    std::fs::create_dir_all(&helper_dir).unwrap();
    std::os::unix::fs::symlink(
        real_adapter.parent().unwrap().join("leanwake-project"),
        helper_dir.join("leanwake-project"),
    )
    .unwrap();
    let invocations = root.join("invocations.log");
    let mock_adapter = helper_dir.join("leanwake-adapter");
    let python = Command::new("sh")
        .args(["-c", "command -v python3"])
        .output()
        .unwrap();
    assert_code(&python, 0);
    let python = String::from_utf8(python.stdout).unwrap();
    common::executable(
        &mock_adapter,
        format!(
            "#!{}\nimport json, subprocess, sys\nline = sys.stdin.readline()\nreq = json.loads(line)\nwith open(r'{}', 'a') as log:\n    log.write(req['path'] + '\\n')\nwith open(req['path'], 'a') as src:\n    src.write('\\n-- mutated during measurement\\n')\nsys.exit(subprocess.run([r'{}'], input=line, text=True).returncode)\n",
            python.trim(),
            invocations.display(),
            real_adapter.display()
        )
        .as_bytes(),
    );

    let output = Command::new(env!("CARGO_BIN_EXE_leanwake"))
        .args([
            "profile",
            "record-profile",
            "--project-dir",
            root.to_str().unwrap(),
            "--jobs",
            "1",
        ])
        .env("LEANWAKE_ADAPTER", &mock_adapter)
        .output()
        .unwrap();
    assert_code(&output, 254);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("source changed during measurement"),
        "{stderr}"
    );
    let started: Vec<_> = std::fs::read_to_string(&invocations)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        started.len(),
        1,
        "unstarted files were not aborted: {started:?}"
    );
}

#[test]
fn native_sha256_matches_rust_sha2_across_block_and_utf8_boundaries() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let work = manifest_dir.join("target").join(format!(
        "sha256-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&work).unwrap();
    let atoms = ["a", "é", "∀", "mathbb"];
    let target_lengths = [0usize, 1, 55, 56, 57, 63, 64, 65, 119, 120, 127, 128, 129];
    let mut samples = Vec::new();
    for &len in &target_lengths {
        samples.push("x".repeat(len));
        let mut utf8 = String::new();
        let mut idx = 0usize;
        while utf8.len() < len {
            let candidate = atoms[idx % atoms.len()];
            idx += 1;
            if utf8.len() + candidate.len() <= len {
                utf8.push_str(candidate);
            } else {
                utf8.push('z');
            }
        }
        assert_eq!(utf8.len(), len);
        samples.push(utf8);
    }
    for (i, sample) in samples.iter().enumerate() {
        std::fs::write(work.join(format!("in-{i}.bin")), sample.as_bytes()).unwrap();
    }
    let sha_source = std::fs::read_to_string(manifest_dir.join("native/Sha256.lean")).unwrap();
    let driver = work.join("CheckSha256.lean");
    std::fs::write(
        &driver,
        format!(
            "{sha_source}\ndef main : IO Unit := do\n  for i in [0:{}] do\n    let s ← IO.FS.readFile (System.FilePath.mk s!\"{}/in-{{i}}.bin\")\n    IO.println (Leanwake.sha256 s)\n",
            samples.len(),
            work.display()
        ),
    )
    .unwrap();
    let out = Command::new("lean")
        .arg("--run")
        .arg(&driver)
        .current_dir(manifest_dir)
        .output()
        .unwrap();
    assert_code(&out, 0);
    let actual: Vec<_> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(actual.len(), samples.len());
    for (sample, lean_hex) in samples.iter().zip(actual) {
        let rust_hex: String = Sha256::digest(sample.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(lean_hex, rust_hex, "byte len {}", sample.len());
    }
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn list_hotspots_handles_empty_and_zero_elapsed_boundaries() {
    let empty = synthetic_profile(&[]);
    let listing = hotspots(&["--profile", &empty.to_string()], 0);
    assert_eq!(listing["ElapsedNs"], 0);
    assert_eq!(listing["ListedElapsedNs"], 0);
    assert_eq!(listing["ListedShare"], 0.0);
    assert_eq!(listing["Hotspots"], json!([]));

    let zero_ties = synthetic_profile(&[
        ("B.lean", "k2", 10),
        ("A.lean", "k2", 20),
        ("A.lean", "k1", 30),
    ]);
    let listing = hotspots(&["--profile", &zero_ties.to_string(), "--limit", "2"], 0);
    let rows = listing["Hotspots"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["Path"], "A.lean");
    assert_eq!(rows[0]["Key"], "k1");
    assert_eq!(rows[1]["Path"], "A.lean");
    assert_eq!(rows[1]["Key"], "k2");
    assert_eq!(rows[0]["Share"], 0.0);

    let single = synthetic_profile(&[("Solo.lean", "only", 5)]);
    let table = cli(&[
        "profile",
        "list-hotspots",
        "--profile",
        &single.to_string(),
        "--output",
        "table",
    ]);
    assert_code(&table, 0);
    assert!(String::from_utf8_lossy(&table.stdout).contains("1 command and 1 file"));
}

#[cfg(unix)]
#[test]
fn p02_cli_path_safety_atomic_output_fifos_identifiers_and_help_text() {
    use std::ffi::CString;

    let root = fixture("good");
    let victim = root.join("victim.json");
    std::fs::write(&victim, "keep-me").unwrap();
    let pointer = root.join("pointer.txt");
    std::fs::write(&pointer, victim.to_str().unwrap()).unwrap();

    for args in [
        vec![
            "profile",
            "record-profile",
            "--project-dir",
            root.to_str().unwrap(),
            "--output-file",
            &format!("file://{}", pointer.display()),
        ],
        vec![
            "profile",
            "record-profile",
            "--project-dir",
            &format!("file://{}", pointer.display()),
        ],
        vec![
            "profile",
            "record-profile",
            "--project-dir",
            root.to_str().unwrap(),
            "--paths",
            &format!("file://{}", pointer.display()),
        ],
    ] {
        let out = cli(&args);
        assert_code(&out, 252);
    }
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep-me");

    let missing_parent_out = root.join("missing-dir/out.json");
    let out = Command::new(env!("CARGO_BIN_EXE_leanwake"))
        .args([
            "profile",
            "record-profile",
            "--project-dir",
            root.to_str().unwrap(),
            "--output-file",
            missing_parent_out.to_str().unwrap(),
        ])
        .env("LEANWAKE_ADAPTER", "/definitely/not/invoked")
        .output()
        .unwrap();
    assert_code(&out, 255);
    assert!(String::from_utf8_lossy(&out.stderr).contains("missing-dir/out.json"));

    let dir_out = Command::new(env!("CARGO_BIN_EXE_leanwake"))
        .args([
            "profile",
            "record-profile",
            "--project-dir",
            root.to_str().unwrap(),
            "--output-file",
            root.to_str().unwrap(),
        ])
        .env("LEANWAKE_ADAPTER", "/definitely/not/invoked")
        .output()
        .unwrap();
    assert_code(&dir_out, 255);
    assert!(String::from_utf8_lossy(&dir_out.stderr).contains("is a directory"));

    let atomic_out = root.join("atomic.json");
    std::fs::write(&atomic_out, "previous-valid-profile").unwrap();
    let bad_record = Command::new(env!("CARGO_BIN_EXE_leanwake"))
        .args([
            "profile",
            "record-profile",
            "--project-dir",
            root.join("no-such-dir").to_str().unwrap(),
            "--output-file",
            atomic_out.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_code(&bad_record, 252);
    assert_eq!(
        std::fs::read_to_string(&atomic_out).unwrap(),
        "previous-valid-profile"
    );

    let fifo_dir = root.join("fifos");
    std::fs::create_dir_all(&fifo_dir).unwrap();
    std::fs::write(fifo_dir.join("Real.lean"), "def fifoNeighbor : Nat := 7\n").unwrap();
    let fifo_path = fifo_dir.join("Trap.lean");
    let c_fifo = CString::new(fifo_path.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);

    let dir_scan = cli(&[
        "profile",
        "record-profile",
        "--project-dir",
        root.to_str().unwrap(),
        "--paths",
        "fifos",
    ]);
    assert_code(&dir_scan, 0);
    let recorded: Value = serde_json::from_slice(&dir_scan.stdout).unwrap();
    assert_eq!(recorded["Files"].as_array().unwrap().len(), 1);
    assert_eq!(recorded["Files"][0]["Path"], "fifos/Real.lean");

    let explicit_fifo = cli(&[
        "profile",
        "record-profile",
        "--project-dir",
        root.to_str().unwrap(),
        "--paths",
        "fifos/Real.lean",
        "fifos/Trap.lean",
    ]);
    assert_code(&explicit_fifo, 252);

    let profile_fifo = cli(&[
        "profile",
        "list-files",
        "--profile",
        &format!("file://{}", fifo_path.display()),
    ]);
    assert_code(&profile_fifo, 252);
    assert!(String::from_utf8_lossy(&profile_fifo.stderr).contains("not a regular file"));

    let mut steps_profile = synthetic_profile(&[("Steps.lean", "repeated", 100)]);
    steps_profile["Conditions"]["Detail"] = json!("steps");
    steps_profile["Files"][0]["Commands"][0]["Steps"] = json!([
        {"Class": "Elab.command", "ElapsedNs": 1000, "Range": null, "Children": []}
    ]);
    let saved_profile = root.join("saved.json");
    std::fs::write(&saved_profile, steps_profile.to_string()).unwrap();
    let key_txt = root.join("key.txt");
    let path_txt = root.join("path.txt");
    let mod_txt = root.join("mod.txt");
    std::fs::write(&key_txt, "repeated\r\n").unwrap();
    std::fs::write(&path_txt, "Steps.lean\n").unwrap();
    std::fs::write(&mod_txt, "Fixture\n").unwrap();

    let steps_out = cli(&[
        "profile",
        "list-steps",
        "--profile",
        &format!("file://{}", saved_profile.display()),
        "--path",
        &format!("file://{}", path_txt.display()),
        "--key",
        &format!("file://{}", key_txt.display()),
    ]);
    assert_code(&steps_out, 0);

    let cmds_out = cli(&[
        "profile",
        "list-commands",
        "--profile",
        &format!("file://{}", saved_profile.display()),
        "--module",
        &format!("file://{}", mod_txt.display()),
    ]);
    assert_code(&cmds_out, 0);
    let cmds_val: Value = serde_json::from_slice(&cmds_out.stdout).unwrap();
    assert_eq!(cmds_val["Commands"].as_array().unwrap().len(), 1);

    let forgot_prefix = Command::new(env!("CARGO_BIN_EXE_leanwake"))
        .current_dir(&root)
        .args(["profile", "list-files", "--profile", "saved.json"])
        .output()
        .unwrap();
    assert_code(&forgot_prefix, 252);
    assert!(
        String::from_utf8_lossy(&forgot_prefix.stderr).contains("use file://saved.json"),
        "{}",
        String::from_utf8_lossy(&forgot_prefix.stderr)
    );

    for (args, expected_tokens) in [
        (vec!["help"], vec!["json|text|table", "--debug"]),
        (
            vec!["profile", "help"],
            vec!["list-hotspots", "record-profile", "compare-profiles"],
        ),
        (
            vec!["profile", "record-profile", "help"],
            vec!["none|steps", "--output-file", "--project-dir"],
        ),
        (
            vec!["profile", "list-hotspots", "help"],
            vec!["FILE_OR_JSON", "none|steps"],
        ),
        (
            vec!["profile", "list-commands", "help"],
            vec!["FILE_OR_JSON", "--min-heartbeats"],
        ),
        (
            vec!["profile", "list-steps", "help"],
            vec!["FILE_OR_JSON", "--key", "--path"],
        ),
        (
            vec!["profile", "compare-profiles", "help"],
            vec!["FILE_OR_JSON", "PERCENT", "HEARTBEATS"],
        ),
        (
            vec!["profile", "list-files", "help"],
            vec!["FILE_OR_JSON", "--module"],
        ),
    ] {
        let help_out = cli(&args);
        assert_code(&help_out, 0);
        let text = String::from_utf8_lossy(&help_out.stdout);
        for token in expected_tokens {
            assert!(text.contains(token), "{args:?} missing {token}: {text}");
        }
    }
}
