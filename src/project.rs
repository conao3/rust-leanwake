use crate::cli::Record;
use crate::error::{Error, Result};
use crate::model::{Conditions, File, Profile, Tool};
use crate::process;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering},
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

fn visit(root: &Path, path: &Path, files: &mut BTreeSet<PathBuf>) -> Result<()> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| Error::parameter("--paths must stay inside --project-dir"))?;
    let mut cursor = root.to_path_buf();
    for part in relative.components() {
        match part {
            std::path::Component::Normal(name) => {
                if name.to_string_lossy().starts_with('.') {
                    return Ok(());
                }
                cursor.push(name);
            }
            std::path::Component::ParentDir => {
                if cursor == root {
                    return Err(Error::parameter("--paths must stay inside --project-dir"));
                }
                cursor.pop();
            }
            std::path::Component::CurDir => continue,
            _ => return Err(Error::parameter("invalid source path")),
        }
        if std::fs::symlink_metadata(&cursor)
            .map_err(|e| Error::parameter(format!("{}: {e}", cursor.display())))?
            .file_type()
            .is_symlink()
        {
            return Ok(());
        }
    }
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| Error::parameter(format!("{}: {e}", path.display())))?;
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    let absolute = path.canonicalize().map_err(|e| Error::io(path, e))?;
    if !absolute.starts_with(root) {
        return Err(Error::parameter("--paths must stay inside --project-dir"));
    }
    if meta.is_dir() {
        for entry in std::fs::read_dir(path).map_err(|e| Error::io(path, e))? {
            let entry = entry.map_err(|e| Error::io(path, e))?;
            if !entry.file_name().to_string_lossy().starts_with('.') {
                visit(root, &entry.path(), files)?;
            }
        }
    } else if meta.is_file() && path.extension().is_some_and(|x| x == "lean") {
        files.insert(absolute);
    }
    Ok(())
}

fn prepare(
    options: &Record,
    root: &Path,
    helper: &Path,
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
                    visit(root, &path, &mut files)?;
                }
            }
        }
    } else {
        for path in &options.paths {
            visit(root, &root.join(path), &mut files)?;
        }
    }
    if files.is_empty() {
        return Err(Error::parameter("no Lean source files selected"));
    }
    let files_input = serde_json::to_vec(&files)?;
    let mut helper_cmd = lake(root);
    helper_cmd.arg("env").arg(helper);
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
    Ok((prepared, info.environment))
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
    let output = process::run_redirected(
        Command::new(ctx.adapter)
            .current_dir(ctx.root)
            .envs(ctx.environment),
        Some(&input),
    )?;
    let response_bytes = std::fs::read(response_path).ok();
    let _ = std::fs::remove_file(response_path);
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

pub type Targets = BTreeMap<String, Vec<(u64, u64)>>;

pub fn record(options: &Record, targets: Option<&Targets>) -> Result<Profile> {
    let root = options.project_dir.canonicalize().map_err(|e| {
        Error::parameter(format!(
            "--project-dir ({}): {e}",
            options.project_dir.display()
        ))
    })?;
    let toolchain_path = root.join("lean-toolchain");
    let toolchain = std::fs::read_to_string(&toolchain_path)
        .map_err(|e| Error::target(format!("{}: {e}", toolchain_path.display())))?;
    if toolchain.trim() != "leanprover/lean4:v4.35.0" {
        return Err(Error::target("project must use leanprover/lean4:v4.35.0"));
    }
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
    let version = String::from_utf8(process::checked(Command::new("lean").arg("--version"))?)
        .map_err(|e| Error::internal(e.to_string()))?;
    if !version.starts_with("Lean (version 4.35.0,") {
        return Err(Error::target(format!("unsupported toolchain: {version}")));
    }
    let (files, environment) = prepare(options, &root, &helper)?;
    let response_dir = ResponseDir::create()?;
    let ctx = MeasureContext {
        root: &root,
        adapter: &adapter,
        environment: &environment,
        options,
        targets,
    };
    let next = AtomicUsize::new(0);
    let results = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..options.jobs.min(files.len()) {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(file) = files.get(index) else {
                        break;
                    };
                    let response_path = response_dir.0.join(format!("response-{index}.json"));
                    let result = measure(&ctx, &response_path, file);
                    results.lock().unwrap().push((index, result));
                }
            });
        }
    });
    let mut results = results
        .into_inner()
        .map_err(|_| Error::internal("worker panicked"))?;
    results.sort_by_key(|(index, _)| *index);
    let files = results
        .into_iter()
        .map(|(_, result)| result)
        .collect::<Result<Vec<_>>>()?;
    Ok(Profile {
        schema_version: crate::model::SCHEMA_VERSION,
        tool: Tool {
            name: "leanwake".into(),
            version: env!("CARGO_PKG_VERSION").into(),
        },
        toolchain: version.trim().into(),
        conditions: Conditions {
            r#async: false,
            detail: options.detail.as_str().into(),
        },
        files,
    })
}

pub fn validate_checkpoint(profile: &Profile, project_dir: &Path) -> Result<()> {
    let root = project_dir
        .canonicalize()
        .map_err(|e| Error::io(project_dir, e))?;
    let toolchain_path = root.join("lean-toolchain");
    let toolchain =
        std::fs::read_to_string(&toolchain_path).map_err(|e| Error::io(&toolchain_path, e))?;
    if toolchain.trim() != "leanprover/lean4:v4.35.0" {
        return Err(Error::target("project must use leanprover/lean4:v4.35.0"));
    }
    let version = String::from_utf8(process::checked(Command::new("lean").arg("--version"))?)
        .map_err(|e| Error::internal(e.to_string()))?;
    if !version.starts_with("Lean (version 4.35.0,") || profile.toolchain != version.trim() {
        return Err(Error::target(
            "--profile: Toolchain differs from project Lean",
        ));
    }
    for file in &profile.files {
        let path = root.join(&file.path);
        let mut selected = BTreeSet::new();
        visit(&root, &path, &mut selected)?;
        if selected.len() != 1
            || !selected.contains(&path.canonicalize().map_err(|e| Error::io(&path, e))?)
        {
            return Err(Error::target(format!(
                "--profile: invalid source path {}",
                file.path
            )));
        }
        let bytes = std::fs::read(&path).map_err(|e| Error::io(&path, e))?;
        if sha256(&bytes) != file.source_sha256 {
            return Err(Error::target(format!(
                "source changed since recording: {}",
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
