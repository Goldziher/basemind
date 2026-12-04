use super::*;

fn newlines_of(source: &[u8]) -> Vec<usize> {
    memchr::memchr_iter(b'\n', source).collect()
}

#[test]
fn a_symbol_ends_on_the_line_of_its_last_byte() {
    let source = b"fn a() {\n}\nfn b() {}\n";
    let newlines = newlines_of(source);
    assert_eq!(
        end_line_of(&newlines, 1, 10, source.len()),
        2,
        "ends at the closing brace"
    );
    assert_eq!(end_line_of(&newlines, 3, 20, source.len()), 3, "a one-line symbol");
}

#[test]
fn a_span_that_includes_its_last_terminator_does_not_reach_the_next_line() {
    let source = b"fn a() {\n}\nfn b() {}\n";
    let newlines = newlines_of(source);
    assert_eq!(
        end_line_of(&newlines, 1, 11, source.len()),
        2,
        "the brace and its newline"
    );
    assert_eq!(
        end_line_of(&newlines, 3, 21, source.len()),
        3,
        "the last line and its newline"
    );
}

#[test]
fn an_end_past_the_file_or_an_empty_span_stays_on_its_first_line() {
    let source = b"a\nb";
    let newlines = newlines_of(source);
    assert_eq!(end_line_of(&newlines, 2, 99, source.len()), 2);
    assert_eq!(end_line_of(&newlines, 1, 0, source.len()), 1);
    assert_eq!(end_line_of(&[], 1, 0, 0), 1);
}

#[test]
fn metrics_are_copied_field_for_field_into_the_outline_row() {
    let metrics = OutlineMetrics::from(crate::extract::SymbolMetrics {
        lines: 200,
        params: 3,
        max_nesting: 4,
        cyclomatic: 17,
    });
    assert_eq!(
        (metrics.lines, metrics.params, metrics.max_nesting, metrics.cyclomatic),
        (200, 3, 4, 17)
    );
}
