use super::*;
use clap::{CommandFactory, Parser};

#[derive(Parser)]
struct Wrapper {
    #[command(flatten)]
    args: InitArgs,
}

/// `--with` / `--without` must accept and advertise every `Capability`, so the help cannot drift.
#[test]
fn capability_flags_cover_every_capability_slug() {
    let mut cmd = Wrapper::command();
    let help = cmd.render_long_help().to_string();
    for cap in Capability::ALL {
        let slug = cap.slug();
        assert!(help.contains(slug), "help omits `{slug}`");
        let parsed = Wrapper::try_parse_from(["x", "--with", slug, "--without", slug]).expect("slug accepted");
        assert_eq!(parsed.args.with, [slug]);
    }
    assert!(Wrapper::try_parse_from(["x", "--with", "bogus"]).is_err());
}

/// Uncommenting every `# key = value` line of the scaffold must yield a config that parses and
/// validates, so a documented key that drifts from the schema fails here.
#[test]
fn scaffold_examples_parse_when_uncommented() {
    let mut uncommented = String::new();
    for line in INIT_SCAFFOLD_TOML.lines() {
        let candidate = line.strip_prefix("# ").unwrap_or(line);
        let is_example = line.starts_with("# ")
            && !candidate.starts_with(' ')
            && (candidate.starts_with('[') || toml::from_str::<toml::Table>(candidate).is_ok_and(|t| !t.is_empty()));
        uncommented.push_str(if is_example { candidate } else { line });
        uncommented.push('\n');
    }
    let cfg = config::parse_str(&uncommented).expect("uncommented scaffold parses and validates");
    assert_eq!(
        cfg.languages.len(),
        2,
        "language examples are live: {:?}",
        cfg.languages
    );
    assert!(cfg.languages["jinja2"].preload);
    assert!(!cfg.languages["vimdoc"].enabled);
    assert_eq!(cfg.documents.max_file_bytes, 52_428_800);
    assert!(cfg.scan.floor_allow.is_empty());
}

#[test]
fn splice_appends_block_when_no_markers() {
    let out = splice_block(
        Some("# Title\n\nbody\n"),
        "<!-- BEGIN basemind (managed by `basemind init`) -->\nX\n<!-- END basemind -->\n",
    )
    .expect("well-formed input splices");
    assert!(out.starts_with("# Title\n\nbody\n"), "user content preserved");
    assert_eq!(out.matches(BEGIN_MARKER).count(), 1);
}

#[test]
fn splice_replaces_in_place_and_is_idempotent() {
    let block = format!("{BEGIN_MARKER}\nv2\n{END_MARKER}\n");
    let before = format!("intro\n\n{BEGIN_MARKER}\nv1\n{END_MARKER}\n\noutro\n");
    let after = splice_block(Some(&before), &block).expect("well-formed input splices");
    assert_eq!(after.matches(BEGIN_MARKER).count(), 1, "no duplicate block");
    assert!(after.contains("v2") && !after.contains("v1"), "content replaced");
    assert!(
        after.contains("intro") && after.contains("outro"),
        "surrounding content kept"
    );
    // ~keep Re-splicing the same block is a fixpoint.
    assert_eq!(splice_block(Some(&after), &block).expect("fixpoint"), after);
}

#[test]
fn splice_bails_on_orphaned_begin_marker() {
    // ~keep A lone BEGIN (END deleted by hand) must NOT append a second block — that would
    // ~keep leave a two-BEGIN/one-END state a later run could collapse, eating user content.
    let block = format!("{BEGIN_MARKER}\nv2\n{END_MARKER}\n");
    let orphaned = format!("intro\n{BEGIN_MARKER}\nv1\nno end here\noutro\n");
    assert!(
        splice_block(Some(&orphaned), &block).is_err(),
        "orphaned BEGIN must bail"
    );
}

#[test]
fn splice_bails_on_reversed_and_doubled_markers() {
    let block = format!("{BEGIN_MARKER}\nv2\n{END_MARKER}\n");
    // ~keep END before BEGIN — bounds are inverted, refuse to guess.
    let reversed = format!("{END_MARKER}\nstray\n{BEGIN_MARKER}\n");
    assert!(
        splice_block(Some(&reversed), &block).is_err(),
        "reversed markers must bail"
    );
    // ~keep Two BEGINs before the END — ambiguous which block to replace.
    let doubled = format!("{BEGIN_MARKER}\na\n{BEGIN_MARKER}\nb\n{END_MARKER}\n");
    assert!(splice_block(Some(&doubled), &block).is_err(), "doubled BEGIN must bail");
}

#[test]
fn splice_converges_to_fixpoint_on_crlf_file() {
    // ~keep A CRLF-authored rules file must reach a byte-stable fixpoint so `--print` stops
    // ~keep reporting a pending change and re-runs are no-ops (idempotency contract).
    let block = format!("{BEGIN_MARKER}\nv2\n{END_MARKER}\n");
    let crlf = format!("intro\r\n{BEGIN_MARKER}\r\nv1\r\n{END_MARKER}\r\noutro\r\n");
    let once = splice_block(Some(&crlf), &block).expect("first splice");
    let twice = splice_block(Some(&once), &block).expect("second splice");
    assert_eq!(once, twice, "CRLF file must converge to a fixpoint");
    assert_eq!(once.matches(BEGIN_MARKER).count(), 1, "single block");
    assert!(once.contains("outro"), "trailing user content kept");
}

#[test]
fn none_target_skips_rules() {
    assert!(matches!(
        resolve_rules_plan(Path::new("/nonexistent"), RulesTarget::None, false),
        RulesPlan::Skip
    ));
}

#[test]
fn auto_never_targets_a_committed_file() {
    // ~keep The non-interactive Auto fallback must resolve to a gitignored *.local.md sibling,
    // ~keep never the committed CLAUDE.md / AGENTS.md.
    let dir = tempfile::tempdir().expect("tempdir");
    match resolve_rules_plan(dir.path(), RulesTarget::Auto, false) {
        RulesPlan::Delimited(path) => assert_eq!(
            path.file_name().and_then(|n| n.to_str()),
            Some("CLAUDE.local.md"),
            "fresh repo Auto must land in CLAUDE.local.md, got {}",
            path.display()
        ),
        other => panic!("expected a delimited CLAUDE.local.md plan, got {other:?}"),
    }

    std::fs::write(dir.path().join("AGENTS.md"), "# Agents\n").expect("seed AGENTS.md");
    match resolve_rules_plan(dir.path(), RulesTarget::Auto, false) {
        RulesPlan::Delimited(path) => assert_eq!(
            path.file_name().and_then(|n| n.to_str()),
            Some("AGENTS.local.md"),
            "an AGENTS.md-only repo must land in AGENTS.local.md, got {}",
            path.display()
        ),
        other => panic!("expected a delimited AGENTS.local.md plan, got {other:?}"),
    }
}

#[test]
fn explicit_local_and_committed_targets_resolve_to_their_files() {
    let root = Path::new("/nonexistent");
    let name = |plan: RulesPlan| match plan {
        RulesPlan::Delimited(path) => path.file_name().and_then(|n| n.to_str()).map(str::to_owned),
        other => panic!("expected delimited plan, got {other:?}"),
    };
    assert_eq!(
        name(resolve_rules_plan(root, RulesTarget::ClaudeLocal, false)).as_deref(),
        Some("CLAUDE.local.md")
    );
    assert_eq!(
        name(resolve_rules_plan(root, RulesTarget::Claude, false)).as_deref(),
        Some("CLAUDE.md")
    );
    assert_eq!(
        name(resolve_rules_plan(root, RulesTarget::AgentsLocal, false)).as_deref(),
        Some("AGENTS.local.md")
    );
    assert_eq!(
        name(resolve_rules_plan(root, RulesTarget::Agents, false)).as_deref(),
        Some("AGENTS.md")
    );
}

#[test]
fn auto_resolves_to_ai_rulez_local_when_ai_rulez_owns_governance() {
    // ~keep When `.ai-rulez/config.toml` is present, Auto must route to the gitignored
    // ~keep `.ai-rulez/local/` tree, never the committed `.ai-rulez/rules/` one — the whole
    // ~keep point of `AiRulezLocal` is that Auto never writes a committed file unasked.
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(dir.path().join(".ai-rulez")).expect("mkdir .ai-rulez");
    std::fs::write(dir.path().join(".ai-rulez").join("config.toml"), "").expect("seed config.toml");

    match resolve_rules_plan(dir.path(), RulesTarget::Auto, false) {
        RulesPlan::AiRulez(path) => assert_eq!(
            path,
            dir.path()
                .join(".ai-rulez")
                .join("local")
                .join("rules")
                .join("basemind-usage.md"),
            "Auto with ai-rulez present must resolve to the local rule tree"
        ),
        other => panic!("expected an AiRulez plan, got {other:?}"),
    }

    assert_eq!(
        resolve_rules_target(dir.path(), &InitArgs::default()).expect("resolve target"),
        RulesTarget::AiRulezLocal,
        "resolve_rules_target must also route to AiRulezLocal, not the committed AiRulez"
    );
}

#[test]
fn explicit_ai_rulez_and_ai_rulez_local_resolve_to_their_own_files() {
    let root = Path::new("/nonexistent");
    match resolve_rules_plan(root, RulesTarget::AiRulez, false) {
        RulesPlan::AiRulez(path) => {
            assert_eq!(path, root.join(".ai-rulez").join("rules").join("basemind-usage.md"))
        }
        other => panic!("expected an AiRulez plan, got {other:?}"),
    }
    match resolve_rules_plan(root, RulesTarget::AiRulezLocal, false) {
        RulesPlan::AiRulez(path) => assert_eq!(
            path,
            root.join(".ai-rulez")
                .join("local")
                .join("rules")
                .join("basemind-usage.md")
        ),
        other => panic!("expected an AiRulez plan, got {other:?}"),
    }
}
