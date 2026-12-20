use super::ResolveTouch;

#[test]
fn a_pass_that_only_embedded_documents_skips_the_resolve_lane() {
    assert!(ResolveTouch::default().skips_resolve());
}

#[test]
fn anything_the_resolve_lane_reads_keeps_it_running() {
    let touches = [
        ResolveTouch {
            force_resolve: true,
            ..ResolveTouch::default()
        },
        ResolveTouch {
            code_updated: 1,
            ..ResolveTouch::default()
        },
        ResolveTouch {
            removed: 1,
            ..ResolveTouch::default()
        },
        ResolveTouch {
            other: 1,
            ..ResolveTouch::default()
        },
        ResolveTouch {
            external_touched: true,
            ..ResolveTouch::default()
        },
        ResolveTouch {
            probed_rels: true,
            ..ResolveTouch::default()
        },
    ];
    for touch in touches {
        assert!(!touch.skips_resolve(), "{touch:?}");
    }
}
