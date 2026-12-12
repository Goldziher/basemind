//! SQL analysis with sqlparser beside the tree-sitter extraction (`sql-ast` feature).
//!
//! Tree-sitter stays the layer that produces symbols, spans and the calls query. This pass slices the
//! file by the top-level tree-sitter `statement` ranges, parses each slice with sqlparser, and adds what
//! the generic grammar cannot see:
//!
//! - relation names normalized by dialect: unquoted names fold to lower case, quotes are stripped, and a
//!   quoted name keeps its case only in dialects where quoting makes a name case-sensitive, so `"auth".Users`
//!   and `auth.users` name one relation;
//! - relations the calls query misses: the table of a `CREATE INDEX ... ON`, a trigger's table and the
//!   target of a foreign-key `REFERENCES`;
//! - the statement kind of each parsed statement.
//!
//! sqlparser has no error recovery, so a statement it rejects keeps its tree-sitter calls untouched and
//! is counted in [`Analysis::parse_failures`]. Without the feature none of this code exists.

use std::ops::ControlFlow;
use std::time::{Duration, Instant};

use ahash::AHashSet;
use sqlparser::ast::{
    AlterTableOperation, ColumnOption, ObjectName, Query, Spanned, Statement, TableConstraint, Visit, Visitor,
};
use sqlparser::dialect::{Dialect, dialect_from_str};
use sqlparser::parser::Parser;
use sqlparser::tokenizer::Location;
use tree_sitter::Node;

use super::Call;

/// The dialect tried when none is configured and the text gives no hint, and the retry for any statement
/// the first dialect rejects.
const FALLBACK_DIALECT: &str = "generic";
/// Dialects whose quoted identifiers are case-sensitive.
const CASE_SENSITIVE_QUOTED: &[&str] = &["postgres", "snowflake", "oracle"];
/// sqlparser's recursion limit for one statement.
const RECURSION_LIMIT: usize = 50;

/// The guards of one analysis.
#[derive(Debug, Clone)]
pub(crate) struct Options {
    /// A dialect name accepted by sqlparser (`postgres`, `mysql`, `mssql`, `bigquery`, ...); `None`
    /// picks one from the text.
    pub dialect: Option<String>,
    /// A file larger than this is not analyzed.
    pub max_ast_bytes: usize,
    /// A statement larger than this is left to tree-sitter: a bulk `INSERT ... VALUES` costs an AST
    /// 120-150 times its size.
    pub max_statement_bytes: usize,
    /// The wall-clock budget of the whole file; the statements after it keep their tree-sitter calls.
    pub time_budget: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            dialect: None,
            max_ast_bytes: 4 * 1024 * 1024,
            max_statement_bytes: 256 * 1024,
            time_budget: Duration::from_secs(2),
        }
    }
}

/// What a statement does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StatementKind {
    Select,
    Insert,
    Update,
    Delete,
    Merge,
    Truncate,
    CreateTable,
    CreateView,
    CreateIndex,
    CreateFunction,
    CreateTrigger,
    AlterTable,
    Drop,
    Other,
}

/// One relation a statement names: its normalized qualified name and the byte range it was written at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Relation {
    pub name: String,
    pub start_byte: usize,
    pub end_byte: usize,
}

/// A statement sqlparser accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StatementFact {
    pub kind: StatementKind,
    pub relations: Vec<Relation>,
}

/// The result of analyzing one file.
#[derive(Debug, Default)]
pub(crate) struct Analysis {
    pub statements: Vec<StatementFact>,
    /// The statement ranges sqlparser rejected, skipped for size or left after the time budget.
    pub parse_failures: usize,
}

/// Replace and extend `calls` (the tree-sitter calls of a SQL file) with the AST's relations. A call at
/// the byte of an AST relation takes the normalized name; a relation with no call there is added. Every
/// other call, among them all of those in a statement sqlparser rejects, stays as it is.
pub(super) fn enrich_calls(root: Node, source: &[u8], calls: &mut Vec<Call>) {
    let Ok(text) = std::str::from_utf8(source) else {
        return;
    };
    let options = Options::default();
    if text.len() > options.max_ast_bytes {
        return;
    }
    let analysis = analyze(text, &statement_ranges(root), &options);
    if analysis.parse_failures > 0 {
        tracing::debug!(failures = analysis.parse_failures, "sql statements left to tree-sitter");
    }
    apply(text, &analysis, calls);
}

/// The byte ranges of the outermost `statement` nodes, in source order.
fn statement_ranges(root: Node) -> Vec<(usize, usize)> {
    fn walk(node: Node, out: &mut Vec<(usize, usize)>) {
        if node.kind() == "statement" {
            out.push((node.start_byte(), node.end_byte()));
            return;
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            walk(child, out);
        }
    }
    let mut out = Vec::new();
    walk(root, &mut out);
    out
}

/// Parse every range of `text` and collect its statements' relations at absolute byte offsets.
pub(crate) fn analyze(text: &str, ranges: &[(usize, usize)], options: &Options) -> Analysis {
    let dialects = dialect_order(text, options);
    let deadline = Instant::now() + options.time_budget;
    let mut analysis = Analysis::default();
    for &(start, end) in ranges {
        let Some(slice) = text.get(start..end) else {
            analysis.parse_failures += 1;
            continue;
        };
        if slice.len() > options.max_statement_bytes || Instant::now() > deadline {
            analysis.parse_failures += 1;
            continue;
        }
        match parse_slice(slice, &dialects) {
            Some((statements, dialect)) => {
                let lines = line_starts(slice);
                analysis.statements.extend(
                    statements
                        .iter()
                        .map(|statement| fact(statement, dialect, slice, &lines, start)),
                );
            }
            None => analysis.parse_failures += 1,
        }
    }
    analysis
}

/// The dialects to try in order: the configured or sniffed one, then Generic.
fn dialect_order(text: &str, options: &Options) -> Vec<(&'static str, Box<dyn Dialect>)> {
    let first = options
        .dialect
        .as_deref()
        .map(canonical_dialect)
        .unwrap_or_else(|| sniff_dialect(text));
    let mut names = vec![first];
    if first != FALLBACK_DIALECT {
        names.push(FALLBACK_DIALECT);
    }
    names
        .into_iter()
        .filter_map(|name| dialect_from_str(name).map(|dialect| (name, dialect)))
        .collect()
}

/// The sqlparser name of a configured dialect, Generic when it is not one sqlparser knows.
fn canonical_dialect(name: &str) -> &'static str {
    match name.to_ascii_lowercase().as_str() {
        "postgres" | "postgresql" => "postgres",
        "mysql" => "mysql",
        "mssql" | "tsql" | "sqlserver" => "mssql",
        "sqlite" => "sqlite",
        "bigquery" => "bigquery",
        "snowflake" => "snowflake",
        "redshift" => "redshift",
        "clickhouse" => "clickhouse",
        "duckdb" => "duckdb",
        "oracle" => "oracle",
        "hive" => "hive",
        "databricks" => "databricks",
        "spark" | "sparksql" => "spark",
        "ansi" => "ansi",
        _ => FALLBACK_DIALECT,
    }
}

/// A dialect from the text alone: bracketed `[dbo]` names are T-SQL, backticks MySQL, dollar quoting and
/// `::` casts PostgreSQL, anything else Generic.
fn sniff_dialect(text: &str) -> &'static str {
    if text.contains("[dbo]") {
        "mssql"
    } else if text.contains('`') {
        "mysql"
    } else if text.contains("$$") || text.contains("::") {
        "postgres"
    } else {
        FALLBACK_DIALECT
    }
}

/// The statements of `slice` under the first dialect that parses it, with that dialect's name.
fn parse_slice(slice: &str, dialects: &[(&'static str, Box<dyn Dialect>)]) -> Option<(Vec<Statement>, &'static str)> {
    dialects.iter().find_map(|(name, dialect)| {
        let statements = Parser::new(dialect.as_ref())
            .with_recursion_limit(RECURSION_LIMIT)
            .try_with_sql(slice)
            .and_then(|mut parser| parser.parse_statements())
            .ok()?;
        Some((statements, *name))
    })
}

/// The byte offset of each line start of `text`.
fn line_starts(text: &str) -> Vec<usize> {
    std::iter::once(0)
        .chain(text.match_indices('\n').map(|(at, _)| at + 1))
        .collect()
}

/// The byte offset in `slice` of a sqlparser location (1-based line, 1-based column in characters).
fn byte_at(slice: &str, lines: &[usize], location: Location) -> Option<usize> {
    let line = usize::try_from(location.line).ok()?.checked_sub(1)?;
    let column = usize::try_from(location.column).ok()?.checked_sub(1)?;
    let start = *lines.get(line)?;
    let rest = slice.get(start..)?;
    let offset = rest.char_indices().nth(column).map_or(rest.len(), |(at, _)| at);
    Some(start + offset)
}

fn fact(statement: &Statement, dialect: &str, slice: &str, lines: &[usize], base: usize) -> StatementFact {
    let mut collector = Collector::default();
    // The visitor never breaks.
    let _ = statement.visit(&mut collector);
    let defined = defined_name(statement).map(position);
    let mut relations: Vec<Relation> = Vec::new();
    let names = collector.relations.iter().chain(foreign_tables(statement));
    for name in names.filter(|name| Some(position(name)) != defined) {
        let Some(relation) = relation(name, dialect, slice, lines, base) else {
            continue;
        };
        let bound = !relation.name.contains('.') && collector.ctes.contains(&relation.name);
        if !bound && !relations.contains(&relation) {
            relations.push(relation);
        }
    }
    StatementFact {
        kind: kind_of(statement),
        relations,
    }
}

/// Where a name starts, to tell two names apart.
fn position(name: &ObjectName) -> (u64, u64) {
    let start = name.span().start;
    (start.line, start.column)
}

fn relation(name: &ObjectName, dialect: &str, slice: &str, lines: &[usize], base: usize) -> Option<Relation> {
    let span = name.span();
    let start = byte_at(slice, lines, span.start)?;
    let end = byte_at(slice, lines, span.end)?.max(start);
    Some(Relation {
        name: normalize(name, dialect)?,
        start_byte: base + start,
        end_byte: base + end,
    })
}

/// The dot-joined name with the dialect's case folding. A name with a part that is not a plain
/// identifier, or a variable (`@t`), is no relation.
fn normalize(name: &ObjectName, dialect: &str) -> Option<String> {
    let case_sensitive = CASE_SENSITIVE_QUOTED.contains(&dialect);
    let parts = name
        .0
        .iter()
        .map(|part| {
            let ident = part.as_ident()?;
            if ident.value.is_empty() || ident.value.starts_with('@') {
                return None;
            }
            let keep_case = ident.quote_style.is_some() && case_sensitive;
            Some(if keep_case {
                ident.value.clone()
            } else {
                ident.value.to_lowercase()
            })
        })
        .collect::<Option<Vec<_>>>()?;
    (!parts.is_empty()).then(|| parts.join("."))
}

fn kind_of(statement: &Statement) -> StatementKind {
    match statement {
        Statement::Query(_) => StatementKind::Select,
        Statement::Insert(_) => StatementKind::Insert,
        Statement::Update(_) => StatementKind::Update,
        Statement::Delete(_) => StatementKind::Delete,
        Statement::Merge(_) => StatementKind::Merge,
        Statement::Truncate(_) => StatementKind::Truncate,
        Statement::CreateTable(_) => StatementKind::CreateTable,
        Statement::CreateView(_) => StatementKind::CreateView,
        Statement::CreateIndex(_) => StatementKind::CreateIndex,
        Statement::CreateFunction(_) => StatementKind::CreateFunction,
        Statement::CreateTrigger(_) => StatementKind::CreateTrigger,
        Statement::AlterTable(_) => StatementKind::AlterTable,
        Statement::Drop { .. } => StatementKind::Drop,
        _ => StatementKind::Other,
    }
}

/// Gathers the relation names of a statement and the CTE names that shadow them.
#[derive(Default)]
struct Collector {
    relations: Vec<ObjectName>,
    ctes: AHashSet<String>,
}

impl Visitor for Collector {
    type Break = ();

    fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<Self::Break> {
        if let Some(with) = &query.with {
            self.ctes
                .extend(with.cte_tables.iter().map(|cte| cte.alias.name.value.to_lowercase()));
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_relation(&mut self, relation: &ObjectName) -> ControlFlow<Self::Break> {
        self.relations.push(relation.clone());
        ControlFlow::Continue(())
    }
}

/// The object a `CREATE TABLE`, `CREATE VIEW` or `CREATE FUNCTION` defines: a definition, not a use.
fn defined_name(statement: &Statement) -> Option<&ObjectName> {
    match statement {
        Statement::CreateTable(create) => Some(&create.name),
        Statement::CreateView(create) => Some(&create.name),
        Statement::CreateFunction(create) => Some(&create.name),
        _ => None,
    }
}

/// The tables a statement's foreign keys reference, which the visitor does not reach: column-level
/// `REFERENCES`, table-level `FOREIGN KEY` constraints and `ALTER TABLE ... ADD CONSTRAINT`.
fn foreign_tables(statement: &Statement) -> Vec<&ObjectName> {
    fn constraint_table(constraint: &TableConstraint) -> Option<&ObjectName> {
        match constraint {
            TableConstraint::ForeignKey(fk) => Some(&fk.foreign_table),
            _ => None,
        }
    }
    match statement {
        Statement::CreateTable(create) => {
            let columns = create
                .columns
                .iter()
                .flat_map(|column| &column.options)
                .filter_map(|option| match &option.option {
                    ColumnOption::ForeignKey(fk) => Some(&fk.foreign_table),
                    _ => None,
                });
            columns
                .chain(create.constraints.iter().filter_map(constraint_table))
                .collect()
        }
        Statement::AlterTable(alter) => alter
            .operations
            .iter()
            .filter_map(|operation| match operation {
                AlterTableOperation::AddConstraint { constraint, .. } => constraint_table(constraint),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Apply the relations of `analysis` to `calls`.
fn apply(text: &str, analysis: &Analysis, calls: &mut Vec<Call>) {
    let lines = line_starts(text);
    let mut added = false;
    for relation in analysis.statements.iter().flat_map(|statement| &statement.relations) {
        let existing = calls
            .iter_mut()
            .find(|call| (relation.start_byte..=relation.end_byte).contains(&(call.start_byte as usize)));
        match existing {
            Some(call) => call.callee.clone_from(&relation.name),
            None => {
                calls.push(call_for(relation, &lines));
                added = true;
            }
        }
    }
    if added {
        calls.sort_by_key(|call| call.start_byte);
    }
}

fn call_for(relation: &Relation, lines: &[usize]) -> Call {
    let row = lines
        .partition_point(|&start| start <= relation.start_byte)
        .saturating_sub(1);
    Call {
        callee: relation.name.clone(),
        start_byte: relation.start_byte as u32,
        end_byte: relation.end_byte as u32,
        start_row: row as u32,
        start_col: (relation.start_byte - lines[row]) as u32,
    }
}
