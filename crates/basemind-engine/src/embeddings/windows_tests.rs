use super::*;

fn text_of(tokens: usize) -> String {
    "x".repeat(tokens * CHARS_PER_TOKEN)
}

fn sizes(texts: &[String], max_texts: usize, max_tokens: usize) -> Vec<usize> {
    let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
    plan_windows(&refs, max_texts, max_tokens)
        .into_iter()
        .map(|w| w.len())
        .collect()
}

#[test]
fn estimated_tokens_is_clamped_to_the_model_window() {
    assert_eq!(estimated_tokens(""), 1);
    assert_eq!(estimated_tokens("ab"), 1);
    assert_eq!(estimated_tokens("abcd"), 2);
    assert_eq!(estimated_tokens(&text_of(100)), 100);
    assert_eq!(estimated_tokens(&text_of(5000)), MODEL_MAX_TOKENS);
}

#[test]
fn no_texts_plan_no_windows() {
    assert!(plan_windows(&[], 8, 4096).is_empty());
}

#[test]
fn the_text_count_caps_a_window() {
    let texts = vec![text_of(1); 5];
    assert_eq!(sizes(&texts, 2, usize::MAX), vec![2, 2, 1]);
    assert_eq!(sizes(&texts, 0, usize::MAX), vec![1; 5]);
    assert_eq!(sizes(&texts, 32, usize::MAX), vec![5]);
}

#[test]
fn the_padded_token_budget_caps_a_window() {
    let texts = vec![text_of(500); 10];
    assert_eq!(sizes(&texts, 32, DEFAULT_BATCH_TOKENS), vec![8, 2]);
    assert_eq!(sizes(&texts, 32, 1000), vec![2; 5]);
}

#[test]
fn padding_to_the_longest_text_counts_against_the_budget() {
    let texts = vec![text_of(10), text_of(10), text_of(400), text_of(10)];
    // 3 texts padded to 400 tokens is 1200 positions, over a budget of 1000.
    assert_eq!(sizes(&texts, 32, 1000), vec![2, 2]);
}

#[test]
fn a_text_over_the_budget_still_gets_its_own_window() {
    let texts = vec![text_of(500), text_of(500), text_of(500)];
    assert_eq!(sizes(&texts, 32, 10), vec![1, 1, 1]);
}

#[test]
fn windows_cover_the_texts_in_order_exactly_once() {
    let texts: Vec<String> = [3, 300, 20, 500, 1, 1, 400, 7].iter().map(|n| text_of(*n)).collect();
    let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
    let windows = plan_windows(&refs, 3, 900);
    let mut next = 0;
    for window in &windows {
        assert_eq!(window.start, next);
        assert!(!window.is_empty());
        next = window.end;
    }
    assert_eq!(next, texts.len());
}

#[test]
fn next_window_starts_where_asked_and_honours_the_budget_it_is_given() {
    let texts = vec![text_of(500); 6];
    let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
    assert_eq!(next_window(&refs, 0, 32, 4096), 0..6);
    assert_eq!(next_window(&refs, 2, 32, 1000), 2..4);
    assert_eq!(next_window(&refs, 5, 32, 10), 5..6);
}
