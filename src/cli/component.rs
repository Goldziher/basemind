//! `basemind component`: list, install, update, remove, doctor and prune the engine helpers of
//! ADR-0063.
//!
//! The commands run in this process and reach no index. `list`, `doctor` and `prune` never
//! download; only `install`, `update` and a scan that needs a component may. The embedded lock is
//! the trust root, so a component the lock does not list is refused before any network access.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::Subcommand;
use serde::Serialize;

use crate::cli::exit::CliExit;
use crate::cli::render::render_json;
use crate::components::host::{Supervisor, SupervisorOptions};
use crate::components::{InstallPolicy, Installed, Registry, RegistryError, RegistryOptions, Retain};

/// The `basemind component` subcommands.
#[derive(Subcommand, Debug)]
pub enum ComponentCmd {
    /// List every component the lock names, its state on this machine, and the grammars, models
    /// and Tesseract trained data that ship as data components.
    #[command(after_long_help = crate::cli::help::COMPONENT_LIST)]
    List,
    /// Download and verify one or more components into the cache. A name in the enabled set of
    /// this repository is installed with `--all-for-repo`.
    #[command(after_long_help = crate::cli::help::COMPONENT_INSTALL)]
    Install {
        /// Components to install (`resolver-python`, ...). Omit with `--all-for-repo`.
        names: Vec<String>,
        /// Refuse to download: only a cache or store copy is accepted.
        #[arg(long)]
        offline: bool,
        /// Install what this repository enables instead of naming components.
        #[arg(long)]
        all_for_repo: bool,
        /// Read a lock from this file instead of the embedded one (an air-gapped bundle or a
        /// mirror's `components.lock.json`).
        #[arg(long, value_name = "LOCK")]
        from: Option<PathBuf>,
    },
    /// Re-download the locked artifact of one or more installed components, replacing the cached
    /// copy.
    #[command(after_long_help = crate::cli::help::COMPONENT_UPDATE)]
    Update {
        /// Components to refresh. Omit to refresh every installed component.
        names: Vec<String>,
    },
    /// Remove a component from the writable cache. A copy in a read-only store is never touched.
    #[command(after_long_help = crate::cli::help::COMPONENT_REMOVE)]
    Remove {
        /// Components to remove.
        names: Vec<String>,
    },
    /// Verify, spawn and handshake one or more components without downloading anything.
    #[command(after_long_help = crate::cli::help::COMPONENT_DOCTOR)]
    Doctor {
        /// Components to check. Omit to check every component the lock names.
        names: Vec<String>,
    },
    /// Delete cached components the lock no longer references, or that were not used recently.
    #[command(after_long_help = crate::cli::help::COMPONENT_PRUNE)]
    Prune {
        /// Also delete objects not used in this many days. With no value, keeps everything the
        /// lock references and deletes only unreferenced objects.
        #[arg(long, value_name = "DAYS")]
        older_than_days: Option<u64>,
    },
    /// Write one file that carries the component archives, models, trained data and grammars a
    /// machine with no network needs.
    #[command(after_long_help = crate::cli::help::COMPONENT_BUNDLE)]
    Bundle {
        /// The bundle to write (a plain tar).
        #[arg(long, value_name = "FILE")]
        out: PathBuf,
        /// Target triple to carry; repeat for several. Defaults to this platform.
        #[arg(long = "triple", value_name = "TRIPLE")]
        triples: Vec<String>,
        /// Component to carry; repeat for several. Defaults to what this repository's
        /// `[components]` enables.
        #[arg(long = "components", value_name = "NAME")]
        components: Vec<String>,
        /// Carry every component the lock lists for the triples.
        #[arg(long)]
        all: bool,
        /// Carry the tree-sitter grammar libraries the core would otherwise download.
        #[arg(long)]
        with_grammars: bool,
        /// Embedding or reranker preset to carry; repeat for several.
        #[arg(long = "with-models", value_name = "PRESET")]
        with_models: Vec<String>,
        /// Tesseract language whose trained data to carry; repeat for several.
        #[arg(long = "with-tessdata", value_name = "LANG")]
        with_tessdata: Vec<String>,
        /// Read the lock from this file instead of the embedded one (a mirror's
        /// `components.lock.json`).
        #[arg(long, value_name = "LOCK")]
        from: Option<PathBuf>,
    },
}

/// Run a `basemind component` subcommand, writing its result to `out`.
pub fn run(cmd: ComponentCmd, json: bool, root: &Path, out: &mut impl Write) -> Result<()> {
    match cmd {
        ComponentCmd::List => {
            let rows = list(registry(None)?.as_deref())?;
            render_rows(&rows, json, out)
        }
        ComponentCmd::Install {
            names,
            offline,
            all_for_repo,
            from,
        } => {
            if let Some(path) = from.as_deref().filter(|path| looks_like_bundle(path)) {
                return install_bundle(path, &names, json, out);
            }
            if from.as_deref().is_some_and(compressed_bundle) {
                return Err(CliExit::usage(
                    "a bundle is a plain tar; unpack the gzip archive first (`gunzip <file>.tar.gz`)",
                ));
            }
            let names = if all_for_repo {
                enabled_for_repo(root, names)?
            } else if names.is_empty() {
                return Err(CliExit::usage("name a component, or pass --all-for-repo"));
            } else {
                names
            };
            let Some(registry) = registry_with(from.as_deref(), offline)? else {
                return Err(empty_lock());
            };
            let installed = install(&registry, &names)?;
            render_installed(&installed, json, out)
        }
        ComponentCmd::Update { names } => {
            let Some(registry) = registry(None)? else {
                return render_installed(&[], json, out).and_then(|()| {
                    if json {
                        Ok(())
                    } else {
                        writeln!(out, "no components installed").context("write the component list")
                    }
                });
            };
            let names = if names.is_empty() {
                installed_names(&registry)?
            } else {
                names
            };
            if names.is_empty() {
                render_installed(&[], json, out)?;
                if !json {
                    writeln!(out, "no components installed").context("write the component list")?;
                }
                return Ok(());
            }
            let installed = install(&registry, &names)?;
            render_installed(&installed, json, out)
        }
        ComponentCmd::Remove { names } => {
            let Some(registry) = registry(None)? else {
                render_removed(&[], json, out)?;
                return Ok(());
            };
            let removed = remove(&registry, &names)?;
            render_removed(&removed, json, out)
        }
        ComponentCmd::Doctor { names } => {
            let Some(registry) = registry(None)? else {
                render_rows(&Rows::of(Vec::new()), json, out)?;
                return Ok(());
            };
            let report = doctor(&registry, &names)?;
            render_rows(&report.rows, json, out)?;
            match report.failed {
                Some(reason) => Err(CliExit::with_code(crate::cli::exit::ERROR, reason)),
                None => Ok(()),
            }
        }
        ComponentCmd::Prune { older_than_days } => {
            let Some(registry) = registry(None)? else {
                render_removed(&[], json, out)?;
                return Ok(());
            };
            let mut retain = Retain::new().referenced_by_lock();
            if let Some(days) = older_than_days {
                retain = retain.used_within_days(days);
            }
            let removed = registry
                .prune(&retain)
                .map_err(refusal)?
                .into_iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>();
            render_removed(&removed, json, out)
        }
        ComponentCmd::Bundle {
            out: destination,
            triples,
            components,
            all,
            with_grammars,
            with_models,
            with_tessdata,
            from,
        } => {
            let Some(registry) = registry_with(from.as_deref(), false)? else {
                return Err(empty_lock());
            };
            if registry.components().is_empty() {
                return Err(empty_lock());
            }
            let triples = if triples.is_empty() {
                vec![crate::components::host_target().ok_or_else(|| {
                    CliExit::usage("this platform has no published component target; pass --triple explicitly")
                })?]
            } else {
                triples
            };
            let components = if all {
                registry.components().into_iter().map(str::to_owned).collect()
            } else if components.is_empty() {
                enabled_for_repo(root, components)?
            } else {
                components
            };
            let request = crate::components::bundle::Request {
                out: destination.clone(),
                triples,
                components,
                grammars: if with_grammars { Some(grammar_source()?) } else { None },
                models: models_for(&with_models)?,
                model_root: crate::components::bundle::model_cache_root(),
                tessdata: tessdata_for(&with_tessdata)?,
                tessdata_dir: crate::models::tessdata_dir(),
            };
            let built = crate::components::bundle::build(&registry, &request).map_err(bundle_refusal)?;
            render_built(&built, json, out)
        }
    }
}

/// Whether `path` names a bundle rather than a lock: a `.tar`, the one container `bundle` writes.
fn looks_like_bundle(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("tar"))
}

/// A gzip name where a plain tar is expected, so the refusal can say what to do.
fn compressed_bundle(path: &Path) -> bool {
    let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
    name.ends_with(".tar.gz") || name.ends_with(".tgz")
}

/// Install a bundle: everything is verified before the first write.
fn install_bundle(path: &Path, names: &[String], json: bool, out: &mut impl Write) -> Result<()> {
    let mut options = RegistryOptions::from_config();
    // A bundle is the offline path: even a `file://` mirror is not consulted, every byte comes from
    // the file the caller verified.
    options.offline = true;
    let trusted = crate::components::embedded_keys().map_err(refusal)?;
    if !trusted.is_empty() {
        options.trusted_keys = Some(trusted);
    }
    let target = crate::components::bundle::Target {
        registry: options,
        model_root: crate::components::bundle::model_cache_root(),
        tessdata_dir: crate::models::tessdata_dir(),
        grammar_dir: crate::lang::grammar_cache_dir(),
        pack_version: crate::grammar_pins::pack_version().map(str::to_owned),
    };
    let installed = crate::components::bundle::install(path, &target, names).map_err(bundle_refusal)?;
    if json {
        return render_json(
            &serde_json::to_value(&installed).context("serialize the bundle install")?,
            out,
        );
    }
    for component in &installed.components {
        writeln!(
            out,
            "{}\t{}\t{}\t{}",
            component.name, component.version, component.target, component.path
        )
        .context("write the installed components")?;
    }
    for file in &installed.files {
        writeln!(out, "{}\t{}\t{}", file.kind, file.name, file.path).context("write the data files")?;
    }
    for skipped in &installed.skipped {
        writeln!(out, "skipped (another platform)\t{skipped}").context("write the skipped components")?;
    }
    Ok(())
}

/// The grammar cache a `--with-grammars` bundle is built from.
fn grammar_source() -> Result<crate::components::bundle::GrammarSource> {
    let dir = crate::lang::grammar_cache_dir().ok_or_else(|| {
        CliExit::usage("this build resolves no grammar cache, so there are no grammar libraries to carry")
    })?;
    let pack_version = crate::grammar_pins::pack_version().ok_or_else(|| {
        CliExit::usage("the embedded grammar pin table does not parse, so the grammar version is unknown")
    })?;
    Ok(crate::components::bundle::GrammarSource {
        dir,
        pack_version: pack_version.to_owned(),
    })
}

/// The models `--with-models` names, as this build lists them.
fn models_for(names: &[String]) -> Result<Vec<crate::models::ModelEntry>> {
    let listed = crate::models::list();
    let mut models = Vec::new();
    for name in names {
        let entry = listed
            .iter()
            .find(|entry| &entry.name == name)
            .cloned()
            .ok_or_else(|| {
                CliExit::usage(format!(
                    "unknown model preset `{name}`; `basemind models list` shows the ones this build can fetch"
                ))
            })?;
        if !models
            .iter()
            .any(|model: &crate::models::ModelEntry| model.name == entry.name)
        {
            models.push(entry);
        }
    }
    Ok(models)
}

/// The trained data `--with-tessdata` names, as this build pins it.
fn tessdata_for(names: &[String]) -> Result<Vec<crate::models::TessdataPin>> {
    let pinned = crate::models::tessdata_pins();
    let mut pins = Vec::new();
    for name in names {
        let pin = pinned
            .iter()
            .find(|pin| &pin.language == name)
            .cloned()
            .ok_or_else(|| {
                let known: Vec<&str> = pinned.iter().map(|pin| pin.language.as_str()).collect();
                CliExit::usage(format!(
                    "no pinned trained data for `{name}`; this build pins {known:?} (a build without the \
                 `documents-ocr` tier pins none)"
                ))
            })?;
        if !pins
            .iter()
            .any(|kept: &crate::models::TessdataPin| kept.language == pin.language)
        {
            pins.push(pin);
        }
    }
    Ok(pins)
}

fn render_built(built: &crate::components::bundle::Built, json: bool, out: &mut impl Write) -> Result<()> {
    if json {
        return render_json(&serde_json::to_value(built).context("serialize the bundle")?, out);
    }
    writeln!(
        out,
        "{}\t{}\t{}",
        built.out.display(),
        built.bytes,
        built.manifest.entries.len()
    )
    .context("write the bundle summary")?;
    for entry in &built.manifest.entries {
        writeln!(
            out,
            "{}\t{}\t{}\t{}",
            entry.kind.label(),
            entry.name,
            entry.size,
            entry.path
        )
        .context("write the bundle entries")?;
    }
    Ok(())
}

/// The registry this build embeds, or a refusal that names why it cannot be read. `None` is the
/// bootstrap lock: this build publishes no components yet, and the read-only commands still work.
fn registry(from: Option<&Path>) -> Result<Option<Arc<Registry>>> {
    registry_with(from, false)
}

/// The registry over `from` (or the embedded lock), with `offline` forced on when asked.
fn registry_with(from: Option<&Path>, offline: bool) -> Result<Option<Arc<Registry>>> {
    let mut options = RegistryOptions::from_config();
    options.offline |= offline;
    match from {
        Some(path) => {
            let lock = std::fs::read_to_string(path)
                .with_context(|| format!("read the component lock at {}", path.display()))?;
            Registry::new(&lock, &options).map(Arc::new).map(Some).map_err(refusal)
        }
        None => Registry::embedded(&options)
            .map_err(refusal)
            .map(|registry| registry.map(Arc::new)),
    }
}

/// A bundle refusal that came from the registry keeps its usage/runtime class; anything else is a
/// runtime failure naming the entry.
fn bundle_refusal(error: crate::components::bundle::BundleError) -> anyhow::Error {
    match error {
        crate::components::bundle::BundleError::Registry(error) => refusal(error),
        other => anyhow::Error::new(other),
    }
}

fn empty_lock() -> anyhow::Error {
    CliExit::usage("this build embeds an empty component lock (no components are published yet)")
}

/// A listing row: one component plus the data rows for grammars, models and trained data.
#[derive(Debug, Serialize)]
struct Row {
    name: String,
    kind: &'static str,
    version: String,
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    root: Option<&'static str>,
    size_bytes: u64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    provides: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    command: Option<String>,
}

/// The versioned JSON envelope `list` and `doctor` emit.
#[derive(Debug, Serialize)]
struct Rows {
    schema_version: u32,
    components: Vec<Row>,
}

impl Rows {
    fn of(components: Vec<Row>) -> Self {
        Self {
            schema_version: 1,
            components,
        }
    }
}

/// One installed component, as the install and update commands report it.
#[derive(Debug, Serialize)]
struct InstalledRow {
    name: String,
    version: String,
    path: String,
    digest: String,
    from_store: bool,
}

fn list(registry: Option<&Registry>) -> Result<Rows> {
    let mut rows = Vec::new();
    if let Some(registry) = registry {
        let cached = registry.cached().map_err(refusal)?;
        for entry in registry.entries() {
            if entry.target != registry.target() {
                let current = registry
                    .entries()
                    .iter()
                    .any(|other| other.name == entry.name && other.target == registry.target());
                if current {
                    continue;
                }
                rows.push(Row {
                    name: entry.name,
                    kind: kind_of(&entry.provides),
                    version: entry.version,
                    state: "incompatible",
                    root: None,
                    size_bytes: entry.size,
                    provides: entry.provides,
                    command: None,
                });
                continue;
            }
            let status = registry.status(&entry.name).map_err(refusal)?;
            let size = cached
                .iter()
                .find(|object| object.component.as_deref() == Some(entry.name.as_str()))
                .map_or(entry.size, |object| object.size_bytes);
            rows.push(Row {
                name: entry.name,
                kind: kind_of(&entry.provides),
                version: entry.version,
                state: if status.corrupt.is_some() {
                    "corrupt"
                } else if status.installed {
                    "installed"
                } else {
                    "available"
                },
                root: status
                    .installed
                    .then_some(if status.from_store { "store" } else { "cache" }),
                size_bytes: size,
                provides: entry.provides,
                command: None,
            });
        }
    }
    rows.push(data_row("grammars", "basemind lang list", 0));
    rows.push(data_row("models", "basemind models list", 0));
    for pin in crate::models::tessdata_pins() {
        rows.push(data_row(
            format!("tessdata-{}", pin.language),
            format!("basemind models prefetch --ocr {}", pin.language),
            pin.size,
        ));
    }
    Ok(Rows::of(rows))
}

fn kind_of(provides: &[String]) -> &'static str {
    if provides.is_empty() { "data" } else { "helper" }
}

fn data_row(name: impl Into<String>, command: impl Into<String>, size_bytes: u64) -> Row {
    Row {
        name: name.into(),
        kind: "data",
        version: String::new(),
        state: "available",
        root: None,
        size_bytes,
        provides: Vec::new(),
        command: Some(command.into()),
    }
}

fn install(registry: &Registry, names: &[String]) -> Result<Vec<InstalledRow>> {
    let mut rows = Vec::with_capacity(names.len());
    for name in names {
        let installed = registry.install(name).map_err(refusal)?;
        rows.push(InstalledRow {
            name: installed.component,
            version: installed.version,
            path: installed.path.display().to_string(),
            digest: installed.digest,
            from_store: installed.from_store,
        });
    }
    Ok(rows)
}

fn remove(registry: &Registry, names: &[String]) -> Result<Vec<String>> {
    let mut removed = Vec::new();
    for name in names {
        for path in registry.remove(name).map_err(refusal)? {
            removed.push(path.display().to_string());
        }
    }
    Ok(removed)
}

fn installed_names(registry: &Registry) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for name in registry.components() {
        if registry.status(name).map_err(refusal)?.installed {
            names.push(name.to_owned());
        }
    }
    Ok(names)
}

/// The components this repository enables: its `[components] enable` names plus the components a
/// language in the repository asks for.
fn enabled_for_repo(root: &Path, named: Vec<String>) -> Result<Vec<String>> {
    if !named.is_empty() {
        return Ok(named);
    }
    let config = crate::config::load(root).unwrap_or_else(|_| crate::config::ConfigV1::with_defaults());
    let mut names = config.components.enable.clone();
    if has_extension(root, &["py", "pyi"]) {
        names.push("resolver-python".to_owned());
    }
    if config.code_intel.rust_resolver == crate::config::RustResolver::RustAnalyzer {
        names.push("resolver-rust".to_owned());
    }
    names.retain(|name| config.components.allows(name));
    names.sort();
    names.dedup();
    if names.is_empty() {
        return Err(CliExit::usage(
            "no component is enabled for this repository; name one, or list it under [components] enable",
        ));
    }
    Ok(names)
}

/// Repositories whose tree is never part of the language question.
const SKIPPED_DIRS: [&str; 4] = [".git", ".basemind", "target", "node_modules"];

/// Whether any file under `root` carries one of `extensions`. A cheap question about languages,
/// not an index: the walk stops at the first match.
fn has_extension(root: &Path, extensions: &[&str]) -> bool {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if !SKIPPED_DIRS.iter().any(|skipped| name == *skipped) {
                    stack.push(path);
                }
            } else if path
                .extension()
                .is_some_and(|ext| extensions.iter().any(|known| ext == *known))
            {
                return true;
            }
        }
    }
    false
}

/// What `doctor` checked: one row per component, and the first failure when any is unhealthy.
struct DoctorReport {
    rows: Rows,
    failed: Option<String>,
}

fn doctor(registry: &Arc<Registry>, names: &[String]) -> Result<DoctorReport> {
    let names: Vec<String> = if names.is_empty() {
        registry
            .entries()
            .iter()
            .filter(|entry| entry.target == registry.target())
            .map(|entry| entry.name.clone())
            .collect()
    } else {
        names.to_vec()
    };
    let mut rows = Vec::new();
    let mut failed = None;
    for name in names {
        let status = registry.status(&name).map_err(refusal)?;
        if !status.installed {
            let detail = status.corrupt.unwrap_or_else(|| "not installed".to_owned());
            rows.push(Row {
                name: name.clone(),
                kind: "helper",
                version: status.version,
                state: "missing",
                root: None,
                size_bytes: 0,
                provides: Vec::new(),
                command: None,
            });
            failed.get_or_insert(format!("component `{name}` is unusable: {detail}"));
            continue;
        }
        let installed = registry.verify(&name).map_err(refusal)?;
        match probe(registry, &installed) {
            Ok(()) => rows.push(Row {
                name: name.clone(),
                kind: "helper",
                version: status.version,
                state: "installed",
                root: Some(if status.from_store { "store" } else { "cache" }),
                size_bytes: 0,
                provides: Vec::new(),
                command: None,
            }),
            Err(reason) => {
                failed.get_or_insert(reason);
                rows.push(Row {
                    name: name.clone(),
                    kind: "helper",
                    version: status.version,
                    state: "corrupt",
                    root: Some(if status.from_store { "store" } else { "cache" }),
                    size_bytes: 0,
                    provides: Vec::new(),
                    command: None,
                });
            }
        }
    }
    Ok(DoctorReport {
        rows: Rows::of(rows),
        failed,
    })
}

/// Spawn `installed` through a supervisor that may not download, so the handshake and the identity
/// check run. `Err` carries the reason the component did not come up.
fn probe(registry: &Arc<Registry>, installed: &Installed) -> std::result::Result<(), String> {
    let mut options = SupervisorOptions::new(installed.path.clone());
    options.install = InstallPolicy::Never;
    let supervisor = Supervisor::new(Arc::clone(registry), options);
    supervisor
        .probe(&installed.component)
        .map_err(|error| format!("component `{}` did not start: {error}", installed.component))
}

fn render_rows(rows: &Rows, json: bool, out: &mut impl Write) -> Result<()> {
    if json {
        return render_json(
            &serde_json::to_value(rows).context("serialize the component list")?,
            out,
        );
    }
    for row in &rows.components {
        let provides = row.provides.join(",");
        writeln!(
            out,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}",
            row.name,
            row.kind,
            row.version,
            row.state,
            row.root.unwrap_or("-"),
            row.size_bytes,
            row.command.as_deref().unwrap_or(&provides)
        )
        .context("write the component list")?;
    }
    Ok(())
}

fn render_installed(rows: &[InstalledRow], json: bool, out: &mut impl Write) -> Result<()> {
    if json {
        return render_json(
            &serde_json::to_value(rows).context("serialize the installed components")?,
            out,
        );
    }
    for row in rows {
        writeln!(
            out,
            "{}\t{}\t{}\t{}",
            row.name,
            row.version,
            if row.from_store { "store" } else { "cache" },
            row.path
        )
        .context("write the installed components")?;
    }
    Ok(())
}

fn render_removed(paths: &[String], json: bool, out: &mut impl Write) -> Result<()> {
    if json {
        return render_json(
            &serde_json::to_value(paths).context("serialize the removed paths")?,
            out,
        );
    }
    if paths.is_empty() {
        writeln!(out, "nothing to remove").context("write the removal report")?;
    }
    for path in paths {
        writeln!(out, "{path}").context("write the removed paths")?;
    }
    Ok(())
}

/// A registry refusal: a name or state the caller can fix is a usage error, a download and I/O
/// failure is a runtime one.
fn refusal(error: RegistryError) -> anyhow::Error {
    match error {
        RegistryError::Unknown { .. } | RegistryError::NotInstalled { .. } | RegistryError::NoArtifact { .. } => {
            CliExit::usage(error.to_string())
        }
        other => anyhow::Error::new(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_reject_an_empty_install_without_all_for_repo() {
        let error = run(
            ComponentCmd::Install {
                names: Vec::new(),
                offline: true,
                all_for_repo: false,
                from: None,
            },
            true,
            Path::new("."),
            &mut Vec::new(),
        )
        .expect_err("nothing named");
        assert!(error.to_string().contains("--all-for-repo"));
    }

    #[test]
    fn should_enable_the_rust_component_for_a_repository_that_chose_rust_analyzer() {
        let dir = tempfile::tempdir().expect("a temp dir");
        std::fs::write(
            dir.path().join("basemind.toml"),
            "\"$schema\" = \"v1\"\n[code_intel]\nrust_resolver = \"rust-analyzer\"\n",
        )
        .expect("basemind.toml");
        let names = enabled_for_repo(dir.path(), Vec::new()).expect("a component is enabled");
        assert_eq!(names, ["resolver-rust"]);
    }

    #[test]
    fn should_not_enable_the_rust_component_by_default() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let error = enabled_for_repo(dir.path(), Vec::new()).expect_err("nothing is enabled");
        assert!(error.to_string().contains("no component is enabled"), "{error}");
    }

    #[test]
    fn should_point_a_grammar_and_model_row_at_their_commands() {
        let grammar = data_row("grammars", "basemind lang list", 0);
        assert_eq!(grammar.kind, "data");
        assert_eq!(grammar.command.as_deref(), Some("basemind lang list"));
        assert_eq!(grammar.version, "");
    }

    #[test]
    fn should_list_each_pinned_tessdata_language_as_a_data_row() {
        let rows = list(None).expect("the bootstrap lock lists no components");
        for pin in crate::models::tessdata_pins() {
            let name = format!("tessdata-{}", pin.language);
            let row = rows
                .components
                .iter()
                .find(|row| row.name == name)
                .unwrap_or_else(|| panic!("no row for {name}"));
            assert_eq!(row.kind, "data");
            assert_eq!(row.size_bytes, pin.size);
            assert_eq!(
                row.command.as_deref(),
                Some(format!("basemind models prefetch --ocr {}", pin.language).as_str())
            );
        }
    }

    #[test]
    fn should_name_a_component_a_helper_only_when_it_provides_a_contract() {
        assert_eq!(kind_of(&[]), "data");
        assert_eq!(kind_of(&["resolve.module".to_owned()]), "helper");
    }

    #[test]
    fn should_list_the_data_rows_of_an_empty_lock() {
        let rows = list(None).expect("the bootstrap lock lists no components");
        let names: Vec<&str> = rows.components.iter().map(|row| row.name.as_str()).collect();
        let mut expected = vec!["grammars".to_string(), "models".to_string()];
        expected.extend(
            crate::models::tessdata_pins()
                .into_iter()
                .map(|pin| format!("tessdata-{}", pin.language)),
        );
        assert_eq!(names, expected);
        assert_eq!(rows.schema_version, 1);
    }

    #[test]
    fn should_find_a_python_file_by_extension() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("pkg")).unwrap();
        std::fs::write(dir.path().join("pkg").join("mod.py"), "x = 1\n").unwrap();
        assert!(has_extension(dir.path(), &["py", "pyi"]));
        assert!(!has_extension(dir.path(), &["rs"]));
    }

    #[test]
    fn should_skip_vendored_trees_when_detecting_a_language() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("node_modules").join("pkg")).unwrap();
        std::fs::write(dir.path().join("node_modules").join("pkg").join("mod.py"), "").unwrap();
        assert!(!has_extension(dir.path(), &["py"]));
    }
}
