//! Call-graph signals of the `code_search` rerank, and the query advice, as pure functions.
//!
//! The graph signal is the in-degree of a hit's definition over its resolved call edges: a function
//! many places call is more likely the one a reader wants than a leaf nobody calls. An edge counts
//! by how it was established, so a `name_only` match, which proves nothing, weighs far less than a
//! `same_file` or `imported` one. The result is in rank positions, like every signal of
//! [`super::signals`], and grows with the logarithm of the weighted in-degree up to a ceiling so a
//! hub cannot outrank every better match.

/// Weight of a call site bound to the definition by the resolution facts (`same_file`, `imported`).
pub const PROVEN_WEIGHT: f32 = 1.0;
/// Weight of a site named alike where the name has one definition (`name_unique`, `path_match`).
pub const NAME_UNIQUE_WEIGHT: f32 = 0.5;
/// Weight of a site that is only named alike (`name_only`).
pub const NAME_ONLY_WEIGHT: f32 = 0.1;
/// Rank positions one e-fold of weighted in-degree moves a hit up.
pub const IN_DEGREE_SCALE: f32 = 1.0;
/// Most rank positions the in-degree signal moves a hit up.
pub const MAX_IN_DEGREE_BONUS: f32 = 3.0;

/// The call sites of one definition, counted by how each was resolved.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CallerCounts {
    /// Sites graded `same_file` or `imported`.
    pub proven: u32,
    /// Sites graded `name_unique` or `path_match`.
    pub name_unique: u32,
    /// Sites graded `name_only`.
    pub name_only: u32,
}

impl CallerCounts {
    /// The count one site of resolution grade `grade` adds to; an unknown grade is not counted.
    pub fn add(&mut self, grade: &str) {
        match grade {
            "same_file" | "imported" => self.proven += 1,
            "name_unique" | "path_match" => self.name_unique += 1,
            "name_only" => self.name_only += 1,
            _ => {}
        }
    }

    /// The in-degree with each site weighted by its grade.
    pub fn weighted(&self) -> f32 {
        self.proven as f32 * PROVEN_WEIGHT
            + self.name_unique as f32 * NAME_UNIQUE_WEIGHT
            + self.name_only as f32 * NAME_ONLY_WEIGHT
    }
}

/// Rank positions a definition called as `counts` says moves up: zero for none,
/// [`IN_DEGREE_SCALE`] times the natural logarithm of one plus the weighted in-degree, at most
/// [`MAX_IN_DEGREE_BONUS`].
pub fn in_degree_bonus(counts: CallerCounts) -> f32 {
    (IN_DEGREE_SCALE * counts.weighted().ln_1p()).min(MAX_IN_DEGREE_BONUS)
}

/// Terms a query holds before it can read as a bag of keywords.
pub const KEYWORD_SOUP_MIN_TERMS: usize = 8;

/// Words a sentence has and a bag of keywords has not.
const FUNCTION_WORDS: &[&str] = &[
    "a", "an", "the", "is", "are", "of", "to", "in", "for", "how", "what", "where", "which", "does", "do", "that", "and",
    "or", "with", "when", "why", "from", "by",
];

/// The advice attached to a query that is a bag of keywords: it has at least
/// [`KEYWORD_SOUP_MIN_TERMS`] terms and no function word, so every term is a separate lexical
/// requirement or a diluted semantic one. `None` for any other query.
pub fn query_advice(query: &str) -> Option<&'static str> {
    let terms: Vec<String> = query
        .split_whitespace()
        .map(|term| term.trim_matches(|c: char| !c.is_alphanumeric()).to_ascii_lowercase())
        .filter(|term| !term.is_empty())
        .collect();
    let has_function_word = terms.iter().any(|term| FUNCTION_WORDS.contains(&term.as_str()));
    (terms.len() >= KEYWORD_SOUP_MIN_TERMS && !has_function_word).then_some(
        "the query is a list of keywords: split it into one search per concept, or describe what the code does in a \
         sentence",
    )
}

#[cfg(test)]
#[path = "graph_signals_tests.rs"]
mod tests;
