//! Topic and stub reading over plain text, and the producer/consumer linking.

use super::*;

fn names(uses: &[TopicUse]) -> Vec<(&str, u32)> {
    uses.iter().map(|used| (used.name.as_str(), used.line)).collect()
}

fn file(path: &str, text: &str) -> TopicFile {
    TopicFile {
        path: RelPath::from(path),
        scan: scan_topics(text),
    }
}

#[test]
fn producers_of_the_common_client_libraries_are_read_with_their_lines() {
    let java = "class A {\n  void f() {\n    new ProducerRecord<>(\"orders\", key, value);\n    kafkaTemplate.send(\"audit\", value);\n  }\n}\n";
    let go = "func f() {\n\tnc.Publish(\"events.created\", data)\n}\n";
    let ts = "await producer.send({ topic: 'billing', messages: [] });\nbus.publish('alerts', body);\n";
    assert_eq!(names(&scan_topics(java).produced), [("orders", 3), ("audit", 4)]);
    assert_eq!(names(&scan_topics(go).produced), [("events.created", 2)]);
    assert_eq!(names(&scan_topics(ts).produced), [("billing", 1), ("alerts", 2)]);
}

#[test]
fn consumers_of_the_common_client_libraries_are_read_with_their_lines() {
    let java =
        "@KafkaListener(id = \"x\", topics = \"orders\")\nvoid on() {}\n@KafkaListener(topics = {\"a\", \"b\"})\n";
    let go = "nc.Subscribe(\"events.created\", handler)\nnc.QueueSubscribe(\"jobs\", \"q\", h)\n";
    let py = "c = KafkaConsumer('billing')\nc2.subscribe(['alerts'])\n";
    let ts = "await consumer.subscribe({ topic: 'audit' });\n";
    assert_eq!(names(&scan_topics(java).consumed), [("orders", 1), ("a", 3)]);
    assert_eq!(names(&scan_topics(go).consumed), [("events.created", 1), ("jobs", 2)]);
    assert_eq!(names(&scan_topics(py).consumed), [("billing", 1), ("alerts", 2)]);
    assert_eq!(names(&scan_topics(ts).consumed), [("audit", 1)]);
}

#[test]
fn a_topic_that_is_not_a_plain_literal_is_skipped_and_counted() {
    let text = "nc.Publish(subject, data)\nproducer.send(\"orders-%s\", v)\nbus.publish(`x-${id}`)\nnc.Subscribe(name, h)\nnc.Publish(\"ok\", d)\n";
    let scan = scan_topics(text);
    assert_eq!(names(&scan.produced), [("ok", 5)]);
    assert!(scan.consumed.is_empty());
    assert_eq!(scan.dynamic, 4);
}

#[test]
fn text_without_a_topic_call_scans_empty() {
    assert!(scan_topics("fn main() { cache.get(key); socket.send(data); }\n").is_empty());
}

#[test]
fn java_and_rust_stub_constructors_name_their_service() {
    let java = "var stub = BillingGrpc.newBlockingStub(channel);\nvar f = LedgerGrpc.newFutureStub(channel);\n";
    let rust = "let c = BillingClient::connect(url).await?;\nlet r = RedisClient::new();\n";
    assert_eq!(
        scan_stubs("java", java),
        [("Billing".to_string(), 1), ("Ledger".to_string(), 2)]
    );
    assert_eq!(
        scan_stubs("rust", rust),
        [("Billing".to_string(), 1), ("Redis".to_string(), 2)]
    );
    assert!(scan_stubs("go", java).is_empty());
}

#[test]
fn subject_patterns_match_one_token_or_the_rest() {
    for (pattern, name, want) in [
        ("orders.*", "orders.created", true),
        ("orders.*", "orders.created.v2", false),
        ("orders.*", "orders", false),
        ("orders.>", "orders.created.v2", true),
        ("orders.>", "orders", false),
        ("orders.created", "orders.created", true),
        ("orders.created", "orders.void", false),
    ] {
        assert_eq!(subject_matches(pattern, name), want, "{pattern} vs {name}");
    }
}

#[test]
fn producers_and_consumers_link_by_name_and_the_rest_are_orphans() {
    let files = [
        file("a/pub.go", "nc.Publish(\"orders\", d)\nnc.Publish(\"audit\", d)\n"),
        file("b/sub.go", "nc.Subscribe(\"orders\", h)\nnc.Subscribe(\"ghost\", h)\n"),
    ];
    let linked = link_topics(&files);
    assert_eq!(linked.topics, 3);
    assert_eq!(linked.links.len(), 1);
    assert_eq!(linked.links[0].id, "topic::orders");
    assert_eq!(linked.links[0].producers[0].path, RelPath::from("a/pub.go"));
    assert_eq!(linked.links[0].consumers[0].path, RelPath::from("b/sub.go"));
    assert_eq!(linked.orphan_producers.len(), 1);
    assert_eq!(linked.orphan_producers[0].id, "topic::audit");
    assert_eq!(linked.orphan_producers[0].evidence[0].line, 2);
    assert_eq!(linked.orphan_consumers.len(), 1);
    assert_eq!(linked.orphan_consumers[0].id, "topic::ghost");
    assert!(linked.ambiguous.is_empty());
}

#[test]
fn a_wildcard_subscription_is_ambiguous_and_never_linked_to_one_topic() {
    let files = [
        file(
            "a/pub.go",
            "nc.Publish(\"orders.created\", d)\nnc.Publish(\"orders.void\", d)\nnc.Publish(\"audit\", d)\n",
        ),
        file("b/sub.go", "nc.Subscribe(\"orders.*\", h)\n"),
    ];
    let linked = link_topics(&files);
    assert!(linked.links.is_empty());
    assert_eq!(linked.ambiguous.len(), 1);
    assert_eq!(linked.ambiguous[0].pattern, "orders.*");
    assert_eq!(
        linked.ambiguous[0].candidates,
        ["topic::orders.created", "topic::orders.void"]
    );
    let orphans: Vec<&str> = linked.orphan_producers.iter().map(|o| o.id.as_str()).collect();
    assert_eq!(orphans, ["topic::audit"], "a topic a wildcard reaches is not an orphan");
    assert!(linked.orphan_consumers.is_empty());
}

#[test]
fn dynamic_names_across_files_are_summed() {
    let files = [
        file("a.go", "nc.Publish(subject, d)\n"),
        file("b.go", "nc.Subscribe(subject, h)\n"),
    ];
    let linked = link_topics(&files);
    assert_eq!(linked.dynamic, 2);
    assert_eq!(linked.topics, 0);
}
