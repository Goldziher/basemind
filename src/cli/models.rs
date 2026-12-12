//! `basemind models`: list the models and trained data this build downloads and fetch them ahead of use, so a machine
//! that goes offline (or a CI image) starts with a warm model cache. Runs in this process and
//! reaches no index.

use std::io::Write;

use anyhow::{Context, Result};
use clap::Subcommand;

use crate::cli::exit::CliExit;
use crate::cli::render::render_json;
use crate::models::{ModelEntry, ModelError, ModelKind, Selection};

/// The `basemind models` subcommands.
#[derive(Subcommand, Debug)]
pub enum ModelsCmd {
    /// List the embedding presets, reranker presets and tokenizer this build can download.
    #[command(after_long_help = crate::cli::help::MODELS_LIST)]
    List,
    /// Download models into the model cache. With no flag, the models a default configuration
    /// uses.
    #[command(after_long_help = crate::cli::help::MODELS_PREFETCH)]
    Prefetch {
        /// Embedding preset to fetch; repeat for several.
        #[arg(long = "embedding")]
        embeddings: Vec<String>,
        /// Reranker preset to fetch; repeat for several.
        #[arg(long = "reranker")]
        rerankers: Vec<String>,
        /// Fetch the o200k tokenizer.
        #[arg(long)]
        tokenizer: bool,
        /// Tesseract language whose trained data to fetch, such as `eng`; repeat for several. The
        /// file goes to `BASEMIND_TESSDATA_DIR` when set.
        #[arg(long = "ocr")]
        ocr: Vec<String>,
    },
}

/// Run a `basemind models` subcommand, writing its result to `out`.
pub fn run(cmd: ModelsCmd, json: bool, out: &mut impl Write) -> Result<()> {
    match cmd {
        ModelsCmd::List => render(&crate::models::list(), json, out),
        ModelsCmd::Prefetch {
            embeddings,
            rerankers,
            tokenizer,
            ocr,
        } => {
            let requested = Selection {
                embeddings,
                rerankers,
                tokenizer,
                ocr,
            };
            let selection = if requested.is_empty() {
                Selection::defaults()
            } else {
                requested
            };
            let fetched = crate::models::prefetch(&selection, |entry| {
                if !json {
                    eprintln!("fetching {} {}", kind_label(entry.kind), entry.name);
                }
            })
            .map_err(refusal)?;
            render(&fetched, json, out)
        }
    }
}

/// A usage error for a name or build the user can change, a plain failure for a download or an
/// offline refusal.
fn refusal(error: ModelError) -> anyhow::Error {
    match error {
        ModelError::Fetch { .. } | ModelError::Offline { .. } => anyhow::Error::new(error),
        other => CliExit::usage(other.to_string()),
    }
}

fn kind_label(kind: ModelKind) -> &'static str {
    match kind {
        ModelKind::Embedding => "embedding",
        ModelKind::Reranker => "reranker",
        ModelKind::Tokenizer => "tokenizer",
        ModelKind::Ocr => "ocr",
    }
}

fn render(entries: &[ModelEntry], json: bool, out: &mut impl Write) -> Result<()> {
    if json {
        let value = serde_json::to_value(entries).context("serialize the model list")?;
        return render_json(&value, out);
    }
    for entry in entries {
        writeln!(
            out,
            "{}\t{}\t{}\t{}",
            kind_label(entry.kind),
            entry.name,
            entry.repo,
            entry.description
        )
        .context("write the model list")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_preset_is_a_usage_error() {
        let cmd = ModelsCmd::Prefetch {
            embeddings: vec!["no-such-preset".to_string()],
            rerankers: Vec::new(),
            tokenizer: false,
            ocr: Vec::new(),
        };
        let error = run(cmd, true, &mut Vec::new()).expect_err("refused");

        assert_eq!(crate::cli::exit::exit_code_for(&error), crate::cli::exit::USAGE);
    }

    #[test]
    fn an_unpinned_ocr_language_is_a_usage_error() {
        let cmd = ModelsCmd::Prefetch {
            embeddings: Vec::new(),
            rerankers: Vec::new(),
            tokenizer: false,
            ocr: vec!["no-such-language".to_string()],
        };
        let error = run(cmd, true, &mut Vec::new()).expect_err("refused");

        assert_eq!(crate::cli::exit::exit_code_for(&error), crate::cli::exit::USAGE);
    }

    #[test]
    fn the_json_list_is_an_array_of_entries() {
        let mut out = Vec::new();
        run(ModelsCmd::List, true, &mut out).expect("list");
        let value: serde_json::Value = serde_json::from_slice(&out).expect("json");

        assert!(value.is_array(), "{value}");
    }
}
