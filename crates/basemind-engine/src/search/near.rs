//! Ranking near a target definition: the bounded file-and-importer boost of `code_search`'s `near`
//! argument, and the query vector it builds from the target's signature and doc.
//!
//! The boost is in rank positions, like the pure signals ([`super::signals`]): a hit in the target's
//! own file moves up [`SAME_FILE_BOOST`], one in a file importing the target moves up
//! [`IMPORTER_BOOST`]. It is applied after every other stage and drops nothing. The query vector is
//! the query embedding pulled [`TARGET_WEIGHT`] of the way toward the target's embedding (both
//! normalized), so chunks of the target's file are nearer even before the boost.

use ahash::AHashSet;
use serde::{Deserialize, Serialize};

/// Rank positions a hit in the target's own file moves up.
pub const SAME_FILE_BOOST: f32 = 5.0;
/// Rank positions a hit in a file importing the target moves up.
pub const IMPORTER_BOOST: f32 = 2.0;
/// How far the target's embedding pulls the query vector, relative to the query's own unit vector.
pub const TARGET_WEIGHT: f32 = 0.5;

/// The target of a `near` search: its file, the text its vector is built from, and the files
/// importing it directly.
pub struct NearScope {
    /// Repository-relative path of the target file.
    pub path: String,
    /// The target's symbol, signature and doc, embedded for the vector lane.
    pub text: String,
    /// Files importing the target file directly (runtime imports).
    pub importers: AHashSet<String>,
}

/// What the `near` boost did to a hit, in rank positions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NearEvidence {
    /// `same_file` (the hit is in the target's file) or `direct_importer` (a file importing it).
    pub reason: String,
    /// Rank positions the boost moved the hit up.
    pub boost: f32,
}

impl NearScope {
    /// The boost this hit's `path` earns, and why; `None` for a hit outside the target's file and
    /// its direct importers.
    pub fn evidence_for(&self, path: &str) -> Option<NearEvidence> {
        let (reason, boost) = if path == self.path {
            ("same_file", SAME_FILE_BOOST)
        } else if self.importers.contains(path) {
            ("direct_importer", IMPORTER_BOOST)
        } else {
            return None;
        };
        Some(NearEvidence {
            reason: reason.to_string(),
            boost,
        })
    }

    /// Rank positions the hit at `path` moves up: zero outside the target's file and its importers.
    pub fn boost_of(&self, path: &str) -> f32 {
        self.evidence_for(path).map_or(0.0, |evidence| evidence.boost)
    }
}

/// `query` pulled [`TARGET_WEIGHT`] of the way toward `target`, both normalized; `query` unchanged
/// when the vectors cannot be combined (another dimension, or an empty one).
pub fn combined(query: Vec<f32>, target: &[f32]) -> Vec<f32> {
    if query.is_empty() || query.len() != target.len() {
        return query;
    }
    let unit = |vector: &[f32]| -> Vec<f32> {
        let norm = vector.iter().fold(0.0_f32, |sum, value| sum + value * value).sqrt();
        if norm.is_finite() && norm > 0.0 {
            vector.iter().map(|value| value / norm).collect()
        } else {
            vector.to_vec()
        }
    };
    let query = unit(&query);
    let target = unit(target);
    let mut combined: Vec<f32> = query
        .iter()
        .zip(&target)
        .map(|(query, target)| query + TARGET_WEIGHT * target)
        .collect();
    let norm = combined.iter().fold(0.0_f32, |sum, value| sum + value * value).sqrt();
    if norm.is_finite() && norm > 0.0 {
        for value in &mut combined {
            *value /= norm;
        }
    }
    combined
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> NearScope {
        let mut importers = AHashSet::default();
        importers.insert("src/importer.rs".to_string());
        NearScope {
            path: "src/target.rs".to_string(),
            text: "target".to_string(),
            importers,
        }
    }

    #[test]
    fn the_targets_file_and_its_direct_importers_are_boosted_with_their_reason() {
        let near = scope();
        let same = near.evidence_for("src/target.rs").expect("same file");
        assert_eq!(same.reason, "same_file");
        assert_eq!(same.boost, SAME_FILE_BOOST);
        let importer = near.evidence_for("src/importer.rs").expect("importer");
        assert_eq!(importer.reason, "direct_importer");
        assert_eq!(importer.boost, IMPORTER_BOOST);
        assert!(near.evidence_for("src/elsewhere.rs").is_none());
        assert_eq!(near.boost_of("src/elsewhere.rs"), 0.0);
    }

    #[test]
    fn the_target_vector_pulls_the_query_toward_it_without_changing_its_dimension() {
        let query = vec![1.0, 0.0];
        let target = vec![0.0, 1.0];
        let mixed = combined(query, &target);
        assert_eq!(mixed.len(), 2);
        assert!(mixed[0] > 0.0 && mixed[1] > 0.0, "{mixed:?}");
        assert!(mixed[0] > mixed[1], "the query still leads: {mixed:?}");
        let norm = mixed.iter().fold(0.0_f32, |sum, value| sum + value * value).sqrt();
        assert!((norm - 1.0).abs() < 1e-5, "unit vector: {norm}");
        assert_eq!(combined(vec![1.0, 0.0], &[1.0, 0.0, 0.0]), vec![1.0, 0.0]);
    }
}
