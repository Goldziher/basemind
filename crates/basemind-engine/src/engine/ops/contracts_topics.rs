//! Message-topic and Java/Rust stub reading behind `basemind code contracts` (#685), over plain
//! source text so it needs no index.
//!
//! A topic is named by a string literal handed to a producing or consuming call of a common client
//! library (`producer.send("t", ..)`, `ProducerRecord<>("t", ..)`, `@KafkaListener(topics = "t")`,
//! `nc.Publish("t", ..)`, `nc.Subscribe("t", ..)`, `consumer.subscribe(["t"])`). Its canonical id is
//! `topic::<name>`. A topic name that is not a plain literal (a variable, a format string) is skipped
//! and counted, never guessed. A consumer subscription with a wildcard (`orders.*`, `orders.>`) is
//! never linked to one topic: it is listed as ambiguous with every produced topic it matches.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use regex::Regex;

use crate::engine::types::contracts::{AmbiguousTopic, ContractSite, OrphanTopic, TopicLink};
use crate::path::RelPath;

/// The prefix of a contract id of a message topic.
const TOPIC_SCHEME: &str = "topic::";

/// Characters that make a literal a template or a pattern instead of one name.
const TEMPLATE_CHARS: &[char] = &['%', '{', '}', '$', ' '];

/// Calls whose presence in a file makes it worth reading for topics.
pub(super) const TOPIC_CALLEES: &[&str] = &[
    "send",
    "publish",
    "Publish",
    "PublishMsg",
    "produce",
    "Produce",
    "subscribe",
    "Subscribe",
    "QueueSubscribe",
    "ChanSubscribe",
    "ProducerRecord",
    "KafkaConsumer",
];

/// Words in an import that make a file worth reading for topics.
pub(super) const TOPIC_IMPORT_WORDS: &[&str] = &["kafka", "nats", "amqp", "pubsub"];

fn regexes(patterns: &[&str]) -> Vec<Regex> {
    patterns
        .iter()
        .map(|pattern| Regex::new(pattern).expect("topic pattern is valid"))
        .collect()
}

static PRODUCERS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    regexes(&[
        r#"ProducerRecord\s*(?:<[^>()]*>)?\s*\(\s*"([^"\n]*)""#,
        r#"\b(?:kafkaTemplate|KafkaTemplate|producer|Producer)\s*\.\s*send\s*\(\s*["']([^"'\n]*)["']"#,
        r#"\.\s*send\s*\(\s*\{\s*topic\s*:\s*["']([^"'\n]*)["']"#,
        r#"\.\s*(?:Publish|publish|PublishMsg|Produce|produce)\s*\(\s*["']([^"'\n]*)["']"#,
    ])
});

static CONSUMERS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    regexes(&[
        r#"@KafkaListener\s*\([^)]*?topics\s*=\s*\{?\s*"([^"\n]*)""#,
        r#"\.\s*(?:Subscribe|subscribe|QueueSubscribe|ChanSubscribe)\s*\(\s*["']([^"'\n]*)["']"#,
        r#"\.\s*subscribe\s*\(\s*\{\s*topics?\s*:\s*\[?\s*["']([^"'\n]*)["']"#,
        r#"\.\s*subscribe\s*\(\s*\[\s*["']([^"'\n]*)["']"#,
        r#"KafkaConsumer\s*\(\s*["']([^"'\n]*)["']"#,
    ])
});

static DYNAMIC: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    regexes(&[
        r#"\.\s*(?:Publish|publish|PublishMsg|Subscribe|subscribe|QueueSubscribe|Produce|produce)\s*\(\s*[A-Za-z_`]"#,
        r#"ProducerRecord\s*(?:<[^>()]*>)?\s*\(\s*[A-Za-z_]"#,
    ])
});

static JAVA_STUB: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b([A-Z]\w*)Grpc\s*\.\s*new(?:Blocking|Future|Reactor|Rx)?Stub\s*\(")
        .expect("java stub pattern is valid")
});

static RUST_STUB: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b([A-Z]\w*)Client\s*::\s*(?:new|connect|with_interceptor|with_origin)\s*\(")
        .expect("rust stub pattern is valid")
});

/// A topic named at a line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TopicUse {
    pub name: String,
    pub line: u32,
}

/// What one file produces to, consumes from, and could not name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct TopicScan {
    pub produced: Vec<TopicUse>,
    pub consumed: Vec<TopicUse>,
    /// Calls whose topic name is not a plain literal.
    pub dynamic: usize,
}

impl TopicScan {
    pub(super) fn is_empty(&self) -> bool {
        self.produced.is_empty() && self.consumed.is_empty() && self.dynamic == 0
    }
}

/// A file's scan.
#[derive(Debug, Clone)]
pub(super) struct TopicFile {
    pub path: RelPath,
    pub scan: TopicScan,
}

/// What [`link_topics`] found, each list in a stable order.
#[derive(Debug, Default)]
pub(super) struct TopicLinked {
    /// Distinct literal topic names seen.
    pub topics: usize,
    pub links: Vec<TopicLink>,
    pub orphan_producers: Vec<OrphanTopic>,
    pub orphan_consumers: Vec<OrphanTopic>,
    pub ambiguous: Vec<AmbiguousTopic>,
    pub dynamic: usize,
}

/// Byte offsets of every line start of `text`.
fn line_starts(text: &str) -> Vec<usize> {
    std::iter::once(0)
        .chain(text.match_indices('\n').map(|(at, _)| at + 1))
        .collect()
}

fn line_of(starts: &[usize], offset: usize) -> u32 {
    starts.partition_point(|&start| start <= offset) as u32
}

/// Whether `name` is one plain topic name rather than a template.
fn is_literal(name: &str) -> bool {
    !name.is_empty() && !name.contains(TEMPLATE_CHARS)
}

fn collect(patterns: &[Regex], text: &str, starts: &[usize], dynamic: &mut usize) -> Vec<TopicUse> {
    let mut found: Vec<TopicUse> = Vec::new();
    for pattern in patterns {
        for captures in pattern.captures_iter(text) {
            let (Some(whole), Some(name)) = (captures.get(0), captures.get(1)) else {
                continue;
            };
            if !is_literal(name.as_str()) {
                *dynamic += 1;
                continue;
            }
            found.push(TopicUse {
                name: name.as_str().to_owned(),
                line: line_of(starts, whole.start()),
            });
        }
    }
    found.sort_by(|a, b| a.line.cmp(&b.line).then_with(|| a.name.cmp(&b.name)));
    found.dedup();
    found
}

/// The topics `text` produces to and consumes from.
pub(super) fn scan_topics(text: &str) -> TopicScan {
    let starts = line_starts(text);
    let mut dynamic = 0;
    let produced = collect(&PRODUCERS, text, &starts, &mut dynamic);
    let consumed = collect(&CONSUMERS, text, &starts, &mut dynamic);
    dynamic += DYNAMIC
        .iter()
        .map(|pattern| pattern.find_iter(text).count())
        .sum::<usize>();
    TopicScan {
        produced,
        consumed,
        dynamic,
    }
}

/// The generated-stub constructors `text` holds, as `(service, line)`, for a language whose stubs
/// the call rows do not name the service of (Java `BillingGrpc.newBlockingStub`, Rust
/// `BillingClient::new`).
pub(super) fn scan_stubs(language: &str, text: &str) -> Vec<(String, u32)> {
    let pattern = match language {
        "java" => &*JAVA_STUB,
        "rust" => &*RUST_STUB,
        _ => return Vec::new(),
    };
    let starts = line_starts(text);
    let mut stubs: Vec<(String, u32)> = pattern
        .captures_iter(text)
        .filter_map(|captures| {
            let (whole, service) = (captures.get(0)?, captures.get(1)?);
            Some((service.as_str().to_owned(), line_of(&starts, whole.start())))
        })
        .collect();
    stubs.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    stubs.dedup();
    stubs
}

/// Whether a subscription names a pattern (`*` for one token, `>` for the rest of a dotted subject).
fn is_pattern(name: &str) -> bool {
    name.contains('*') || name.ends_with('>')
}

/// Whether the dotted subject `name` matches the subscription `pattern`.
fn subject_matches(pattern: &str, name: &str) -> bool {
    let mut names = name.split('.');
    for token in pattern.split('.') {
        match (token, names.next()) {
            (">", Some(_)) => return true,
            ("*", Some(_)) => {}
            (token, Some(part)) if token == part => {}
            _ => return false,
        }
    }
    names.next().is_none()
}

fn site(path: &RelPath, line: u32) -> ContractSite {
    ContractSite {
        path: path.clone(),
        line,
    }
}

fn sorted(mut sites: Vec<ContractSite>) -> Vec<ContractSite> {
    sites.sort_by(|a, b| a.path.cmp(&b.path).then(a.line.cmp(&b.line)));
    sites.dedup();
    sites
}

fn id_of(name: &str) -> String {
    format!("{TOPIC_SCHEME}{name}")
}

/// Links the producers of `files` to their consumers by topic name.
pub(super) fn link_topics(files: &[TopicFile]) -> TopicLinked {
    let mut producers: BTreeMap<&str, Vec<ContractSite>> = BTreeMap::new();
    let mut consumers: BTreeMap<&str, Vec<ContractSite>> = BTreeMap::new();
    let mut patterns: Vec<(&str, ContractSite)> = Vec::new();
    let mut dynamic = 0;
    for file in files {
        dynamic += file.scan.dynamic;
        for used in &file.scan.produced {
            if is_pattern(&used.name) {
                dynamic += 1;
            } else {
                producers
                    .entry(&used.name)
                    .or_default()
                    .push(site(&file.path, used.line));
            }
        }
        for used in &file.scan.consumed {
            let here = site(&file.path, used.line);
            if is_pattern(&used.name) {
                patterns.push((&used.name, here));
            } else {
                consumers.entry(&used.name).or_default().push(here);
            }
        }
    }

    let mut linked = TopicLinked {
        dynamic,
        ..TopicLinked::default()
    };
    let mut covered: BTreeSet<&str> = BTreeSet::new();
    patterns.sort_by(|a, b| a.1.path.cmp(&b.1.path).then(a.1.line.cmp(&b.1.line)).then(a.0.cmp(b.0)));
    for (pattern, consumer) in patterns {
        let candidates: Vec<&str> = producers
            .keys()
            .copied()
            .filter(|name| subject_matches(pattern, name))
            .collect();
        covered.extend(candidates.iter().copied());
        linked.ambiguous.push(AmbiguousTopic {
            consumer,
            pattern: pattern.to_owned(),
            candidates: candidates.into_iter().map(id_of).collect(),
        });
    }

    let names: BTreeSet<&str> = producers.keys().chain(consumers.keys()).copied().collect();
    linked.topics = names.len();
    for name in names {
        let made = producers.remove(name).map(sorted);
        let read = consumers.remove(name).map(sorted);
        match (made, read) {
            (Some(producers), Some(consumers)) => linked.links.push(TopicLink {
                id: id_of(name),
                producers,
                consumers,
            }),
            (Some(evidence), None) if !covered.contains(name) => linked.orphan_producers.push(OrphanTopic {
                id: id_of(name),
                evidence,
            }),
            (None, Some(evidence)) => linked.orphan_consumers.push(OrphanTopic {
                id: id_of(name),
                evidence,
            }),
            _ => {}
        }
    }
    linked
}

#[cfg(test)]
#[path = "contracts_topics_tests.rs"]
mod tests;
