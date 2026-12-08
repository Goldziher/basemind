//! What a tool caller types into a query: the `path` filter, the scan and document glob lists, the
//! `code_grep` regex (literal and regex forms, with the line-anchored flags the tool sets) and its
//! trigram prefilter, the fuzzy needle of `find_files` and `code_symbols`, and the whole-identifier
//! finder. The input is split at its first newline into a needle and a haystack.
//! Invariants: no panic, no hang, no allocation beyond the input times a small factor; a filter
//! without `*` is a byte prefix; a literal escaped for the regex always compiles; a whole-word hit
//! is the needle.

#![no_main]

use basemind_engine::config::rules;
use basemind_engine::index::grep_bloom::Needle;
use basemind_engine::path_filter::PathFilter;
use basemind_engine::textmatch::{find_whole, find_whole_segment};
use basemind_fuzz_engine::MAX_INPUT_BYTES;
use libfuzzer_sys::fuzz_target;
use memchr::memmem::Finder;
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};

const QUERY_MAX_BYTES: usize = 1 << 16;
const SAMPLE_PATHS: [&str; 4] = ["src/lib.rs", "docs/guide.md", "a/b/c/d.tsx", ""];

fn path_filter(needle: &str) {
    let Ok(filter) = PathFilter::parse(needle) else {
        return;
    };
    assert_eq!(filter.as_str(), needle);
    for path in SAMPLE_PATHS.iter().map(|p| p.as_bytes()).chain([needle.as_bytes()]) {
        let kept = filter.matches(path);
        if !filter.is_glob() {
            assert_eq!(
                kept,
                path.starts_with(needle.as_bytes()),
                "prefix {needle:?} on {path:?}"
            );
        }
    }
}

fn globs(needle: &str) {
    assert!(!rules::expand_pattern(needle).is_empty(), "no expansion for {needle:?}");
    if let Ok(set) = rules::compile_patterns(needle.lines()) {
        for path in SAMPLE_PATHS {
            let _ = set.is_match(path);
        }
    }
    if let Ok(set) = rules::compile_rules(needle.lines()) {
        for path in SAMPLE_PATHS {
            let _ = set.is_match(path);
        }
    }
}

fn grep_regex(needle: &str, haystack: &str) {
    let build = |source: &str| regex::RegexBuilder::new(source).multi_line(true).crlf(true).build();
    let literal = regex::escape(needle);
    let compiled = build(&literal).expect("an escaped literal is a valid regex");
    let _ = Needle::compile(&literal);
    if !needle.is_empty() {
        let found = compiled.find(haystack);
        assert_eq!(
            found.is_some(),
            haystack.contains(needle),
            "literal {needle:?} in {haystack:?}"
        );
    }
    if let Ok(regex) = build(needle) {
        let _ = Needle::compile(needle);
        let _ = regex.find_iter(haystack).take(64).count();
    }
}

fn fuzzy(needle: &str, haystack: &str) {
    let pattern = Pattern::parse(needle, CaseMatching::Ignore, Normalization::Smart);
    let mut matcher = Matcher::new(Config::DEFAULT.match_paths());
    let mut buffer = Vec::new();
    for candidate in SAMPLE_PATHS.iter().copied().chain([haystack]) {
        let _ = pattern.score(Utf32Str::new(candidate, &mut buffer), &mut matcher);
    }
}

fn whole_words(needle: &str, haystack: &str) {
    if needle.is_empty() {
        return;
    }
    let finder = Finder::new(needle.as_bytes());
    for found in [
        find_whole(haystack.as_bytes(), &finder),
        find_whole_segment(haystack.as_bytes(), &finder),
    ] {
        if let Some(at) = found {
            assert_eq!(
                haystack.as_bytes().get(at..at + needle.len()),
                Some(needle.as_bytes()),
                "whole-word hit of {needle:?} at {at} in {haystack:?}"
            );
        }
    }
}

fuzz_target!(|data: &[u8]| {
    if data.len() > QUERY_MAX_BYTES.min(MAX_INPUT_BYTES) {
        return;
    }
    let lossy = String::from_utf8_lossy(data);
    let text: &str = &lossy;
    let (needle, haystack) = text.split_once('\n').unwrap_or((text, ""));
    path_filter(needle);
    globs(needle);
    grep_regex(needle, haystack);
    fuzzy(needle, haystack);
    whole_words(needle, haystack);
});
