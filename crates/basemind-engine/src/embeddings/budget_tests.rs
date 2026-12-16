use super::*;

const MB: u64 = 1024 * 1024;
const BASE_HIDDEN: usize = 768;

fn ceiling_mb(mb: u64) -> Option<u64> {
    Some(mb * MB)
}

#[test]
fn no_ceiling_keeps_the_configured_plan() {
    assert_eq!(
        plan(None, BASE_HIDDEN, 4096, 3),
        EmbedPlan {
            batch_tokens: 4096,
            concurrency: 3
        }
    );
}

#[test]
fn a_roomy_ceiling_keeps_the_configured_plan() {
    assert_eq!(
        plan(ceiling_mb(64 * 1024), BASE_HIDDEN, 4096, 3),
        EmbedPlan {
            batch_tokens: 4096,
            concurrency: 3
        }
    );
}

#[test]
fn a_tight_ceiling_shrinks_the_batch_before_the_concurrency() {
    let room = 3 * 2048 * bytes_per_position(BASE_HIDDEN);
    let planned = plan(Some(weight_bytes(BASE_HIDDEN) + room), BASE_HIDDEN, 4096, 3);
    assert_eq!(
        planned,
        EmbedPlan {
            batch_tokens: 2048,
            concurrency: 3
        }
    );
}

#[test]
fn a_ceiling_under_the_floor_batch_drops_concurrency() {
    let room = 2 * MIN_BATCH_TOKENS as u64 * bytes_per_position(BASE_HIDDEN);
    let planned = plan(Some(weight_bytes(BASE_HIDDEN) + room), BASE_HIDDEN, 4096, 4);
    assert_eq!(
        planned,
        EmbedPlan {
            batch_tokens: MIN_BATCH_TOKENS,
            concurrency: 2
        }
    );
}

#[test]
fn a_ceiling_under_the_weights_still_plans_the_floor_on_one_call() {
    let planned = plan(Some(MB), BASE_HIDDEN, 4096, 4);
    assert_eq!(
        planned,
        EmbedPlan {
            batch_tokens: MIN_BATCH_TOKENS,
            concurrency: 1
        }
    );
}

#[test]
fn a_configured_budget_under_the_floor_is_never_raised() {
    assert_eq!(plan(Some(MB), BASE_HIDDEN, 100, 2).batch_tokens, 100);
}

#[test]
fn a_wider_model_plans_smaller_calls_under_the_same_ceiling() {
    let ceiling = ceiling_mb(2 * 1024);
    let base = plan(ceiling, BASE_HIDDEN, 16_384, 2);
    let large = plan(ceiling, 1024, 16_384, 2);
    assert!(large.batch_tokens < base.batch_tokens, "{large:?} vs {base:?}");
}

#[test]
fn zero_threads_and_zero_tokens_count_as_one() {
    let planned = plan(None, BASE_HIDDEN, 0, 0);
    assert_eq!(
        planned,
        EmbedPlan {
            batch_tokens: 1,
            concurrency: 1
        }
    );
}

#[test]
fn next_budget_halves_near_the_ceiling_down_to_the_floor() {
    let near = (Some(95), Some(100));
    assert_eq!(next_budget(4096, 4096, near.0, near.1), 2048);
    assert_eq!(next_budget(600, 4096, near.0, near.1), MIN_BATCH_TOKENS);
    assert_eq!(next_budget(MIN_BATCH_TOKENS, 4096, near.0, near.1), MIN_BATCH_TOKENS);
}

#[test]
fn next_budget_grows_back_with_room_up_to_the_configured_budget() {
    assert_eq!(next_budget(1024, 4096, Some(10), Some(100)), 1280);
    assert_eq!(next_budget(4000, 4096, Some(10), Some(100)), 4096);
    assert_eq!(next_budget(4096, 4096, Some(10), Some(100)), 4096);
}

#[test]
fn next_budget_holds_between_the_two_thresholds() {
    assert_eq!(next_budget(2048, 4096, Some(75), Some(100)), 2048);
}

#[test]
fn next_budget_without_a_reading_or_a_ceiling_is_the_configured_budget() {
    assert_eq!(next_budget(1024, 4096, None, Some(100)), 4096);
    assert_eq!(next_budget(1024, 4096, Some(99), None), 4096);
}

#[test]
fn next_budget_survives_a_footprint_near_u64_max() {
    assert_eq!(next_budget(4096, 4096, Some(u64::MAX), Some(u64::MAX / 2)), 2048);
}

#[test]
fn the_governor_remembers_pressure_between_windows_and_recovers() {
    let governor = Governor::new();
    assert_eq!(governor.window_tokens_at(4096, Some(99), Some(100)), 2048);
    assert_eq!(governor.window_tokens_at(4096, Some(99), Some(100)), 1024);
    assert_eq!(governor.window_tokens_at(4096, Some(10), Some(100)), 1280);
    assert_eq!(governor.window_tokens_at(4096, None, Some(100)), 4096);
}
