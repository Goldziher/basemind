//! A rule file is repository content: whatever it holds, `parse` returns a migration or an error.

use proptest::prelude::*;

use super::*;

/// A TOML basic string of `text`: JSON's escapes are TOML's.
fn toml_string(text: &str) -> String {
    serde_json::to_string(text).expect("a string encodes")
}

fn rule_file(target: &str, pattern: &str, glob: &str) -> String {
    format!(
        "[[rule]]\nname = \"r\"\ninclude = [{}]\nmatch = [{{ {target} = {} }}]\n",
        toml_string(glob),
        toml_string(pattern)
    )
}

proptest! {
    #[test]
    fn parsing_any_text_returns_a_migration_or_an_error(text in "(?s).{0,300}") {
        let _ = parse("m", &text);
    }

    #[test]
    fn parsing_a_rule_with_any_pattern_or_glob_returns_a_migration_or_an_error(
        target in prop::sample::select(vec!["call", "import", "identifier", "text"]),
        pattern in "(?s).{0,64}",
        glob in "(?s).{0,32}",
    ) {
        if let Ok(migration) = parse("m", &rule_file(target, &pattern, &glob)) {
            for rule in &migration.rules {
                let _ = rule.selects("src/lib.rs");
                let _ = rule.reads_text();
            }
        }
    }

    #[test]
    fn parsing_a_rule_file_with_any_name_returns_a_migration_or_an_error(name in "(?s).{0,32}", rule in "(?s).{0,32}") {
        let text = format!("[[rule]]\nname = {}\nmatch = [{{ call = \"old\" }}]\n", toml_string(&rule));
        let _ = parse(&name, &text);
    }
}
