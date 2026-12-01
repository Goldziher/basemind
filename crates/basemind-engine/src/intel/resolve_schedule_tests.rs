use super::*;

fn items(spec: &[(&'static str, u64)]) -> Vec<Item<&'static str>> {
    spec.iter()
        .enumerate()
        .map(|(index, &(key, weight))| Item { index, key, weight })
        .collect()
}

#[test]
fn files_sharing_a_key_form_one_group_led_by_the_first() {
    let groups = plan(items(&[("a", 5), ("b", 5), ("a", 5), ("a", 5)]));
    assert_eq!(groups, vec![vec![0, 2, 3], vec![1]]);
}

#[test]
fn groups_run_heaviest_first_and_ties_keep_chunk_order() {
    let groups = plan(items(&[("small", 1), ("huge", 900), ("mid", 40), ("also-mid", 40)]));
    assert_eq!(groups, vec![vec![1], vec![2], vec![3], vec![0]]);
}

#[test]
fn every_item_lands_in_exactly_one_group() {
    let spec: Vec<(&'static str, u64)> = (0..200)
        .map(|i| (["x", "y", "z", "w", "v"][i % 5], (i * 7 % 13) as u64))
        .collect();
    let mut seen: Vec<usize> = plan(items(&spec)).into_iter().flatten().collect();
    seen.sort_unstable();
    assert_eq!(seen, (0..200).collect::<Vec<_>>());
}

#[test]
fn an_empty_chunk_has_an_empty_plan() {
    assert!(plan(items(&[])).is_empty());
}
