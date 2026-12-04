//! `basemind index export` and `basemind index import`: carry the blob store of one data home to
//! another ([`crate::index_archive`]).

use std::io::Write;
use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::Subcommand;

use crate::cli::render::render_json;
use crate::index_archive::{self, DEFAULT_MAX_IMPORT_BYTES, ImportLimits};

/// Subcommands of `basemind index`.
#[derive(Subcommand, Debug)]
pub enum IndexCmd {
    /// Write the blobs of this data home to an archive that seeds another (CLI only).
    #[command(after_long_help = crate::cli::help::INDEX_EXPORT)]
    Export {
        /// The archive to write; an existing file is replaced.
        dest: PathBuf,
    },
    /// Read an archive written by `index export` into this data home (CLI only).
    #[command(after_long_help = crate::cli::help::INDEX_IMPORT)]
    Import {
        /// The archive to read.
        src: PathBuf,
        /// The most blob bytes to read from the archive.
        #[arg(long, default_value_t = DEFAULT_MAX_IMPORT_BYTES)]
        max_bytes: u64,
    },
}

/// Run `basemind index`: offline, in this process, against the current data home.
pub fn run(cmd: &IndexCmd, json: bool, out: &mut impl Write) -> Result<()> {
    let data = crate::data_root::DataRoot::current();
    match cmd {
        IndexCmd::Export { dest } => {
            let report = index_archive::export_archive(&data, dest)
                .with_context(|| format!("export the index to {}", dest.display()))?;
            if json {
                return render_json(
                    &serde_json::to_value(&report).context("serialize the export report")?,
                    out,
                );
            }
            writeln!(
                out,
                "exported {} blobs ({} bytes) to {}; {} files of the namespace left out",
                report.blobs,
                report.bytes,
                dest.display(),
                report.skipped
            )
            .context("write the export report")
        }
        IndexCmd::Import { src, max_bytes } => {
            let limits = ImportLimits { max_bytes: *max_bytes };
            let report = index_archive::import_archive(&data, src, limits)
                .with_context(|| format!("import the index from {}", src.display()))?;
            if json {
                return render_json(
                    &serde_json::to_value(&report).context("serialize the import report")?,
                    out,
                );
            }
            writeln!(
                out,
                "imported {} blobs ({} bytes); {} already present",
                report.imported, report.bytes, report.already_present
            )
            .context("write the import report")
        }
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
            },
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
