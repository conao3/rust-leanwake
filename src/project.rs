use crate::cli::Record;
use crate::error::{Error, Result};
use crate::model::{Conditions, File, Profile, Tool};
use crate::process;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

const PROTOCOL_VERSION: u32 = 1;
const QUERY_CHUNK_SIZE: usize = 512;
static NEXT_RESPONSE_DIR: AtomicUsize = AtomicUsize::new(0);

struct ResponseDir(PathBuf);

impl ResponseDir {
    fn create() -> Result<Self> {
        use std::os::unix::fs::DirBuilderExt;
        let base = std::env::temp_dir();
        for attempt in 0..64usize {
            let seq = NEXT_RESPONSE_DIR.fetch_add(1, Ordering::Relaxed);
            let dir = base.join(format!("leanwake-{}-{seq}-{attempt}", std::process::id()));
            match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => return Ok(Self(dir)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(Error::io(&dir, e)),
            }
        }
        Err(Error::internal(
            "cannot allocate temporary response directory",
        ))
    }
}

impl Drop for ResponseDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Metadata {
    path: PathBuf,
    module: String,
    registered: bool,
    #[serde(default)]
    weak_arguments: Vec<String>,
    arguments: Vec<String>,
    options: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ProjectInfo {
    files: Vec<Metadata>,
    environment: HashMap<String, String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct AdapterHeader {
    protocol_version: Option<u32>,
    adapter_version: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct AdapterResponse {
    protocol_version: u32,
    adapter_version: String,
    file: File,
}

struct Prepared {
    metadata: Metadata,
    path: String,
    setup: Option<Value>,
    source_sha256: String,
}

fn lake(root: &Path) -> Command {
    let mut command = Command::new("lake");
    command.current_dir(root).arg("--no-cache");
    command
}

fn query(root: &Path, targets: &[String]) -> Result<Vec<Value>> {
    let mut results = Vec::with_capacity(targets.len());
    for chunk in targets.chunks(QUERY_CHUNK_SIZE) {
        let bytes = process::checked(lake(root).args(["-J", "query"]).args(chunk))?;
        for value in serde_json::Deserializer::from_slice(&bytes).into_iter::<Value>() {
            results.push(value?);
        }
    }
    Ok(results)
}

fn parse_json_stream(bytes: &[u8]) -> Result<Vec<Value>> {
    serde_json::Deserializer::from_slice(bytes)
        .into_iter::<Value>()
        .map(|value| value.map_err(Error::from))
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Selection {
    Default,
    ExplicitPath,
    Checkpoint,
}

impl Selection {
    fn error(self, message: String) -> Error {
        match self {
            Self::Checkpoint => Error::target(format!("--profile: {message}")),
            Self::Default | Self::ExplicitPath => Error::parameter(message),
        }
    }

    fn outside_error(self) -> Error {
        match self {
            Self::Checkpoint => {
                Error::target("--profile: source path must stay inside --project-dir")
            }
            Self::Default | Self::ExplicitPath => {
                Error::parameter("--paths must stay inside --project-dir")
            }
        }
    }

    fn skipped(self, path: &Path, reason: &str) {
        if self == Self::ExplicitPath {
            eprintln!(
                "leanwake: --paths ({}): skipped because it is {reason}",
                path.display()
            );
        }
    }

    fn fs_error(self, path: &Path, error: std::io::Error) -> Error {
        match self {
            Self::Checkpoint => Error::target(format!("--profile: {}: {error}", path.display())),
            Self::Default | Self::ExplicitPath => Error::io(path, error),
        }
    }
}

fn visit(
    root: &Path,
    path: &Path,
    files: &mut BTreeSet<PathBuf>,
    selection: Selection,
) -> Result<()> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| selection.outside_error())?;
    let mut cursor = root.to_path_buf();
    for part in relative.components() {
        match part {
            std::path::Component::Normal(name) => {
                if name.to_string_lossy().starts_with('.') {
                    selection.skipped(path, "a hidden path");
                    return Ok(());
                }
                cursor.push(name);
            }
            std::path::Component::ParentDir => {
                if cursor == root {
                    return Err(selection.outside_error());
                }
                cursor.pop();
            }
            std::path::Component::CurDir => continue,
            _ => return Err(selection.error("invalid source path".into())),
        }
        if std::fs::symlink_metadata(&cursor)
            .map_err(|e| selection.error(format!("{}: {e}", cursor.display())))?
            .file_type()
            .is_symlink()
        {
            selection.skipped(path, "a symbolic link or below one");
            return Ok(());
        }
    }
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| selection.error(format!("{}: {e}", path.display())))?;
    if meta.file_type().is_symlink() {
        selection.skipped(path, "a symbolic link");
        return Ok(());
    }
    let absolute = path
        .canonicalize()
        .map_err(|e| selection.fs_error(path, e))?;
    if !absolute.starts_with(root) {
        return Err(selection.outside_error());
    }
    if meta.is_dir() {
        let child_selection = match selection {
            Selection::ExplicitPath => Selection::Default,
            other => other,
        };
        for entry in std::fs::read_dir(path).map_err(|e| selection.fs_error(path, e))? {
            let entry = entry.map_err(|e| selection.fs_error(path, e))?;
            if !entry.file_name().to_string_lossy().starts_with('.') {
                visit(root, &entry.path(), files, child_selection)?;
            }
        }
    } else if meta.is_file() {
        if path.extension().is_some_and(|x| x == "lean") {
            files.insert(absolute);
        }
    } else if selection == Selection::ExplicitPath {
        return Err(Error::parameter(format!(
            "--paths ({}): not a regular file or directory",
            path.display()
        )));
    }
    Ok(())
}

fn prepare(
    options: &Record,
    root: &Path,
    helper: &Path,
    sysroot: Option<&str>,
) -> Result<(Vec<Prepared>, HashMap<String, String>)> {
    let mut files = BTreeSet::new();
    if options.paths.is_empty() {
        let values = query(root, &[":defaultModules".into()])?;
        let modules: Vec<String> = serde_json::from_value(
            values
                .into_iter()
                .next()
                .ok_or_else(|| Error::target("Lake returned no default modules"))?,
        )?;
        if !modules.is_empty() {
            let imports: Vec<_> = modules
                .iter()
                .map(|name| format!("+{name}:transImports"))
                .collect();
            let mut modules: BTreeSet<String> = modules.into_iter().collect();
            for value in query(root, &imports)? {
                modules.extend(serde_json::from_value::<Vec<String>>(value)?);
            }
            let targets: Vec<_> = modules.iter().map(|name| format!("+{name}:lean")).collect();
            for value in query(root, &targets)? {
                let path: PathBuf = serde_json::from_value(value)?;
                let path = root.join(path);
                if path.starts_with(root) {
                    visit(root, &path, &mut files, Selection::Default)?;
                }
            }
        }
    } else {
        for path in &options.paths {
            if path.is_absolute() {
                return Err(Error::parameter("--paths must stay inside --project-dir"));
            }
            visit(root, &root.join(path), &mut files, Selection::ExplicitPath)?;
        }
    }
    if files.is_empty() {
        return Err(Error::parameter("no Lean source files selected"));
    }
    let files_input = serde_json::to_vec(&files)?;
    let mut helper_cmd = lake(root);
    helper_cmd.arg("env").arg(helper);
    if let Some(sysroot) = sysroot {
        helper_cmd.env("LEAN_SYSROOT", sysroot);
    }
    let helper_output = process::run(&mut helper_cmd, Some(&files_input))?;
    if !helper_output.status.success() {
        return Err(Error::target(format!(
            "{helper_cmd:?}: {}",
            String::from_utf8_lossy(&helper_output.stderr)
        )));
    }
    let info: ProjectInfo = serde_json::from_slice(&helper_output.stdout)?;
    let mut prepared = Vec::with_capacity(info.files.len());
    let mut registered_indices = Vec::new();
    let mut unregistered_indices = Vec::new();
    for metadata in info.files {
        let path = metadata
            .path
            .strip_prefix(root)
            .map_err(|_| Error::target("source outside project"))?
            .to_str()
            .ok_or_else(|| Error::parameter("source paths must be UTF-8"))?
            .replace('\\', "/");
        let bytes = std::fs::read(&metadata.path).map_err(|e| Error::io(&metadata.path, e))?;
        let source_sha256 = sha256(&bytes);
        let valid_utf8 = std::str::from_utf8(&bytes).is_ok();
        if !valid_utf8 {
            eprintln!("leanwake: cannot prepare {path}: source is not valid UTF-8");
        } else if metadata.registered {
            registered_indices.push(prepared.len());
        } else {
            unregistered_indices.push(prepared.len());
        }
        prepared.push(Prepared {
            metadata,
            path,
            setup: None,
            source_sha256,
        });
    }
    for chunk in registered_indices.chunks(QUERY_CHUNK_SIZE) {
        let targets: Vec<_> = chunk
            .iter()
            .map(|&idx| format!("+{}:setup", prepared[idx].metadata.module))
            .collect();
        let batch = if chunk.len() > 1 {
            let output = process::run(lake(root).args(["-J", "query"]).args(&targets), None)?;
            if output.status.success() {
                parse_json_stream(&output.stdout)
                    .ok()
                    .filter(|values| values.len() == chunk.len())
            } else {
                None
            }
        } else {
            None
        };
        if let Some(setups) = batch {
            for (&idx, setup) in chunk.iter().zip(setups) {
                prepared[idx].setup = Some(setup);
            }
        } else {
            for (&idx, target) in chunk.iter().zip(&targets) {
                let output = process::run(lake(root).args(["-J", "query", target]), None)?;
                if output.status.success() {
                    prepared[idx].setup = Some(serde_json::from_slice(&output.stdout)?);
                } else {
                    eprintln!(
                        "leanwake: cannot prepare {}: {}",
                        prepared[idx].path,
                        String::from_utf8_lossy(&output.stderr)
                    );
                }
            }
        }
    }
    for idx in unregistered_indices {
        let output = process::run(
            lake(root)
                .arg("setup-file")
                .arg(&prepared[idx].metadata.path),
            None,
        )?;
        if output.status.success() {
            let mut setup: Value = serde_json::from_slice(&output.stdout)?;
            setup["options"] = prepared[idx].metadata.options.clone();
            setup["name"] = json!(prepared[idx].metadata.module);
            prepared[idx].setup = Some(setup);
        } else {
            eprintln!(
                "leanwake: cannot prepare {}: {}",
                prepared[idx].path,
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
    let mut environment = info.environment;
    if let Some(sysroot) = sysroot {
        environment.insert("LEAN_SYSROOT".into(), sysroot.to_owned());
    }
    Ok((prepared, environment))
}

fn failed_file(file: &Prepared) -> File {
    File {
        path: file.path.clone(),
        module: file.metadata.module.clone(),
        source_sha256: file.source_sha256.clone(),
        has_errors: true,
        import_elapsed_ns: 0,
        commands: Vec::new(),
    }
}

fn check_envelope_versions(adapter: &Path, bytes: &[u8]) -> Result<()> {
    if let Ok(header) = serde_json::from_slice::<AdapterHeader>(bytes) {
        if let Some(protocol) = header.protocol_version
            && protocol != PROTOCOL_VERSION
        {
            return Err(Error::internal(format!(
                "adapter protocol mismatch for {}: adapter uses protocol {protocol}, host expects {PROTOCOL_VERSION}",
                adapter.display()
            )));
        }
        if let Some(version) = header.adapter_version
            && version != env!("CARGO_PKG_VERSION")
        {
            return Err(Error::internal(format!(
                "adapter version mismatch for {}: adapter is {version}, host is {}",
                adapter.display(),
                env!("CARGO_PKG_VERSION")
            )));
        }
    }
    Ok(())
}

struct MeasureContext<'a> {
    root: &'a Path,
    adapter: &'a Path,
    environment: &'a HashMap<String, String>,
    options: &'a Record,
    targets: Option<&'a Targets>,
}

fn measure(ctx: &MeasureContext<'_>, response_path: &Path, file: &Prepared) -> Result<File> {
    let Some(setup) = &file.setup else {
        return Ok(failed_file(file));
    };
    let starts = ctx
        .targets
        .map(|targets| {
            targets
                .get(&file.path)
                .ok_or_else(|| Error::internal(format!("no traced commands for {}", file.path)))
        })
        .transpose()?;
    let request = json!({
        "protocolVersion": PROTOCOL_VERSION,
        "responsePath": response_path,
        "path": file.path,
        "setup": setup,
        "weakArguments": file.metadata.weak_arguments,
        "arguments": file.metadata.arguments,
        "detail": ctx.options.detail.as_str(),
        "stepThresholdNs": ctx.options.step_threshold_ns,
        "captureThresholdMs": ctx.options.capture_threshold_ms,
        "traceStarts": starts,
    });
    let mut input = serde_json::to_vec(&request)?;
    input.push(b'\n');
    let finished = process::run_redirected(
        Command::new(ctx.adapter)
            .current_dir(ctx.root)
            .envs(ctx.environment),
        Some(&input),
        ctx.options
            .file_timeout_seconds
            .map(std::time::Duration::from_secs),
    )?;
    let output = finished.output;
    let response_bytes = std::fs::read(response_path).ok();
    let _ = std::fs::remove_file(response_path);
    if finished.timed_out {
        eprintln!(
            "leanwake: stopped {} after --file-timeout-seconds {}",
            file.path,
            ctx.options.file_timeout_seconds.unwrap_or_default()
        );
        return Ok(failed_file(file));
    }
    if let Some(bytes) = &response_bytes {
        check_envelope_versions(ctx.adapter, bytes)?;
    }
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("unsupported adapter protocol version") {
            return Err(Error::internal(format!(
                "adapter protocol mismatch for {}: {}",
                ctx.adapter.display(),
                stderr.trim()
            )));
        }
        if stderr.is_empty() {
            eprintln!(
                "leanwake: adapter failed for {}: {}",
                file.path, output.status
            );
        } else {
            eprintln!("leanwake: adapter failed for {}: {stderr}", file.path);
        }
        return Ok(failed_file(file));
    }
    if !process::DEBUG.load(Ordering::Relaxed) && !output.stderr.is_empty() {
        eprint!("{}", String::from_utf8_lossy(&output.stderr));
    }
    let Some(bytes) = response_bytes else {
        eprintln!("leanwake: missing adapter response for {}", file.path);
        return Ok(failed_file(file));
    };
    let response: AdapterResponse = match crate::json_io::read(&bytes) {
        Ok(response) => response,
        Err(e) => {
            eprintln!("leanwake: invalid adapter response for {}: {e}", file.path);
            return Ok(failed_file(file));
        }
    };
    if response.protocol_version != PROTOCOL_VERSION {
        return Err(Error::internal(format!(
            "adapter protocol mismatch for {}: adapter uses protocol {}, host expects {PROTOCOL_VERSION}",
            ctx.adapter.display(),
            response.protocol_version
        )));
    }
    if response.adapter_version != env!("CARGO_PKG_VERSION") {
        return Err(Error::internal(format!(
            "adapter version mismatch for {}: adapter is {}, host is {}",
            ctx.adapter.display(),
            response.adapter_version,
            env!("CARGO_PKG_VERSION")
        )));
    }
    let measured = response.file;
    if measured.path != file.path
        || measured.module != file.metadata.module
        || measured.source_sha256 != file.source_sha256
    {
        return Err(Error::target(format!(
            "source changed during measurement: {}",
            file.path
        )));
    }
    Ok(measured)
}

pub type Targets = BTreeMap<String, BTreeSet<(u64, u64)>>;

fn resolve_project_root(project_dir: &Path) -> Result<PathBuf> {
    let root = project_dir
        .canonicalize()
        .map_err(|e| Error::parameter(format!("--project-dir ({}): {e}", project_dir.display())))?;
    if !root.is_dir() {
        return Err(Error::parameter(format!(
            "--project-dir ({}): not a directory",
            project_dir.display()
        )));
    }
    let toolchain_path = root.join("lean-toolchain");
    let toolchain = std::fs::read_to_string(&toolchain_path)
        .map_err(|e| Error::target(format!("{}: {e}", toolchain_path.display())))?;
    if !supported_toolchain(&toolchain) {
        return Err(Error::target(format!(
            "{}: project must use leanprover/lean4:v4.35.0",
            toolchain_path.display()
        )));
    }
    Ok(root)
}

fn supported_toolchain(text: &str) -> bool {
    let name = text.trim();
    let release = name.strip_prefix("leanprover/lean4:").unwrap_or(name);
    release.strip_prefix('v').unwrap_or(release) == "4.35.0"
}

#[derive(Default)]
pub struct LeanMetadata {
    version: Option<String>,
    sysroot: Option<String>,
}

impl LeanMetadata {
    fn version(&mut self) -> Result<String> {
        if let Some(version) = &self.version {
            return Ok(version.clone());
        }
        let version = check_lean_version()?;
        self.version = Some(version.clone());
        Ok(version)
    }

    fn sysroot(&mut self) -> Result<Option<&str>> {
        if self.sysroot.is_none() {
            self.sysroot = lean_sysroot()?;
        }
        Ok(self.sysroot.as_deref())
    }
}

fn lean_sysroot() -> Result<Option<String>> {
    if std::env::var_os("LEAN_SYSROOT").is_some() {
        return Ok(None);
    }
    let prefix = String::from_utf8(process::checked(
        Command::new("lean").arg("--print-prefix"),
    )?)
    .map_err(|e| Error::internal(e.to_string()))?;
    let prefix = prefix.trim();
    if prefix.is_empty() {
        return Err(Error::internal("lean --print-prefix printed no sysroot"));
    }
    Ok(Some(prefix.to_owned()))
}

fn check_lean_version() -> Result<String> {
    let version = String::from_utf8(process::checked(Command::new("lean").arg("--version"))?)
        .map_err(|e| Error::internal(e.to_string()))?;
    let version = version.trim().to_owned();
    if !version.starts_with("Lean (version 4.35.0,") {
        return Err(Error::target(format!("unsupported toolchain: {version}")));
    }
    Ok(version)
}

fn run_workers<T: Send, F: Fn(usize) -> Result<T> + Sync>(
    count: usize,
    jobs: usize,
    task: F,
) -> Result<Vec<T>> {
    let next = AtomicUsize::new(0);
    let aborted = AtomicBool::new(false);
    let results = Mutex::new(Vec::with_capacity(count));
    let mut panicked = false;
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for _ in 0..jobs.min(count) {
            handles.push(scope.spawn(|| {
                loop {
                    if aborted.load(Ordering::Relaxed) {
                        break;
                    }
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    if index >= count {
                        break;
                    }
                    if aborted.load(Ordering::Relaxed) {
                        break;
                    }
                    let result = task(index);
                    if result.is_err() {
                        aborted.store(true, Ordering::Relaxed);
                    }
                    results
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .push((index, result));
                }
            }));
        }
        for handle in handles {
            if handle.join().is_err() {
                aborted.store(true, Ordering::Relaxed);
                panicked = true;
            }
        }
    });
    let mut results = results
        .into_inner()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    results.sort_by_key(|(index, _)| *index);
    for (_, result) in &results {
        if let Err(error) = result {
            return Err(Error {
                code: error.code,
                message: error.message.clone(),
            });
        }
    }
    if panicked {
        return Err(Error::internal("worker panicked"));
    }
    results.into_iter().map(|(_, result)| result).collect()
}

pub fn record(
    lean: &mut LeanMetadata,
    options: &Record,
    targets: Option<&Targets>,
) -> Result<Profile> {
    let root = resolve_project_root(&options.project_dir)?;
    let adapter_raw = PathBuf::from(std::env::var_os("LEANWAKE_ADAPTER").ok_or_else(|| {
        Error::internal(
            "LEANWAKE_ADAPTER is required; build native helpers with 'make -C native build' and export LEANWAKE_ADAPTER=/path/to/leanwake-adapter, or run via 'nix run'",
        )
    })?);
    let adapter = adapter_raw.canonicalize().map_err(|e| {
        Error::internal(format!("LEANWAKE_ADAPTER ({}): {e}", adapter_raw.display()))
    })?;
    let helper = adapter
        .parent()
        .ok_or_else(|| {
            Error::internal(format!(
                "LEANWAKE_ADAPTER ({}) has no parent directory",
                adapter.display()
            ))
        })?
        .join("leanwake-project");
    if !helper.is_file() {
        return Err(Error::internal(format!(
            "missing native helper {}: build native helpers with 'make -C native build' so leanwake-project sits next to leanwake-adapter",
            helper.display()
        )));
    }
    let version = lean.version()?;
    let (files, environment) = prepare(options, &root, &helper, lean.sysroot()?)?;
    let response_dir = ResponseDir::create()?;
    let ctx = MeasureContext {
        root: &root,
        adapter: &adapter,
        environment: &environment,
        options,
        targets,
    };
    let progress = std::io::stderr().is_terminal();
    let finished = AtomicUsize::new(0);
    let files = run_workers(files.len(), options.jobs, |index| {
        let response_path = response_dir.0.join(format!("response-{index}.json"));
        let measured = measure(&ctx, &response_path, &files[index])?;
        if progress {
            eprintln!(
                "leanwake: [{}/{}] {}",
                finished.fetch_add(1, Ordering::Relaxed) + 1,
                files.len(),
                measured.path
            );
        }
        Ok(measured)
    })?;
    Ok(Profile {
        schema_version: crate::model::SCHEMA_VERSION,
        tool: Tool {
            name: "leanwake".into(),
            version: env!("CARGO_PKG_VERSION").into(),
        },
        toolchain: version,
        conditions: Conditions {
            r#async: false,
            detail: options.detail,
        },
        files,
    })
}

pub fn validate_checkpoint(
    lean: &mut LeanMetadata,
    profile: &Profile,
    project_dir: &Path,
) -> Result<()> {
    let root = resolve_project_root(project_dir)?;
    let version = lean.version()?;
    if profile.toolchain != version {
        return Err(Error::target(
            "--profile: Toolchain differs from project Lean",
        ));
    }
    for file in &profile.files {
        if Path::new(&file.path).is_absolute() {
            return Err(Error::target(format!(
                "--profile: invalid source path {}",
                file.path
            )));
        }
        let path = root.join(&file.path);
        let mut selected = BTreeSet::new();
        visit(&root, &path, &mut selected, Selection::Checkpoint)?;
        if selected.len() != 1 {
            return Err(Error::target(format!(
                "--profile: invalid source path {}",
                file.path
            )));
        }
        let canonical = selected.into_iter().next().unwrap();
        let normalized = canonical
            .strip_prefix(&root)
            .ok()
            .and_then(|rel| rel.to_str())
            .map(|rel| rel.replace('\\', "/"));
        if normalized.as_deref() != Some(file.path.as_str()) {
            return Err(Error::target(format!(
                "--profile: invalid source path {}",
                file.path
            )));
        }
        let bytes = std::fs::read(&canonical)
            .map_err(|e| Error::target(format!("--profile: {}: {e}", canonical.display())))?;
        if sha256(&bytes) != file.source_sha256 {
            return Err(Error::target(format!(
                "--profile: source changed since recording: {}",
                file.path
            )));
        }
    }
    Ok(())
}

fn sha256(source: &[u8]) -> String {
    Sha256::digest(source)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    #[test]
    fn visit_filters_hidden_symlinks_fifos_and_enforces_boundaries() {
        let base = std::env::temp_dir().join(format!("leanwake-visit-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("project");
        std::fs::create_dir_all(root.join("Sub")).unwrap();
        std::fs::create_dir_all(root.join(".hidden")).unwrap();
        let root = root.canonicalize().unwrap();

        let good = root.join("Sub/Good.lean");
        std::fs::write(&good, "def x := 1\n").unwrap();
        std::fs::write(root.join("Sub/.Dot.lean"), "def y := 1\n").unwrap();
        std::fs::write(root.join(".hidden/Inside.lean"), "def z := 1\n").unwrap();
        std::fs::write(root.join("Sub/Note.txt"), "note\n").unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&good, root.join("Sub/Link.lean")).unwrap();
            let fifo = root.join("Sub/Pipe.lean");
            let c_fifo = CString::new(fifo.to_str().unwrap()).unwrap();
            assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);

            let mut selected = BTreeSet::new();
            visit(&root, &fifo, &mut selected, Selection::ExplicitPath).unwrap_err();
            assert_eq!(
                visit(&root, &fifo, &mut selected, Selection::ExplicitPath)
                    .unwrap_err()
                    .code,
                252
            );
        }

        let mut files = BTreeSet::new();
        visit(&root, &root, &mut files, Selection::ExplicitPath).unwrap();
        assert_eq!(files, BTreeSet::from([good.canonicalize().unwrap()]));

        assert_eq!(
            visit(
                &root,
                &root.join("../outside.lean"),
                &mut files,
                Selection::ExplicitPath
            )
            .unwrap_err()
            .code,
            252
        );
        assert_eq!(
            visit(
                &root,
                &root.join("../outside.lean"),
                &mut files,
                Selection::Checkpoint
            )
            .unwrap_err()
            .code,
            254
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn supported_toolchain_accepts_elan_spellings_of_the_pinned_release() {
        for text in [
            "leanprover/lean4:v4.35.0",
            "leanprover/lean4:4.35.0\n",
            "  v4.35.0\r\n",
            "4.35.0",
        ] {
            assert!(supported_toolchain(text), "{text:?}");
        }
        for text in [
            "",
            "leanprover/lean4:v4.35.1",
            "leanprover/lean4:v4.35.0-rc1",
            "leanprover/lean4-nightly:v4.35.0",
            "vv4.35.0",
            "stable",
        ] {
            assert!(!supported_toolchain(text), "{text:?}");
        }
    }

    #[test]
    fn run_workers_aborts_on_error_and_converts_panics_to_internal_error() {
        let executed = AtomicUsize::new(0);
        let err = run_workers(10, 1, |index| -> Result<usize> {
            executed.fetch_add(1, Ordering::Relaxed);
            if index == 0 {
                Err(Error::target("boom"))
            } else {
                Ok(index)
            }
        })
        .unwrap_err();
        assert_eq!(err.code, 254);
        assert_eq!(executed.load(Ordering::Relaxed), 1);

        let panic_err = run_workers(4, 2, |index| -> Result<usize> {
            if index == 1 {
                panic!("simulated worker panic");
            }
            Ok(index)
        })
        .unwrap_err();
        assert_eq!(panic_err.code, 255);
        assert!(panic_err.message.contains("worker panicked"));
    }
}
