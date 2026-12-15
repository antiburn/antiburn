use super::*;
use crate::analysis::TokenClasses;

fn turn(gaps: &mut Gaps, models: &mut Interner, model: &str, input: u64, output: u64) {
    gaps.observe(&NormalizedEvent::new(Role::User), models);
    gaps.content(input);
    let mut request = NormalizedEvent::new(Role::Assistant);
    request.model = Some(model.to_owned());
    request.missing_usage = [true; 4];
    gaps.observe(&request, models);
    gaps.content(output);
    gaps.finish_pending();
}

#[test]
fn alternating_models_keep_individual_weights_and_remainder_order_after_512_gaps() {
    let mut gaps = Gaps::default();
    let mut models = Interner::with_limit(32);
    for _ in 0..512 {
        turn(&mut gaps, &mut models, "empty", 0, 0);
    }
    for (model, chars) in [("a", 1), ("b", 2), ("a", 5), ("b", 2)] {
        turn(&mut gaps, &mut models, model, 0, chars);
    }
    let restored: Gaps = postcard::from_bytes(&postcard::to_allocvec(&gaps).unwrap()).unwrap();
    let mut priced = HashMap::new();
    restored.fill(
        &mut priced,
        &models,
        None,
        0,
        Some(SourceAccounting {
            aggregate_tokens: Some(TokenClasses {
                input_tokens: 2,
                visible_output_tokens: 4,
                ..Default::default()
            }),
            ..Default::default()
        }),
    );
    // No input text: the first two turns receive the spare tokens.
    // Output floors are 0,0,2,0. The first two positive weights get the rest.
    assert_eq!(priced["empty"].input_tokens, 2);
    assert_eq!(
        (priced["a"].input_tokens, priced["a"].output_tokens),
        (0, 3)
    );
    assert_eq!(
        (priced["b"].input_tokens, priced["b"].output_tokens),
        (0, 1)
    );
}

#[test]
fn cache_uses_input_characters_and_output_uses_assistant_characters() {
    let mut gaps = Gaps::default();
    let mut models = Interner::with_limit(32);
    turn(&mut gaps, &mut models, "a", 3, 9);
    turn(&mut gaps, &mut models, "b", 9, 3);
    let mut allocations = [[0; 4]; 2];
    for category in 0..4 {
        gaps.allocate(category, Some(10), false, &mut allocations);
    }
    assert_eq!(allocations, [[3, 8, 3, 3], [7, 2, 7, 7]]);
}

#[test]
fn previous_snapshots_keep_combined_weights_and_saved_text_charges_on_append() {
    let mut gaps = Gaps::default();
    let mut models = Interner::with_limit(32);
    turn(&mut gaps, &mut models, "a", 0, 1);
    turn(&mut gaps, &mut models, "b", 0, 5);
    gaps.order = vec![0, 1, 1, 5];
    let mut restored: Gaps = postcard::from_bytes(&postcard::to_allocvec(&gaps).unwrap()).unwrap();
    turn(&mut restored, &mut models, "a", 0, 1);
    let mut allocations = [[0; 4]; 2];
    restored.allocate(0, Some(7), false, &mut allocations);
    restored.allocate(1, None, false, &mut allocations);
    assert_eq!(allocations, [[2, 2, 0, 0], [5, 2, 0, 0]]);
}
