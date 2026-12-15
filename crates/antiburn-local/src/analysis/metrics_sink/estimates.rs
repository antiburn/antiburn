//! Allocate native totals only to missing counters. Keep these estimates
//! separate from measured usage, context occupancy and turn rows.
use super::{Interner, ModelTokens, NameId, NormalizedEvent, RequestRate, Role, add_model_tokens};
use crate::analysis::{SourceAccounting, pricing};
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

// OpenCode V2 admits at most 100,000 messages. For longer files, keep
// character totals per price group instead of individual turn weights.
const MAX_WEIGHTED_TURNS: usize = 100_000;
const DIRECTIONAL_WEIGHTS: u8 = 1;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct Gaps {
    codex: bool,
    groups: Vec<Gap>,
    // Old snapshots start with group index zero and store one combined weight.
    // A version byte identifies snapshots with separate input and output.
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

    fn legacy_weights(&self) -> bool {
        !self.groups.is_empty() && self.order.first() != Some(&DIRECTIONAL_WEIGHTS)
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
        if event.role != Role::Assistant && event.accounting.is_none() {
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
        // A compaction step can have usage, but it does not own the next prompt.
        let mut input = if event.role == Role::Assistant {
            std::mem::take(&mut self.input)
        } else {
            0
        };
        let mut output = 0;
        if let Some(turn) = previous {
            input = input.saturating_add(turn.input);
            output = turn.output;
        }
        // Keep complete OpenCode steps until we can check for resized counts.
        if (event.accounting.is_none() && !event.missing_usage.contains(&true))
            || (self.codex && !event.missing_usage[..2].contains(&true))
        {
            self.role = None;
            return;
        }
        self.pending = Some(Gap {
            model: model.and_then(|s| models.intern(s)),
            rate: super::event_rate(event),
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
        let legacy = self.legacy_weights();
        let chars = [turn.input, turn.output];
        let index = self
            .groups
            .iter()
            .position(|g| g.model == turn.model && g.rate == turn.rate && g.missing == turn.missing)
            .unwrap_or(self.groups.len());
        if let Some(group) = self.groups.get_mut(index) {
            group.input = group.input.saturating_add(turn.input);
            group.output = group.output.saturating_add(turn.output);
            for (sum, amount) in group.estimated.iter_mut().zip(turn.estimated) {
                *sum = sum.saturating_add(amount);
            }
        } else {
            self.groups.push(turn);
        }
        if legacy && self.codex {
            return;
        }
        if self.count < MAX_WEIGHTED_TURNS {
            if !legacy && self.order.is_empty() {
                self.order.push(DIRECTIONAL_WEIGHTS);
            }
            let mut buffer = [0; 30];
            let encoded = if legacy {
                postcard::to_slice(&(index, chars[0].saturating_add(chars[1])), &mut buffer)
            } else {
                postcard::to_slice(&(index, chars), &mut buffer)
            }
            .expect("three unsigned 64-bit varints fit in 30 bytes");
            if self.order.len() + encoded.len() > self.order.capacity() {
                self.order.reserve_exact(4096);
            }
            self.order.extend_from_slice(encoded);
        } else if self.count == MAX_WEIGHTED_TURNS {
            self.order = if legacy {
                Vec::new()
            } else {
                vec![DIRECTIONAL_WEIGHTS]
            };
        }
        self.count = self.count.saturating_add(1);
    }

    fn weights(&self, category: usize) -> impl Iterator<Item = (usize, u64)> + '_ {
        let legacy = self.legacy_weights();
        let mut bytes = self
            .order
            .strip_prefix(&[DIRECTIONAL_WEIGHTS])
            .unwrap_or(&self.order);
        let mut groups = self.groups.iter().enumerate();
        std::iter::from_fn(move || {
            if legacy {
                let ((index, weight), rest) =
                    postcard::take_from_bytes::<(usize, u64)>(bytes).ok()?;
                bytes = rest;
                return (index < self.groups.len()).then_some((index, weight));
            }
            let (index, chars) = if self.count > MAX_WEIGHTED_TURNS {
                let (index, group) = groups.next()?;
                (index, [group.input, group.output])
            } else {
                let (turn, rest) = postcard::take_from_bytes::<(usize, [u64; 2])>(bytes).ok()?;
                bytes = rest;
                turn
            };
            (index < self.groups.len()).then_some((index, chars[usize::from(category == 1)]))
        })
    }

    /// Round the uncovered text once per direction. Use the same shares
    /// for text and native counters, with spare tokens in source order.
    fn allocate(
        &self,
        category: usize,
        native: Option<u64>,
        replace: bool,
        allocations: &mut [[u64; 4]],
    ) -> u64 {
        if native == Some(0) {
            return 0;
        }
        if native.is_none() && self.legacy_weights() {
            for (group, amounts) in self.groups.iter().zip(allocations) {
                if group.missing[category] {
                    amounts[category] = group.estimated[category];
                }
            }
            return 0;
        }
        let eligible = || {
            self.weights(category)
                .filter(|(index, _)| replace || self.groups[*index].missing[category])
        };
        let (count, total) = eligible().fold((0u128, 0u128), |(n, sum), (_, weight)| {
            (n + 1, sum + u128::from(weight))
        });
        if count == 0 {
            return native.unwrap_or_default();
        }
        let tokens = native.unwrap_or_else(|| u64::try_from(total.div_ceil(4)).unwrap_or(u64::MAX));
        let divisor = if total == 0 { count } else { total };
        let mut left = tokens;
        for (index, weight) in eligible() {
            let share = if total == 0 { 1 } else { weight };
            let amount = (u128::from(tokens) * u128::from(share) / divisor) as u64;
            allocations[index][category] += amount;
            left -= amount;
        }
        for (index, _) in eligible()
            .filter(|(_, weight)| total == 0 || *weight > 0)
            .take(left as usize)
        {
            allocations[index][category] += 1;
        }
        0
    }

    pub(super) fn fill(
        &self,
        result: &mut HashMap<String, ModelTokens>,
        models: &Interner,
        fallback: Option<&str>,
        time: i64,
        accounting: Option<SourceAccounting>,
    ) {
        let allocation = accounting.and_then(SourceAccounting::pricing_allocation);
        let replace = allocation.map_or([false; 4], |(_, replace)| replace);
        if replace.contains(&true) {
            result.retain(|_, tokens| {
                if replace[0] {
                    tokens.input_tokens = 0;
                }
                if replace[1] {
                    tokens.output_tokens = 0;
                }
                if replace[2] {
                    tokens.cache_read_tokens = 0;
                }
                if replace[3] {
                    tokens.cache_creation_tokens = 0;
                    tokens.cache_creation_1h_tokens = 0;
                }
                super::has_model_tokens(tokens)
            });
        }
        let turns = &self.groups;
        let mut allocations = vec![[0u64; 4]; turns.len()];
        for (category, replace) in replace.into_iter().enumerate() {
            if allocation.is_none() && category >= 2 {
                break;
            }
            let unlinked = self.allocate(
                category,
                allocation.map(|(remaining, _)| remaining[category]),
                replace,
                &mut allocations,
            );
            if unlinked > 0 {
                // Session counters cannot establish the request context.
                let key = RequestRate::default().key(fallback.unwrap_or("unknown"), time);
                let entry = result.entry(key).or_default();
                let target = match category {
                    0 => &mut entry.input_tokens,
                    1 => &mut entry.output_tokens,
                    2 => &mut entry.cache_read_tokens,
                    _ => &mut entry.cache_creation_tokens,
                };
                *target = target.saturating_add(unlinked);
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
#[path = "tests/estimates_tests.rs"]
mod tests;
