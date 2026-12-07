//! `basemind index export` and `basemind index import`: carry one workspace's index, file map and
//! blobs to another data home ([`crate::index_archive`]).

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::Subcommand;

use crate::cli::render::render_json;
use crate::index_archive::{self, DEFAULT_MAX_IMPORT_BYTES, ExportOptions, ImportLimits, ImportOptions};
use crate::workspace_id::{GroupId, StoreIdentity, WorkspaceId};

/// Subcommands of `basemind index`.
#[derive(Subcommand, Debug)]
pub enum IndexCmd {
    /// Write this workspace's index, file map and blobs to an archive that seeds another (CLI only).
    #[command(after_long_help = crate::cli::help::INDEX_EXPORT)]
    Export {
        /// The archive to write; an existing file is replaced.
        dest: PathBuf,
        /// The workspace id to export, instead of the one `--root` derives.
        #[arg(long)]
        workspace_id: Option<String>,
        /// The repository group id to export, instead of the one `--root` derives.
        #[arg(long)]
        group_id: Option<String>,
        /// Leave the group's vector stores out of the archive.
        #[arg(long)]
        no_vectors: bool,
    },
    /// Read an archive written by `index export` into this data home (CLI only).
    #[command(after_long_help = crate::cli::help::INDEX_IMPORT)]
    Import {
        /// The archive to read.
        src: PathBuf,
        /// The most bytes to read from the archive.
        #[arg(long, default_value_t = DEFAULT_MAX_IMPORT_BYTES)]
        max_bytes: u64,
        /// The workspace id to attach the index to, instead of the one `--root` derives.
        #[arg(long)]
        workspace_id: Option<String>,
        /// The repository group id to attach the index to, instead of the one `--root` derives.
        #[arg(long)]
        group_id: Option<String>,
        /// Leave the vector payload out, also lifting the embedding-model check.
        #[arg(long)]
        no_vectors: bool,
    },
}

/// Run `basemind index`: offline, in this process, against the current data home.
pub fn run(cmd: &IndexCmd, root: &Path, view: &str, json: bool, out: &mut impl Write) -> Result<()> {
    let data = crate::data_root::DataRoot::current();
    match cmd {
        IndexCmd::Export {
            dest,
            workspace_id,
            group_id,
            no_vectors,
        } => {
            let identity = identity(root, workspace_id.as_deref(), group_id.as_deref())?;
            let options = ExportOptions {
                identity: &identity,
                view,
                include_vectors: !no_vectors,
                model_key: embedding_model_key(root),
            };
            let report = index_archive::export_archive(&data, dest, options)
                .with_context(|| format!("export the index to {}", dest.display()))?;
            if json {
                return render_json(
                    &serde_json::to_value(&report).context("serialize the export report")?,
                    out,
                );
            }
            writeln!(
                out,
                "exported {} blobs and {} index entries ({} bytes) to {}; {} unreferenced blobs left out; vectors {}",
                report.blobs,
                report.entries,
                report.bytes,
                dest.display(),
                report.skipped,
                if report.vectors { "included" } else { "excluded" }
            )
            .context("write the export report")
        }
        IndexCmd::Import {
            src,
            max_bytes,
            workspace_id,
            group_id,
            no_vectors,
        } => {
            // An import seeds a workspace into a directory of the caller's choosing, which need
            // not be a project yet, but it must exist: otherwise a typo is left behind as a
            // freshly created workspace directory. A full verdict is deliberately not run here:
            // it records an admission in the target data home, and an import into a fresh home is
            // exactly what must stay possible (`BASEMIND_ALLOW_ANY_ROOT` would otherwise make the
            // target look occupied).
            if !root.is_dir() {
                return Err(crate::cli::exit::CliExit::usage(
                    crate::config::root_guard::refusal_message(
                        root,
                        crate::config::root_guard::RootRefusal::Unresolvable,
                    ),
                ));
            }
            let identity = identity(root, workspace_id.as_deref(), group_id.as_deref())?;
            let model_key = embedding_model_key(root);
            let options = ImportOptions {
                workspace: identity.workspace.as_str(),
                group: identity.group.as_str(),
                view,
                model_key: &model_key,
                exclude_vectors: *no_vectors,
                limits: ImportLimits { max_bytes: *max_bytes },
            };
            let report = index_archive::import_archive(&data, src, options)
                .with_context(|| format!("import the index from {}", src.display()))?;
            if json {
                return render_json(
                    &serde_json::to_value(&report).context("serialize the import report")?,
                    out,
                );
            }
            writeln!(
                out,
                "imported {} blobs ({} bytes) and {} index entries; {} blobs already present; vectors {}",
                report.imported,
                report.bytes,
                report.entries,
                report.already_present,
                if report.vectors { "placed" } else { "left out" }
            )
            .context("write the import report")
        }
    }
}

/// The workspace and group identities to export or import, each derived from `root` unless supplied.
fn identity(root: &Path, workspace: Option<&str>, group: Option<&str>) -> Result<StoreIdentity> {
    let workspace = workspace.map(WorkspaceId::new).transpose()?;
    let group = group.map(GroupId::new).transpose()?;
    Ok(StoreIdentity::resolve(root, workspace, group))
}

/// The embedding model key the config at `root` selects: the xberg identity when the retrieval stack
/// is compiled in, the preset name otherwise.
fn embedding_model_key(root: &Path) -> String {
    let config = crate::config::load(root).unwrap_or_else(|_| crate::config::default_for_root(root));
    #[cfg(feature = "intelligence")]
    {
        crate::embeddings::model_key(&config.documents.embedding_preset).into_owned()
    }
    #[cfg(not(feature = "intelligence"))]
    {
        config.documents.embedding_preset.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_of_a_missing_archive_names_the_path() {
        let missing = std::env::temp_dir().join("basemind-no-such-archive.tar");
        let error = run(
            &IndexCmd::Import {
                src: missing.clone(),
                max_bytes: DEFAULT_MAX_IMPORT_BYTES,
                workspace_id: None,
                group_id: None,
                no_vectors: false,
            },
            Path::new("."),
            crate::store::VIEW_WORKING,
            false,
            &mut Vec::new(),
        )
        .expect_err("no archive");

        assert!(
            format!("{error:#}").contains(&missing.display().to_string()),
            "{error:#}"
        );
    }
}
