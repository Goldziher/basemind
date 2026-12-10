//! Colored, colorblind-safe rendering for scan/watch reports.
//!
//! Every line carries a symbol AND a label so color is decoration, not the
//! information channel — users with color-vision differences read the same
//! signal as everyone else.
//!
//! Auto-disables ANSI on non-TTY stdout and when `NO_COLOR` is set.

use std::collections::BTreeMap;
use std::io::{BufWriter, IsTerminal, Write};
use std::path::Path;

use anstream::AutoStream;
use anstyle::{AnsiColor, Color, Reset, Style};

use crate::lang::BootstrapSummary;
use crate::scan_phase_peaks::PhasePeak;
use crate::scanner::{FileResult, FileStatus, ScanObserver, ScanStats};
use crate::sysres::human_bytes;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verbosity {
    Quiet,
    Default,
    Verbose,
}

impl Verbosity {
    pub fn from_flags(quiet: bool, verbose: bool) -> Self {
        match (quiet, verbose) {
            (true, _) => Verbosity::Quiet,
            (_, true) => Verbosity::Verbose,
            _ => Verbosity::Default,
        }
    }
}

/// Stdout writer that auto-handles TTY detection + NO_COLOR.
/// `force_off=true` strips ANSI regardless of TTY state (for `--no-color`).
pub fn stdout(force_off: bool) -> AutoStream<std::io::Stdout> {
    if force_off {
        AutoStream::never(std::io::stdout())
    } else {
        AutoStream::auto(std::io::stdout())
    }
}

const COL_PATH: usize = 8;

/// Buffer between the scan's per-file lines and stdout. Off a terminal the lines are written in
/// blocks (flushed at each batch and at the end) instead of one locked write per line.
const OUT_BUFFER_BYTES: usize = 64 * 1024;

/// Per-grammar tally of files that parsed with errors, so a grammar with gaps produces one summary
/// line instead of one `warn` line per file.
#[derive(Debug, Default)]
pub struct WarnTally {
    by_grammar: BTreeMap<&'static str, (usize, u64)>,
}

impl WarnTally {
    /// Fold in `res` when it is a partial-map warning. Returns true when it was absorbed.
    pub fn absorb(&mut self, res: &FileResult) -> bool {
        let FileStatus::Updated {
            had_errors: true,
            error_count,
            ..
        } = &res.status
        else {
            return false;
        };
        let grammar = crate::lang::detect(Path::new(&res.path)).unwrap_or("unknown");
        let entry = self.by_grammar.entry(grammar).or_default();
        entry.0 += 1;
        entry.1 += u64::from(*error_count);
        true
    }

    /// One line per grammar: `<grammar>: N files, M parse errors`.
    pub fn summary_lines(&self) -> Vec<String> {
        self.by_grammar
            .iter()
            .map(|(grammar, (files, errors))| {
                format!(
                    "{grammar}: {files} file{fs}, {errors} parse error{es}",
                    fs = if *files == 1 { "" } else { "s" },
                    es = if *errors == 1 { "" } else { "s" },
                )
            })
            .collect()
    }

    /// Print the summary lines (a no-op when nothing was absorbed) and reset the tally.
    pub fn flush(&mut self, w: &mut impl Write) {
        let style = Style::new().fg_color(Some(Color::Ansi(AnsiColor::Yellow))).render();
        let reset = Reset.render();
        let dim = Style::new().dimmed().render();
        for line in self.summary_lines() {
            let _ = writeln!(
                w,
                "{style}⚠ warn {reset} {line} {dim}(partial maps; -v lists each file){reset}"
            );
        }
        self.by_grammar.clear();
    }
}

/// Print one file's line, or fold a parse-error warning into `tally` unless `-v` asked for every line.
fn render_or_tally(w: &mut impl Write, tally: &mut WarnTally, res: &FileResult, verbosity: Verbosity) {
    if verbosity == Verbosity::Default && tally.absorb(res) {
        return;
    }
    render_file(w, res, verbosity);
}

/// Print the per-file lines of an already-collected result set (no summary). Used by the watcher,
/// which renders a batch after the fact. Parse-error warnings collapse into one line per grammar
/// unless `-v`.
pub fn render_files(w: &mut impl Write, results: &[FileResult], verbosity: Verbosity) {
    let mut tally = WarnTally::default();
    for r in results {
        render_or_tally(w, &mut tally, r, verbosity);
    }
    tally.flush(w);
}

/// A [`ScanObserver`] that prints each file's line the moment the scan absorbs it.
///
/// This is why the CLI no longer needs `ScanReport.results`: it owns its own stdout stream, so it
/// never has to be handed a `Vec` of every file in the repo just to print one line per file. The
/// summary is still rendered by the caller from `report.stats` once the scan returns. Parse-error
/// warnings are tallied per grammar and printed by [`finish`](Self::finish) unless `-v`.
pub struct ScanLineObserver<W: Write = AutoStream<std::io::Stdout>> {
    out: BufWriter<W>,
    verbosity: Verbosity,
    tally: WarnTally,
    interactive: bool,
}

impl ScanLineObserver {
    /// `force_off` mirrors [`stdout`]'s `--no-color` flag.
    pub fn new(force_off: bool, verbosity: Verbosity) -> Self {
        Self::with_writer(stdout(force_off), verbosity, std::io::stdout().is_terminal())
    }
}

impl<W: Write> ScanLineObserver<W> {
    /// Observer writing to `out`; `interactive` flushes after every line instead of every batch.
    pub fn with_writer(out: W, verbosity: Verbosity, interactive: bool) -> Self {
        Self {
            out: BufWriter::with_capacity(OUT_BUFFER_BYTES, out),
            verbosity,
            tally: WarnTally::default(),
            interactive,
        }
    }

    /// Print the per-grammar warning summary. Call once the scan has returned.
    pub fn finish(&mut self) {
        self.tally.flush(&mut self.out);
        let _ = self.out.flush();
    }
}

impl<W: Write> ScanObserver for ScanLineObserver<W> {
    fn on_file(&mut self, result: FileResult) {
        render_or_tally(&mut self.out, &mut self.tally, &result, self.verbosity);
        if self.interactive {
            let _ = self.out.flush();
        }
    }

    fn on_batch(&mut self, _live_results: usize) {
        let _ = self.out.flush();
    }
}

pub fn render_file(w: &mut impl Write, res: &FileResult, verbosity: Verbosity) {
    let Some(line) = format_line(res, verbosity) else {
        return;
    };
    let _ = writeln!(w, "{line}");
}

/// `updated` followed by how many of those updates reused an existing extraction. The reused count
/// is a subset of `updated`, so it is shown inside it, and only when there is one.
fn updated_with_reused(updated: &str, reused: usize) -> String {
    if reused == 0 {
        return updated.to_string();
    }
    format!("{updated} ({reused} reused)")
}

pub fn render_summary(w: &mut impl Write, stats: &ScanStats, verbosity: Verbosity) {
    if verbosity == Verbosity::Quiet
        && stats.read_failed == 0
        && stats.extract_failed == 0
        && stats.updated_with_warnings == 0
    {
        return;
    }
    let style_label = Style::new().dimmed();
    let style_zero = Style::new().dimmed();
    let style_ok = Style::new().fg_color(Some(Color::Ansi(AnsiColor::Green)));
    let style_warn = Style::new().fg_color(Some(Color::Ansi(AnsiColor::Yellow)));
    let style_fail = Style::new().fg_color(Some(Color::Ansi(AnsiColor::Red)));

    let pair = |label: &str, n: usize, important: Style| -> String {
        let s = if n == 0 { style_zero } else { important };
        format!(
            "{label_style}{label}{label_off} {n_style}{n}{n_off}",
            label_style = style_label.render(),
            label_off = Reset.render(),
            label = label,
            n_style = s.render(),
            n_off = Reset.render(),
            n = n,
        )
    };

    let line = format!(
        "{scanned}  {updated}  {warn}  {unchanged}  {failed}  {skipped}  {removed}",
        scanned = pair("scanned", stats.scanned, Style::new()),
        updated = updated_with_reused(&pair("updated", stats.updated, style_ok), stats.reused_extraction),
        warn = pair("warn", stats.updated_with_warnings, style_warn),
        unchanged = pair("unchanged", stats.skipped_unchanged, Style::new()),
        failed = pair("failed", stats.read_failed + stats.extract_failed, style_fail),
        skipped = pair(
            "skipped",
            stats.skipped_too_large + stats.skipped_no_lang + stats.skipped_binary,
            Style::new(),
        ),
        removed = pair("removed", stats.removed, style_warn),
    );
    let _ = writeln!(w, "{line}");
    if stats.docs_indexed > 0 {
        let docs_line = pair("docs_indexed", stats.docs_indexed, style_ok);
        let _ = writeln!(w, "{docs_line}");
    }
    if stats.docs_degraded > 0 || stats.doc_timeouts > 0 {
        let _ = writeln!(
            w,
            "{degraded}  {timeouts} (large text documents use linear chunking; see [documents] markdown_chunk_max_bytes)",
            degraded = pair("docs_degraded", stats.docs_degraded, style_warn),
            timeouts = pair("doc_timeouts", stats.doc_timeouts, style_fail),
        );
    }
    if stats.docs_text_fallback > 0 {
        let _ = writeln!(
            w,
            "{fallback} (of docs_degraded: structured extraction failed, so the file was read as plain text)",
            fallback = pair("docs_text_fallback", stats.docs_text_fallback, style_warn),
        );
    }
    if stats.docs_over_chunk_cap > 0 {
        let _ = writeln!(
            w,
            "{cut} (not embedded, found by keyword only; see [documents] max_chunks_per_document)",
            cut = pair("docs_over_chunk_cap", stats.docs_over_chunk_cap, style_warn),
        );
    }
    if stats.docs_tombstoned > 0 || stats.docs_deferred > 0 || stats.abandoned_extractions > 0 {
        let _ = writeln!(
            w,
            "{tombstoned}  {deferred}  {abandoned} (see [documents] phase_budget_secs, max_abandoned_extractions)",
            tombstoned = pair("docs_tombstoned", stats.docs_tombstoned, style_warn),
            deferred = pair("docs_deferred", stats.docs_deferred, style_warn),
            abandoned = pair("abandoned_extractions", stats.abandoned_extractions, style_warn),
        );
    }
    if stats.tier_migrated > 0 || stats.refreshed_extraction > 0 {
        let _ = writeln!(
            w,
            "{migrated}  {refreshed}",
            migrated = pair("tier_migrated", stats.tier_migrated, style_warn),
            refreshed = pair("refreshed", stats.refreshed_extraction, style_warn),
        );
    }
    if stats.skipped_too_large > 0 {
        let too_large = pair("too_large", stats.skipped_too_large, style_warn);
        let _ = writeln!(
            w,
            "{too_large} (over [scan] max_file_bytes, or [documents] max_file_bytes for documents)"
        );
    }
}

/// The files whose precise resolution engine gave up, with the count per reason and the first few
/// paths, in the same words every other surface uses. Silent under `--quiet` and when nothing
/// degraded, so a healthy scan prints nothing.
pub fn render_resolution_degraded(
    w: &mut impl Write,
    degraded: Option<&crate::intel::degraded::DegradedResolution>,
    verbosity: Verbosity,
) {
    let Some(degraded) = degraded else {
        return;
    };
    if verbosity == Verbosity::Quiet {
        return;
    }
    let style = Style::new().fg_color(Some(Color::Ansi(AnsiColor::Yellow))).render();
    let reset = Reset.render();
    let _ = writeln!(w, "{style}{}{reset}", degraded.note());
}

/// The dependencies whose documentation was not indexed (`[documents.dependencies]`), one line
/// each under a `deps_unavailable` heading. Silent under `--quiet` and when there are none.
pub fn render_deps_unavailable(
    w: &mut impl Write,
    unavailable: &[crate::deps_docs::DepUnavailable],
    verbosity: Verbosity,
) {
    if unavailable.is_empty() || verbosity == Verbosity::Quiet {
        return;
    }
    let _ = writeln!(w, "deps_unavailable {}", unavailable.len());
    for dep in unavailable {
        let version = dep.version.as_deref().map(|v| format!("@{v}")).unwrap_or_default();
        let _ = writeln!(w, "  {} {}{version}: {}", dep.ecosystem, dep.name, dep.reason);
    }
}

/// Wall time and peak footprint per scan phase, one dimmed line
/// (`phases  extract 41.2s/512.0MB  resolve 3.5m/5.5GB`). Silent under `--quiet` and when the scan
/// recorded none.
pub fn render_phase_timings(w: &mut impl Write, peaks: &[PhasePeak], verbosity: Verbosity) {
    let Some(line) = phase_timings_line(peaks) else {
        return;
    };
    if verbosity == Verbosity::Quiet {
        return;
    }
    let dim = Style::new().dimmed().render();
    let _ = writeln!(w, "{dim}{line}{reset}", reset = Reset.render());
}

fn phase_timings_line(peaks: &[PhasePeak]) -> Option<String> {
    if peaks.is_empty() {
        return None;
    }
    let cells: Vec<String> = peaks
        .iter()
        .map(|p| {
            let memory = if p.peak_bytes == 0 {
                "-".to_owned()
            } else {
                human_bytes(p.peak_bytes)
            };
            format!("{} {}/{memory}", p.phase, format_elapsed(p.millis))
        })
        .collect();
    Some(format!("phases  {}", cells.join("  ")))
}

/// Print what the post-scan blob cleanup reclaimed. Silent when nothing was orphaned.
pub fn render_cleanup(w: &mut impl Write, report: &crate::store_gc::GcReport) {
    if report.removed == 0 {
        return;
    }
    let _ = writeln!(
        w,
        "cleanup: reclaimed {} orphaned blob(s), {} bytes",
        report.removed, report.bytes_freed
    );
}

/// Print a one-line summary of the grammar bootstrap.
///
/// Silent when all grammars were already cached (unless verbose). When a download did happen,
/// always emit at least one line so the user knows what basemind was doing during the pause.
pub fn render_grammar_bootstrap(w: &mut impl Write, summary: &BootstrapSummary, verbosity: Verbosity) {
    if !summary.did_download() && verbosity != Verbosity::Verbose {
        return;
    }
    let dim = Style::new().dimmed();
    let ok = Style::new().fg_color(Some(Color::Ansi(AnsiColor::Green)));
    let info = Style::new().fg_color(Some(Color::Ansi(AnsiColor::BrightBlue)));

    if summary.did_download() {
        let names = summary.downloaded.join(", ");
        let _ = writeln!(
            w,
            "{s}▼ downloaded {n} grammar{plural}{r} {d}({names}){dr}",
            s = info.render(),
            r = Reset.render(),
            d = dim.render(),
            dr = Reset.render(),
            n = summary.downloaded.len(),
            plural = if summary.downloaded.len() == 1 { "" } else { "s" },
            names = names,
        );
    }
    if verbosity == Verbosity::Verbose {
        let cached_count = summary.already_cached.len();
        let _ = writeln!(
            w,
            "{s}✓ grammars ready{r} {d}({cached_count} cached, {dl} fresh){dr}",
            s = ok.render(),
            r = Reset.render(),
            d = dim.render(),
            dr = Reset.render(),
            cached_count = cached_count,
            dl = summary.downloaded.len(),
        );
        if let Some(dir) = &summary.cache_dir {
            let _ = writeln!(
                w,
                "  {d}cache: {dir}{dr}",
                d = dim.render(),
                dr = Reset.render(),
                dir = dir.display(),
            );
        }
    }
}

/// Tiny header used by non-working-tree scans (staged / rev). Working-tree scans don't get
/// one — they're the default and shouldn't grow noise on every run.
pub fn render_scan_header(w: &mut impl Write, label: &str, verbosity: Verbosity) {
    if verbosity == Verbosity::Quiet {
        return;
    }
    let style = Style::new().fg_color(Some(Color::Ansi(AnsiColor::BrightBlue)));
    let _ = writeln!(
        w,
        "{s}▶ scanning {label}{r}",
        s = style.render(),
        r = Reset.render(),
        label = label,
    );
}

pub fn render_batch_header(w: &mut impl Write, paths: usize, verbosity: Verbosity) {
    if verbosity == Verbosity::Quiet {
        return;
    }
    let style = Style::new().fg_color(Some(Color::Ansi(AnsiColor::BrightBlue)));
    let _ = writeln!(
        w,
        "{s}▶ batch — {paths} {label}{r}",
        s = style.render(),
        r = Reset.render(),
        paths = paths,
        label = if paths == 1 { "path" } else { "paths" },
    );
}

/// Sanitize a repo-relative path for single-line terminal output: collapse
/// newlines and strip the remaining control characters (including ANSI escape
/// introducers) so a crafted filename can't inject escape sequences or break the
/// one-line-per-file layout. Mirrors the newline-flattening done in
/// `cli::render::truncate`, but also drops control chars since paths are
/// rendered raw (not length-capped).
fn sanitize_path(path: &str) -> String {
    path.chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .filter(|c| !c.is_control())
        .collect()
}

fn format_line(res: &FileResult, verbosity: Verbosity) -> Option<String> {
    let row = row_for(res, verbosity)?;
    let style = row.style.render();
    let reset = Reset.render();
    let symbol = row.symbol;
    let label = row.label;
    let path = sanitize_path(&res.path);
    let detail = row.detail;
    let detail_block = if detail.is_empty() {
        String::new()
    } else {
        let dim = Style::new().dimmed().render();
        format!(" {dim}{detail}{reset}")
    };
    Some(format!("{style}{symbol} {label:<5}{reset} {path}{detail_block}",))
}

struct Row<'a> {
    symbol: char,
    label: &'a str,
    style: Style,
    detail: String,
}

fn row_for(res: &FileResult, verbosity: Verbosity) -> Option<Row<'_>> {
    let v = verbosity;
    match &res.status {
        FileStatus::Updated { had_errors: false, .. } => {
            if v == Verbosity::Verbose {
                Some(Row {
                    symbol: '✓',
                    label: "ok",
                    style: Style::new().fg_color(Some(Color::Ansi(AnsiColor::Green))),
                    detail: String::new(),
                })
            } else {
                None
            }
        }
        FileStatus::Updated {
            had_errors: true,
            error_count,
            ..
        } => {
            if v == Verbosity::Quiet {
                None
            } else {
                Some(Row {
                    symbol: '⚠',
                    label: "warn",
                    style: Style::new().fg_color(Some(Color::Ansi(AnsiColor::Yellow))),
                    detail: format!(
                        "({n} parse error{s}, partial map)",
                        n = error_count,
                        s = if *error_count == 1 { "" } else { "s" }
                    ),
                })
            }
        }
        #[cfg(feature = "documents")]
        FileStatus::DocUnchanged => {
            if v == Verbosity::Verbose {
                Some(Row {
                    symbol: '·',
                    label: "same",
                    style: Style::new().dimmed(),
                    detail: String::new(),
                })
            } else {
                None
            }
        }
        FileStatus::Unchanged => {
            if v == Verbosity::Verbose {
                Some(Row {
                    symbol: '·',
                    label: "same",
                    style: Style::new().dimmed(),
                    detail: String::new(),
                })
            } else {
                None
            }
        }
        FileStatus::Removed => {
            if v == Verbosity::Quiet {
                None
            } else {
                Some(Row {
                    symbol: '×',
                    label: "gone",
                    style: Style::new().fg_color(Some(Color::Ansi(AnsiColor::Red))),
                    detail: String::new(),
                })
            }
        }
        FileStatus::SkippedTooLarge { size } => {
            if v == Verbosity::Verbose {
                Some(Row {
                    symbol: '·',
                    label: "skip",
                    style: Style::new().dimmed(),
                    detail: format!("({} too large)", human_bytes(*size)),
                })
            } else {
                None
            }
        }
        FileStatus::SkippedNoLang => {
            if v == Verbosity::Verbose {
                Some(Row {
                    symbol: '·',
                    label: "skip",
                    style: Style::new().dimmed(),
                    detail: "(no language)".to_string(),
                })
            } else {
                None
            }
        }
        FileStatus::SkippedBinary => {
            if v == Verbosity::Verbose {
                Some(Row {
                    symbol: '·',
                    label: "skip",
                    style: Style::new().dimmed(),
                    detail: "(binary)".to_string(),
                })
            } else {
                None
            }
        }
        FileStatus::ParseTimedOut => Some(Row {
            symbol: '✗',
            label: "fail",
            style: Style::new().fg_color(Some(Color::Ansi(AnsiColor::Red))),
            detail: "(parse timed out — file likely pathological)".to_string(),
        }),
        FileStatus::ReadFailed { msg, .. } => Some(Row {
            symbol: '✗',
            label: "fail",
            style: Style::new().fg_color(Some(Color::Ansi(AnsiColor::Red))),
            detail: format!("(read failed: {msg})"),
        }),
        #[cfg(feature = "documents")]
        FileStatus::DocTimedOut => Some(Row {
            symbol: '✗',
            label: "fail",
            style: Style::new().fg_color(Some(Color::Ansi(AnsiColor::Red))),
            detail: "(document extraction timed out; see [documents] extraction_timeout_secs)".to_string(),
        }),
        #[cfg(feature = "documents")]
        FileStatus::DocTombstoned => {
            if v == Verbosity::Verbose {
                Some(Row {
                    symbol: '·',
                    label: "skip",
                    style: Style::new().dimmed(),
                    detail: "(timed out before, unchanged; edit the file or raise [documents] extraction_timeout_secs to retry)".to_string(),
                })
            } else {
                None
            }
        }
        #[cfg(feature = "documents")]
        FileStatus::DocDeferred => Some(Row {
            symbol: '·',
            label: "defer",
            style: Style::new().fg_color(Some(Color::Ansi(AnsiColor::Yellow))),
            detail: "(document deferred to the next scan: phase budget spent or too many stuck extractions)"
                .to_string(),
        }),
        FileStatus::ExtractFailed { msg } => Some(Row {
            symbol: '✗',
            label: "fail",
            style: Style::new().fg_color(Some(Color::Ansi(AnsiColor::Red))),
            detail: format!("(extract failed: {msg})"),
        }),
        #[cfg(feature = "documents")]
        FileStatus::DocIndexed {
            chunk_count,
            embedding_dim,
            reused,
            degraded,
            text_fallback,
            over_chunk_cap,
            elapsed_ms,
        } => {
            if v == Verbosity::Quiet {
                None
            } else {
                let cached = if *reused { ", cached" } else { "" };
                let cached = if *text_fallback {
                    format!("{cached}, read as plain text after a parse failure")
                } else if *degraded {
                    format!("{cached}, linear chunking")
                } else {
                    cached.to_string()
                };
                let cached = if *over_chunk_cap {
                    format!("{cached}, over the chunk cap: not embedded")
                } else {
                    cached
                };
                Some(Row {
                    symbol: '✓',
                    label: "doc",
                    style: Style::new().fg_color(Some(Color::Ansi(AnsiColor::BrightBlue))),
                    detail: format!(
                        "({chunk_count} chunks, dim={embedding_dim}{cached}, {})",
                        format_elapsed(*elapsed_ms)
                    ),
                })
            }
        }
    }
}

/// Compact duration: `850ms` under a second, `1.2s` under a minute, `3m05s` beyond.
fn format_elapsed(ms: u64) -> String {
    match ms {
        0..1000 => format!("{ms}ms"),
        1000..60_000 => format!("{:.1}s", ms as f64 / 1000.0),
        _ => format!("{}m{:02}s", ms / 60_000, ms / 1000 % 60),
    }
}

const _: usize = COL_PATH;

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::{
        ScanLineObserver, Verbosity, WarnTally, format_elapsed, phase_timings_line, render_resolution_degraded,
        render_summary, sanitize_path, updated_with_reused,
    };
    use crate::scan_phase_peaks::PhasePeak;
    use crate::scanner::{FileResult, FileStatus, ScanObserver, ScanStats};

    fn result(path: &str, status: FileStatus) -> FileResult {
        FileResult::bare(path.to_string(), status)
    }

    fn warned(path: &str, error_count: u32) -> FileResult {
        result(
            path,
            FileStatus::Updated {
                had_errors: true,
                error_count,
                reused: false,
            },
        )
    }

    #[test]
    fn scan_summary_counts_binary_skips() {
        let stats = ScanStats {
            skipped_binary: 3,
            ..ScanStats::default()
        };
        let mut out = Vec::new();
        render_summary(&mut out, &stats, Verbosity::Default);
        let mut plain = String::new();
        let mut in_escape = false;
        for c in String::from_utf8(out).expect("utf8").chars() {
            match (in_escape, c) {
                (_, '\u{1b}') => in_escape = true,
                (true, 'm') => in_escape = false,
                (false, c) => plain.push(c),
                (true, _) => {}
            }
        }
        assert!(plain.contains("skipped 3"), "{plain}");
    }

    #[test]
    fn warn_tally_aggregates_files_and_errors_per_grammar() {
        let mut tally = WarnTally::default();
        assert!(tally.absorb(&warned("a/one.scss", 3)));
        assert!(tally.absorb(&warned("a/two.scss", 2)));
        assert!(tally.absorb(&warned("db/x.sql", 1)));
        assert_eq!(
            tally.summary_lines(),
            vec!["scss: 2 files, 5 parse errors", "sql: 1 file, 1 parse error"]
        );
    }

    #[test]
    fn phase_timings_line_pairs_each_phase_time_with_its_peak_memory() {
        assert_eq!(phase_timings_line(&[]), None);
        let peaks = [
            PhasePeak {
                phase: "extract",
                peak_bytes: 512 * 1024 * 1024,
                millis: 41_200,
            },
            PhasePeak {
                phase: "resolve",
                peak_bytes: 3 * 1024 * 1024 * 1024,
                millis: 212_000,
            },
            PhasePeak {
                phase: "lanes",
                peak_bytes: 0,
                millis: 850,
            },
        ];
        assert_eq!(
            phase_timings_line(&peaks).as_deref(),
            Some("phases  extract 41.2s/512.0MB  resolve 3m32s/3.0GB  lanes 850ms/-")
        );
    }

    #[test]
    fn warn_tally_ignores_clean_and_unchanged_files() {
        let mut tally = WarnTally::default();
        let clean = result(
            "a.rs",
            FileStatus::Updated {
                had_errors: false,
                error_count: 0,
                reused: false,
            },
        );
        assert!(!tally.absorb(&clean));
        assert!(!tally.absorb(&result("b.rs", FileStatus::Unchanged)));
        assert!(tally.summary_lines().is_empty());
    }

    /// Counts `write` calls reaching the underlying sink and keeps what was written.
    #[derive(Default)]
    struct CountingSink {
        writes: std::rc::Rc<std::cell::Cell<usize>>,
        bytes: std::rc::Rc<std::cell::RefCell<Vec<u8>>>,
    }

    impl Write for CountingSink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.writes.set(self.writes.get() + 1);
            self.bytes.borrow_mut().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn non_interactive_observer_buffers_lines_until_the_batch_ends() {
        let sink = CountingSink::default();
        let (writes, bytes) = (sink.writes.clone(), sink.bytes.clone());
        let mut observer = ScanLineObserver::with_writer(sink, Verbosity::Verbose, false);
        for i in 0..50 {
            observer.on_file(result(&format!("src/f{i}.rs"), FileStatus::Unchanged));
        }
        assert_eq!(writes.get(), 0, "no write reaches the sink before the batch flush");
        observer.on_batch(50);
        assert_eq!(writes.get(), 1, "one block write for the whole batch");
        let text = String::from_utf8(bytes.borrow().clone()).unwrap();
        assert_eq!(text.lines().count(), 50);
    }

    #[test]
    fn interactive_observer_flushes_every_line() {
        let sink = CountingSink::default();
        let writes = sink.writes.clone();
        let mut observer = ScanLineObserver::with_writer(sink, Verbosity::Verbose, true);
        observer.on_file(result("src/a.rs", FileStatus::Unchanged));
        assert_eq!(writes.get(), 1);
        observer.on_file(result("src/b.rs", FileStatus::Unchanged));
        assert_eq!(writes.get(), 2);
    }

    #[test]
    fn format_elapsed_scales_from_millis_to_minutes() {
        assert_eq!(format_elapsed(0), "0ms");
        assert_eq!(format_elapsed(850), "850ms");
        assert_eq!(format_elapsed(1_200), "1.2s");
        assert_eq!(format_elapsed(59_000), "59.0s");
        assert_eq!(format_elapsed(185_000), "3m05s");
    }

    #[test]
    fn sanitize_path_flattens_newlines_to_spaces() {
        assert_eq!(sanitize_path("src/a\nb.rs"), "src/a b.rs");
        assert_eq!(sanitize_path("src/a\r\nb.rs"), "src/a  b.rs");
    }

    #[test]
    fn sanitize_path_strips_ansi_and_control_chars() {
        let crafted = "src/\x1b[31mevil\x07\tname.rs";
        assert_eq!(sanitize_path(crafted), "src/[31mevilname.rs");
    }

    #[test]
    fn sanitize_path_leaves_plain_paths_unchanged() {
        assert_eq!(sanitize_path("src/render.rs"), "src/render.rs");
    }

    #[test]
    fn reused_extractions_are_shown_inside_the_updated_count() {
        assert_eq!(updated_with_reused("updated 162", 162), "updated 162 (162 reused)");
        assert_eq!(updated_with_reused("updated 3", 0), "updated 3");
    }

    #[test]
    fn degraded_resolution_prints_the_count_each_reason_and_the_first_paths() {
        let degraded = crate::intel::degraded::DegradedResolution {
            files: 2,
            by_reason: [("node_cap".to_string(), 1), ("timeout".to_string(), 1)]
                .into_iter()
                .collect(),
            examples: vec![crate::intel::degraded::DegradedFile {
                path: crate::path::RelPath::from("big.py"),
                reason: "node_cap".to_string(),
            }],
            component: None,
        };
        let mut out = Vec::new();
        render_resolution_degraded(&mut out, Some(&degraded), Verbosity::Default);
        let line = String::from_utf8(out).expect("utf8");
        assert!(line.contains("resolution degraded for 2 files"), "{line}");
        assert!(line.contains("node_cap 1") && line.contains("timeout 1"), "{line}");
        assert!(line.contains("big.py (node_cap)"), "{line}");

        let mut verbose = Vec::new();
        render_resolution_degraded(&mut verbose, Some(&degraded), Verbosity::Verbose);
        assert_eq!(
            String::from_utf8(verbose).expect("utf8"),
            line,
            "verbose prints the same line"
        );

        let mut quiet = Vec::new();
        render_resolution_degraded(&mut quiet, Some(&degraded), Verbosity::Quiet);
        assert!(quiet.is_empty(), "quiet stays silent");
        let mut healthy = Vec::new();
        render_resolution_degraded(&mut healthy, None, Verbosity::Default);
        assert!(healthy.is_empty(), "a healthy scan prints nothing");
    }
}
