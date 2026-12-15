//! Allocate native totals only to missing counters. Keep these estimates
//! separate from measured usage, context occupancy and turn rows.
use super::{Interner, ModelTokens, NameId, NormalizedEvent, RequestRate, Role, add_model_tokens};
use crate::analysis::{SourceAccounting, UsageReconciliation, pricing};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Gap {
    model: Option<NameId>,
    rate: RequestRate,
    missing: [bool; 4],
    input: u64,
    output: u64,
    estimated: [u64; 2],
}

// Native session counters come from OpenCode V2, which admits at most
// 100,000 messages. File readers can run longer but only need character
// estimates, which accumulate by price without retaining individual text.
const MAX_WEIGHTED_TURNS: usize = 100_000;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct Gaps {
    codex: bool,
    groups: Vec<Gap>,
    // Postcard varints keep the group index and character count compact.
    order: Vec<u8>,
    count: usize,
    input: u64,
    role: Option<Role>,
    pending: Option<Gap>,
}

impl Gaps {
    pub(super) fn new(agent: &str) -> Self {
        Self {
            codex: agent == "codex",
            ..Self::default()
        }
    }

    pub(super) fn retained_bytes(&self) -> usize {
        self.groups.capacity() * size_of::<Gap>() + self.order.capacity()
    }

    pub(super) fn observe(&mut self, event: &NormalizedEvent, models: &mut Interner) {
        // Codex emits the content and usage of one response on separate
        // lines. Keep the characters until the counters arrive, including
        // when a file append resumes between those lines.
        self.role = Some(event.role);
        let provisional = self.codex
            && self
                .pending
                .as_ref()
                .is_some_and(|gap| gap.missing == [true; 4]);
        if provisional
            && matches!(event.role, Role::Tool | Role::System)
            && !event.is_compaction_boundary
        {
            // A tool result can precede the usage line for its call.
            return;
        }
        if event.role != Role::Assistant {
            self.finish_pending();
            return;
        }
        let model = event.model.as_deref().map(pricing::strip_window_tag);
        let measured = event.usage != super::Usage::default();
        let continuation = provisional
            && !event.is_compaction_boundary
            && (measured
                || (event.missing_usage == [true; 4]
                    && self
                        .pending
                        .as_ref()
                        .and_then(|gap| gap.model)
                        .map(|id| models.get(id))
                        == model));
        let previous = if continuation {
            self.pending.take()
        } else {
            None
        };
        self.finish_pending();
        let mut input = std::mem::take(&mut self.input);
        let mut output = 0;
        if let Some(turn) = previous {
            input = input.saturating_add(turn.input);
            output = turn.output;
        }
        if !event.missing_usage.contains(&true)
            || (self.codex && !event.missing_usage[..2].contains(&true))
        {
            self.role = None;
            return;
        }
        self.pending = Some(Gap {
            model: model.and_then(|s| models.intern(s)),
            rate: pricing::request_rate(
                model.unwrap_or_default(),
                event.speed.as_deref(),
                if event.cumulative_delta {
                    0
                } else {
                    event.usage.context_tokens()
                },
                event.usage_ts_ms.or(event.ts_ms),
            ),
            missing: event.missing_usage,
            input,
            output,
            estimated: [input.div_ceil(4), output.div_ceil(4)],
        });
    }

    pub(super) fn content(&mut self, chars: u64) {
        match self.role {
            Some(Role::User | Role::Tool) => self.input = self.input.saturating_add(chars),
            Some(Role::Assistant) => {
                if let Some(turn) = self.pending.as_mut() {
                    turn.output = turn.output.saturating_add(chars);
                    turn.estimated[1] = turn.output.div_ceil(4);
                }
            }
            _ => {}
        }
    }

    /// Group only the amounts we can sum before seeing the session counters.
    /// Each request still gets its own floor and place in the remainder order.
    pub(super) fn finish_pending(&mut self) {
        let Some(turn) = self.pending.take() else {
            return;
        };
        let weight = turn.input.saturating_add(turn.output);
        let index = self
            .groups
            .iter()
            .position(|g| g.model == turn.model && g.rate == turn.rate && g.missing == turn.missing)
            .unwrap_or(self.groups.len());
        if let Some(group) = self.groups.get_mut(index) {
            for (sum, amount) in group.estimated.iter_mut().zip(turn.estimated) {
                *sum = sum.saturating_add(amount);
            }
        } else {
            self.groups.push(turn);
        }
        if self.codex {
            return;
        }
        if self.count < MAX_WEIGHTED_TURNS {
            let mut buffer = [0; 20];
            let encoded = postcard::to_slice(&(index, weight), &mut buffer)
                .expect("two unsigned 64-bit varints fit in 20 bytes");
            if self.order.len() + encoded.len() > self.order.capacity() {
                self.order.reserve_exact(4096);
            }
            self.order.extend_from_slice(encoded);
        } else if self.count == MAX_WEIGHTED_TURNS {
            self.order = Vec::new();
        }
        self.count = self.count.saturating_add(1);
    }

    fn weights(&self) -> impl Iterator<Item = (usize, u64)> + '_ {
        let mut bytes = self.order.as_slice();
        std::iter::from_fn(move || {
            let ((index, weight), rest) = postcard::take_from_bytes::<(usize, u64)>(bytes).ok()?;
            bytes = rest;
            (index < self.groups.len()).then_some((index, weight))
        })
    }

    pub(super) fn fill(
        &self,
        result: &mut HashMap<String, ModelTokens>,
        models: &Interner,
        fallback: Option<&str>,
        time: i64,
        accounting: Option<SourceAccounting>,
    ) {
        let remaining = accounting
            .and_then(|a| match a.token_reconciliation() {
                UsageReconciliation::Matched => Some(Default::default()),
                UsageReconciliation::Unallocated(tokens) => tokens.normalized_usage(),
                _ => None,
            })
            .map(|u| {
                [
                    u.input_tokens,
                    u.output_tokens,
                    u.cache_read_tokens,
                    u.cache_creation_tokens,
                ]
            });
        let turns = &self.groups;
        let mut allocations = vec![[0u64; 4]; turns.len()];
        for category in 0..4 {
            if let Some(counts) = remaining {
                if counts[category] == 0 {
                    continue;
                }
                let eligible = || {
                    self.weights()
                        .filter(|(index, _)| turns[*index].missing[category])
                };
                let (count, total) = eligible().fold((0u128, 0u128), |(n, sum), (_, weight)| {
                    (n + 1, sum + u128::from(weight))
                });
                let divisor = if total == 0 { count } else { total };
                if divisor == 0 {
                    // Session counters can also cover unlinked generation
                    // work. Never infer a request context from this total.
                    let key = RequestRate::default().key(fallback.unwrap_or("unknown"), time);
                    let entry = result.entry(key).or_default();
                    let target = match category {
                        0 => &mut entry.input_tokens,
                        1 => &mut entry.output_tokens,
                        2 => &mut entry.cache_read_tokens,
                        _ => &mut entry.cache_creation_tokens,
                    };
                    *target = target.saturating_add(counts[category]);
                    continue;
                }
                let mut left = counts[category];
                for (index, weight) in eligible() {
                    let share = if total == 0 { 1 } else { weight };
                    let amount =
                        (u128::from(counts[category]) * u128::from(share) / divisor) as u64;
                    allocations[index][category] += amount;
                    left -= amount;
                }
                for (index, _) in eligible()
                    .filter(|(_, weight)| total == 0 || *weight > 0)
                    .take(left as usize)
                {
                    allocations[index][category] += 1;
                }
            } else if category < 2 {
                for (index, turn) in turns
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| t.missing[category])
                {
                    allocations[index][category] = turn.estimated[category];
                }
            }
        }
        for (
            turn,
            [
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_creation_tokens,
            ],
        ) in turns.iter().zip(allocations)
        {
            let tokens = ModelTokens {
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_creation_tokens,
                cache_creation_1h_tokens: 0,
            };
            if tokens == ModelTokens::default() {
                continue;
            }
            let model = turn
                .model
                .map(|id| models.get(id))
                .or(fallback)
                .unwrap_or("unknown");
            add_model_tokens(
                result.entry(turn.rate.key(model, time)).or_default(),
                &tokens,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::TokenClasses;

    #[test]
    fn alternating_models_keep_individual_weights_and_remainder_order_after_512_gaps() {
        let mut gaps = Gaps::default();
        let mut models = Interner::with_limit(32);
        let mut request = NormalizedEvent::new(Role::Assistant);
        request.missing_usage = [true; 4];
        for _ in 0..512 {
            gaps.observe(&request, &mut models);
        }
        for (model, chars) in [("a", 1), ("b", 2), ("a", 5), ("b", 2)] {
            request.model = Some(model.into());
            gaps.observe(&request, &mut models);
            gaps.content(chars);
        }
        gaps.finish_pending();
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
        // Input floors: 0,0,1,0. Output floors: 0,0,2,0.
        // The first nonzero turn gets the first spare, the second gets the next.
        assert_eq!(
            (priced["a"].input_tokens, priced["a"].output_tokens),
            (2, 3)
        );
        assert_eq!(
            (priced["b"].input_tokens, priced["b"].output_tokens),
            (0, 1)
        );
    }
}
