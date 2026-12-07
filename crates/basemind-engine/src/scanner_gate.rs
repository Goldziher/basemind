//! The include/exclude gate a scan uses for its document and code-embed sets.
//!
//! Split out of `scanner_filter.rs` (which sits at the module cap): the gate is a small, self-
//! contained glob pair that changes for a different reason than path filtering does.

use crate::config::rules::{RuleSet, compile_rules};
use crate::scanner::ScanError;

/// Include/exclude pair precompiled once per scan. An absent include means "everything"; exclude
/// always wins.
#[derive(Default)]
pub(crate) struct Gate {
    include: Option<RuleSet>,
    exclude: Option<RuleSet>,
}

impl Gate {
    pub(crate) fn build(include: &[String], exclude: &[String]) -> Result<Self, ScanError> {
        let compile = |list: &[String]| -> Result<Option<RuleSet>, ScanError> {
            if list.is_empty() {
                return Ok(None);
            }
            compile_rules(list.iter().map(String::as_str))
                .map(Some)
                .map_err(ScanError::BadGlob)
        };
        Ok(Self {
            include: compile(include)?,
            exclude: compile(exclude)?,
        })
    }

    pub(crate) fn allows(&self, key: &str) -> bool {
        !self.exclude.as_ref().is_some_and(|e| e.is_match(key)) && self.include.as_ref().is_none_or(|i| i.is_match(key))
    }
}
