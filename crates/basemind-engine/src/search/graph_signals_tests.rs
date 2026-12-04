use super::*;

fn counts(proven: u32, name_unique: u32, name_only: u32) -> CallerCounts {
    CallerCounts {
        proven,
        name_unique,
        name_only,
    }
}

#[test]
fn a_definition_nobody_calls_gets_no_bonus() {
    assert_eq!(in_degree_bonus(CallerCounts::default()), 0.0);
}

#[test]
fn a_proven_edge_outweighs_an_unproven_one() {
    assert!(in_degree_bonus(counts(1, 0, 0)) > in_degree_bonus(counts(0, 1, 0)));
    assert!(in_degree_bonus(counts(0, 1, 0)) > in_degree_bonus(counts(0, 0, 1)));
}

#[test]
fn ten_name_only_sites_weigh_one_proven_site() {
    assert_eq!(counts(0, 0, 10).weighted(), counts(1, 0, 0).weighted());
}

#[test]
fn the_bonus_grows_with_in_degree_and_stops_at_the_ceiling() {
    assert!(in_degree_bonus(counts(10, 0, 0)) > in_degree_bonus(counts(2, 0, 0)));
    assert_eq!(in_degree_bonus(counts(u32::MAX, 0, 0)), MAX_IN_DEGREE_BONUS);
}

#[test]
fn a_site_is_counted_by_its_grade_and_an_unknown_grade_is_not() {
    let mut found = CallerCounts::default();
    for grade in [
        "same_file",
        "imported",
        "name_unique",
        "path_match",
        "name_only",
        "other",
    ] {
        found.add(grade);
    }
    assert_eq!(found, counts(2, 2, 1));
}

#[test]
fn a_list_of_keywords_gets_advice() {
    assert!(query_advice("parse config toml file load yaml settings default merge override env").is_some());
}

#[test]
fn a_sentence_a_short_query_and_an_identifier_get_none() {
    for query in [
        "where is the config file parsed and how are the defaults merged with the environment",
        "parse config",
        "parse_config_from_toml_file_with_defaults",
        "",
    ] {
        assert_eq!(query_advice(query), None, "{query:?}");
    }
}
