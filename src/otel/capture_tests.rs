use super::*;

const VALID: &str = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";

#[test]
fn a_well_formed_traceparent_parses() {
    let context = parse_traceparent(VALID).expect("parses");
    assert_eq!(hex::encode(context.trace_id), "0af7651916cd43dd8448eb211c80319c");
    assert_eq!(hex::encode(context.span_id), "b7ad6b7169203331");
    assert!(context.sampled);
}

#[test]
fn the_sampled_flag_is_the_low_bit() {
    let context = parse_traceparent("00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-00").expect("parses");
    assert!(!context.sampled);
}

#[test]
fn malformed_traceparents_are_refused() {
    for text in [
        "",
        "garbage",
        "ff-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
        "00-00000000000000000000000000000000-b7ad6b7169203331-01",
        "00-0af7651916cd43dd8448eb211c80319c-0000000000000000-01",
        "00-0AF7651916CD43DD8448EB211C80319C-b7ad6b7169203331-01",
        "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331",
        "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01-extra",
        "00-0af7651916cd43dd8448eb211c80319-b7ad6b7169203331-01",
    ] {
        assert!(parse_traceparent(text).is_none(), "{text:?} was accepted");
    }
}

#[test]
fn a_later_version_may_carry_more_fields() {
    assert!(parse_traceparent("01-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01-more").is_some());
}

#[test]
fn the_exported_spans_and_fields_are_the_ones_the_engine_declares() {
    assert_eq!(
        ALLOWED_SPANS,
        [
            "command",
            "scan",
            "scan_phase",
            "scan_lane",
            "git_history_build",
            "embed_pass",
            "gc",
            "op"
        ]
    );
    assert_eq!(
        ALLOWED_FIELDS,
        ["workspace", "view", "phase", "lane", "op", "waited_ms"]
    );
}
