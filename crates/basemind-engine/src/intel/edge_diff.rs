//! Comparing the resolved edges two engines produce for the same files.
//!
//! The Python resolution precision gate runs each engine in its own process (RSS is a high-water
//! mark, so two engines in one process would hide the lighter one) and compares what they wrote.
//! [`classify`] grades one file's edges of engine A against engine B, [`Disagreements`] accumulates
//! the rows of a corpus, and the `write_*` functions render the TSVs and the run summary the
//! measurement protocol in `docs/hardening.md` asks for. [`Disagreements::sample`] draws rows for
//! manual review, deterministically for a given seed.

use std::fmt::Write as _;

use super::model::ResolvedEdge;

/// How the two engines relate on one edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EdgeClass {
    /// Both engines wrote the identical use and definition spans.
    Both,
    /// Only engine A resolved this use.
    OnlyA,
    /// Only engine B resolved this use.
    OnlyB,
    /// Both resolved the use, to definitions that start at different bytes.
    SameUseDifferentDef,
    /// Both resolved the use to the definition that starts at the same byte, with different end bytes.
    RangeOnly,
}

impl EdgeClass {
    /// Every class, in the order the summary reports them.
    pub const ALL: [EdgeClass; 5] = [
        EdgeClass::Both,
        EdgeClass::OnlyA,
        EdgeClass::OnlyB,
        EdgeClass::SameUseDifferentDef,
        EdgeClass::RangeOnly,
    ];

    /// The class name a TSV row and the summary carry.
    pub fn as_str(self) -> &'static str {
        match self {
            EdgeClass::Both => "both",
            EdgeClass::OnlyA => "only_a",
            EdgeClass::OnlyB => "only_b",
            EdgeClass::SameUseDifferentDef => "same_use_different_def",
            EdgeClass::RangeOnly => "range_only",
        }
    }
}

/// One graded edge: the file it is in and what each engine wrote for the use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffRow {
    pub path: String,
    pub class: EdgeClass,
    pub a: Option<ResolvedEdge>,
    pub b: Option<ResolvedEdge>,
}

impl DiffRow {
    fn use_span(&self) -> (u32, u32) {
        self.a
            .as_ref()
            .or(self.b.as_ref())
            .map_or((0, 0), |edge| (edge.use_start, edge.use_end))
    }
}

/// Grade the edges `a` and `b` of the file at `path`. The rows come out ordered by use start.
pub fn classify(path: &str, a: &[ResolvedEdge], b: &[ResolvedEdge]) -> Vec<DiffRow> {
    let mut a = a.to_vec();
    let mut b = b.to_vec();
    a.sort_by_key(sort_key);
    b.sort_by_key(sort_key);
    a.dedup();
    b.dedup();
    let mut rows = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        let use_start = match (a.get(i), b.get(j)) {
            (Some(x), Some(y)) => x.use_start.min(y.use_start),
            (Some(x), None) => x.use_start,
            (None, Some(y)) => y.use_start,
            (None, None) => break,
        };
        let a_end = i + a[i..].iter().take_while(|edge| edge.use_start == use_start).count();
        let b_end = j + b[j..].iter().take_while(|edge| edge.use_start == use_start).count();
        grade_use(path, &a[i..a_end], &b[j..b_end], &mut rows);
        (i, j) = (a_end, b_end);
    }
    rows
}

fn sort_key(edge: &ResolvedEdge) -> (u32, u32, u32, u32) {
    (edge.use_start, edge.use_end, edge.def_start, edge.def_end)
}

/// Grade the edges of one use: identical ones first, then the rest paired in order.
fn grade_use(path: &str, a: &[ResolvedEdge], b: &[ResolvedEdge], rows: &mut Vec<DiffRow>) {
    let row = |class, a: Option<&ResolvedEdge>, b: Option<&ResolvedEdge>| DiffRow {
        path: path.to_string(),
        class,
        a: a.cloned(),
        b: b.cloned(),
    };
    let rest_a: Vec<&ResolvedEdge> = a.iter().filter(|edge| !b.contains(edge)).collect();
    let rest_b: Vec<&ResolvedEdge> = b.iter().filter(|edge| !a.contains(edge)).collect();
    for edge in a.iter().filter(|edge| b.contains(edge)) {
        rows.push(row(EdgeClass::Both, Some(edge), Some(edge)));
    }
    for index in 0..rest_a.len().max(rest_b.len()) {
        let (x, y) = (rest_a.get(index).copied(), rest_b.get(index).copied());
        let class = match (x, y) {
            (Some(x), Some(y)) if x.def_start == y.def_start => EdgeClass::RangeOnly,
            (Some(_), Some(_)) => EdgeClass::SameUseDifferentDef,
            (Some(_), None) => EdgeClass::OnlyA,
            _ => EdgeClass::OnlyB,
        };
        rows.push(row(class, x, y));
    }
}

/// The graded edges of a corpus.
#[derive(Debug, Default)]
pub struct Disagreements {
    rows: Vec<DiffRow>,
}

impl Disagreements {
    /// Grade one file and keep its rows.
    pub fn add_file(&mut self, path: &str, a: &[ResolvedEdge], b: &[ResolvedEdge]) {
        self.rows.extend(classify(path, a, b));
    }

    /// How many edges fall in `class`.
    pub fn count(&self, class: EdgeClass) -> usize {
        self.rows.iter().filter(|row| row.class == class).count()
    }

    /// The rows of `class`, ordered by path and use start.
    pub fn rows(&self, class: EdgeClass) -> Vec<&DiffRow> {
        let mut rows: Vec<&DiffRow> = self.rows.iter().filter(|row| row.class == class).collect();
        rows.sort_by(|x, y| (&x.path, x.use_span()).cmp(&(&y.path, y.use_span())));
        rows
    }

    /// `n` rows of `class` drawn without replacement, the same ones for the same `seed`.
    pub fn sample(&self, class: EdgeClass, n: usize, seed: u64) -> Vec<&DiffRow> {
        let mut rows = self.rows(class);
        let mut state = seed;
        let take = n.min(rows.len());
        for index in 0..take {
            let pick = index + (splitmix64(&mut state) % (rows.len() - index) as u64) as usize;
            rows.swap(index, pick);
        }
        rows.truncate(take);
        rows
    }
}

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// The columns of [`write_rows`].
pub const ROW_HEADER: &str = "class\tpath\tuse_start\tuse_end\ta_def_start\ta_def_end\tb_def_start\tb_def_end";

/// Render `rows` as a TSV with [`ROW_HEADER`]; a side that wrote no edge has empty cells.
pub fn write_rows(rows: &[&DiffRow]) -> String {
    let cell = |edge: &Option<ResolvedEdge>, pick: fn(&ResolvedEdge) -> u32| {
        edge.as_ref().map_or_else(String::new, |edge| pick(edge).to_string())
    };
    let mut out = format!("{ROW_HEADER}\n");
    for row in rows {
        let (use_start, use_end) = row.use_span();
        let _ = writeln!(
            out,
            "{}\t{}\t{use_start}\t{use_end}\t{}\t{}\t{}\t{}",
            row.class.as_str(),
            row.path,
            cell(&row.a, |edge| edge.def_start),
            cell(&row.a, |edge| edge.def_end),
            cell(&row.b, |edge| edge.def_start),
            cell(&row.b, |edge| edge.def_end),
        );
    }
    out
}

/// What one engine's process measured over the corpus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineRun {
    pub engine: String,
    pub wall_ms: u64,
    pub peak_rss_kb: u64,
    pub files: usize,
    pub failed_files: usize,
    pub edges: usize,
}

/// The columns of [`write_summary`]'s run section.
pub const RUN_HEADER: &str = "engine\twall_ms\tpeak_rss_kb\tfiles\tfailed_files\tedges";

/// Render the summary: one line per engine run under [`RUN_HEADER`], then one `class\tcount` line per
/// [`EdgeClass`].
pub fn write_summary(runs: &[EngineRun], diff: &Disagreements) -> String {
    let mut out = format!("{RUN_HEADER}\n");
    for run in runs {
        let _ = writeln!(
            out,
            "{}\t{}\t{}\t{}\t{}\t{}",
            run.engine, run.wall_ms, run.peak_rss_kb, run.files, run.failed_files, run.edges
        );
    }
    out.push_str("class\tcount\n");
    for class in EdgeClass::ALL {
        let _ = writeln!(out, "{}\t{}", class.as_str(), diff.count(class));
    }
    out
}

#[cfg(test)]
#[path = "edge_diff_tests.rs"]
mod tests;
