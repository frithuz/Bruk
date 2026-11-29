//! A turn's usage: the tokens from the `session/prompt` answer, the context window from
//! `usage_update`, and the turn's cost as the change in the running total `usage_update` reports
//! (Claude's cost is the session's total so far, and carries on across `session/load` and
//! `session/resume`).

use factory_module_api::agent::{UsageReport, UsageScope};
use serde_json::Value;

use super::adapter::{InputTokens, OpenKind};

/// Millionths of a US dollar in `amount` dollars.
fn micros(amount: f64) -> u64 {
    if amount.is_finite() && amount > 0.0 {
        (amount * 1_000_000.0).round() as u64
    } else {
        0
    }
}

/// Tokens a `session/prompt` answer reports for its turn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TurnTokens {
    pub(crate) total: u64,
    pub(crate) input: u64,
    pub(crate) output: u64,
    pub(crate) thought: u64,
    pub(crate) cached_read: u64,
    pub(crate) cached_write: u64,
}

impl TurnTokens {
    /// Reads `usage` from a prompt answer, in ACP's camelCase or snake_case.
    pub(crate) fn from_json(usage: &Value) -> Option<Self> {
        let fields = usage.as_object()?;
        let get = |keys: &[&str]| {
            keys.iter()
                .find_map(|key| fields.get(*key).and_then(Value::as_u64))
                .unwrap_or(0)
        };
        let tokens = Self {
            total: get(&["totalTokens", "total_tokens"]),
            input: get(&["inputTokens", "input_tokens"]),
            output: get(&["outputTokens", "output_tokens"]),
            thought: get(&["thoughtTokens", "thought_tokens", "reasoningTokens"]),
            cached_read: get(&["cachedReadTokens", "cached_read_tokens", "cacheReadTokens"]),
            cached_write: get(&[
                "cachedWriteTokens",
                "cached_write_tokens",
                "cacheWriteTokens",
            ]),
        };
        (tokens != Self::default()).then_some(tokens)
    }

    /// Input tokens without the cached ones.
    pub(crate) fn uncached_input(&self, accounting: InputTokens) -> u64 {
        let cached = self.cached_read.saturating_add(self.cached_write);
        let includes = match accounting {
            InputTokens::IncludesCached => true,
            InputTokens::ExcludesCached => false,
            _ => {
                // Counted once in the total: when it only adds up without the cached tokens on
                // top, they are part of the input already.
                let without = self
                    .input
                    .saturating_add(self.output)
                    .saturating_add(self.thought);
                cached > 0 && self.total > 0 && self.total == without && self.input >= cached
            }
        };
        if includes {
            self.input.saturating_sub(cached)
        } else {
            self.input
        }
    }
}

/// A session's usage so far.
#[derive(Debug)]
pub(crate) struct UsageTracker {
    accounting: InputTokens,
    cost_is_estimate: bool,
    context: Option<(u64, u64)>,
    /// The latest running total, in millionths of a dollar.
    cost_total: Option<u64>,
    /// The running total when the turn started, once known. A new session starts at zero; a
    /// reopened one knows it from a `usage_update` during the reopen, or after its first turn.
    turn_start: Option<u64>,
    in_turn: bool,
}

impl UsageTracker {
    pub(crate) fn new(
        opened: OpenKind,
        accounting: InputTokens,
        cost_is_estimate: bool,
        baseline_micros: Option<u64>,
    ) -> Self {
        let turn_start = match opened {
            OpenKind::New => Some(baseline_micros.unwrap_or(0)),
            _ => baseline_micros,
        };
        Self {
            accounting,
            cost_is_estimate,
            context: None,
            // Only a cost the agent reported counts: agents that report none (Codex) get none.
            cost_total: None,
            turn_start,
            in_turn: false,
        }
    }

    /// The latest running cost, in millionths of a dollar.
    pub(crate) fn cost_total(&self) -> Option<u64> {
        self.cost_total
    }

    /// Takes in a `usage_update`, and returns the session's totals so far for the host.
    pub(crate) fn on_update(
        &mut self,
        used: u64,
        size: u64,
        cost: Option<(f64, &str)>,
    ) -> UsageReport {
        self.context = Some((used, size));
        if let Some((amount, currency)) = cost
            && currency.eq_ignore_ascii_case("USD")
        {
            let total = micros(amount);
            self.cost_total = Some(total);
            if !self.in_turn && self.turn_start.is_none() {
                // A reopened session's total, before its first turn: where that turn starts.
                self.turn_start = Some(total);
            }
        }
        let mut report = UsageReport::new(UsageScope::SessionTotal)
            .with_context_used_tokens(used)
            .with_context_window_tokens(size);
        if let Some(total) = self.cost_total
            && cost.is_some()
        {
            report = report
                .with_cost_micros(total)
                .with_cost_is_estimate(self.cost_is_estimate);
        }
        report
    }

    pub(crate) fn begin_turn(&mut self) {
        self.in_turn = true;
    }

    /// The turn's report from its prompt answer's `usage`, or `None` when the agent reported
    /// nothing about it.
    pub(crate) fn finish_turn(
        &mut self,
        usage: Option<&Value>,
        model: Option<String>,
    ) -> Option<UsageReport> {
        self.in_turn = false;
        let tokens = usage.and_then(TurnTokens::from_json);
        let cost = match (self.cost_total, self.turn_start) {
            (Some(end), Some(start)) => Some(end.saturating_sub(start)),
            _ => None,
        };
        // The next turn starts where this one ended, whether or not this one's start was known.
        if self.cost_total.is_some() {
            self.turn_start = self.cost_total;
        }
        if tokens.is_none() && self.context.is_none() && cost.is_none() {
            return None;
        }
        let tokens = tokens.unwrap_or_default();
        let mut report = UsageReport::new(UsageScope::Turn)
            .with_input_tokens(tokens.uncached_input(self.accounting))
            .with_output_tokens(tokens.output)
            .with_cache_read_tokens(tokens.cached_read)
            .with_cache_write_tokens(tokens.cached_write)
            .with_reasoning_tokens(tokens.thought);
        if let Some((used, size)) = self.context {
            report = report
                .with_context_used_tokens(used)
                .with_context_window_tokens(size);
        }
        if let Some(cost) = cost {
            report = report
                .with_cost_micros(cost)
                .with_cost_is_estimate(self.cost_is_estimate);
        }
        if let Some(model) = model {
            report = report.with_model(model);
        }
        Some(report)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn input_tokens_leave_out_the_cached_ones() {
        // Codex: input already excludes the cached part, and the total adds both.
        let codex = TurnTokens::from_json(&json!({
            "totalTokens": 1100, "inputTokens": 600, "cachedReadTokens": 400, "outputTokens": 100
        }))
        .unwrap();
        assert_eq!(codex.uncached_input(InputTokens::Detect), 600);
        // Gemini-style: input includes the cached part, and the total counts it once.
        let gemini = TurnTokens::from_json(&json!({
            "totalTokens": 1100, "inputTokens": 1000, "cachedReadTokens": 400, "outputTokens": 100
        }))
        .unwrap();
        assert_eq!(gemini.uncached_input(InputTokens::Detect), 600);
        assert_eq!(gemini.uncached_input(InputTokens::ExcludesCached), 1000);
        assert_eq!(codex.uncached_input(InputTokens::IncludesCached), 200);
        assert_eq!(TurnTokens::from_json(&json!({})), None);
    }

    #[test]
    fn turn_costs_are_the_change_in_the_running_total() {
        let mut usage = UsageTracker::new(OpenKind::New, InputTokens::Detect, true, None);
        usage.begin_turn();
        let total = usage.on_update(1_000, 200_000, Some((0.00116, "USD")));
        assert_eq!(total.scope, UsageScope::SessionTotal);
        assert_eq!(total.cost_micros, Some(1_160));
        let turn = usage
            .finish_turn(
                Some(&json!({ "inputTokens": 10, "outputTokens": 5, "totalTokens": 15 })),
                Some("haiku".into()),
            )
            .unwrap();
        assert_eq!(turn.scope, UsageScope::Turn);
        assert_eq!(turn.cost_micros, Some(1_160));
        assert!(turn.cost_is_estimate);
        assert_eq!(turn.input_tokens, 10);
        assert_eq!(turn.context_window_tokens, Some(200_000));
        assert_eq!(turn.model.as_deref(), Some("haiku"));

        usage.begin_turn();
        usage.on_update(2_000, 200_000, Some((0.00234, "USD")));
        let turn = usage.finish_turn(None, None).unwrap();
        assert_eq!(turn.cost_micros, Some(1_180));
    }

    #[test]
    fn reopened_sessions_learn_the_total_before_counting() {
        // Nothing during the reopen: the first turn's cost can't be told apart from earlier ones.
        let mut usage = UsageTracker::new(OpenKind::Resume, InputTokens::Detect, false, None);
        usage.begin_turn();
        usage.on_update(10, 100, Some((0.5, "USD")));
        assert_eq!(usage.finish_turn(None, None).unwrap().cost_micros, None);
        usage.begin_turn();
        usage.on_update(20, 100, Some((0.75, "USD")));
        assert_eq!(
            usage.finish_turn(None, None).unwrap().cost_micros,
            Some(250_000)
        );

        // A total during the reopen is the baseline.
        let mut usage = UsageTracker::new(OpenKind::Load, InputTokens::Detect, false, None);
        usage.on_update(10, 100, Some((0.5, "USD")));
        usage.begin_turn();
        usage.on_update(20, 100, Some((0.6, "USD")));
        assert_eq!(
            usage.finish_turn(None, None).unwrap().cost_micros,
            Some(100_000)
        );

        // Or the module remembered it.
        let mut usage =
            UsageTracker::new(OpenKind::Resume, InputTokens::Detect, false, Some(500_000));
        usage.begin_turn();
        usage.on_update(20, 100, Some((0.6, "USD")));
        assert_eq!(
            usage.finish_turn(None, None).unwrap().cost_micros,
            Some(100_000)
        );
    }

    #[test]
    fn turns_without_any_usage_report_nothing() {
        let mut usage = UsageTracker::new(OpenKind::Resume, InputTokens::Detect, false, None);
        usage.begin_turn();
        assert_eq!(usage.finish_turn(None, None), None);
        // An agent that never reports a cost gets none, not a zero.
        let mut usage = UsageTracker::new(OpenKind::New, InputTokens::Detect, false, None);
        usage.begin_turn();
        assert_eq!(usage.finish_turn(None, None), None);
        usage.on_update(5, 10, None);
        usage.begin_turn();
        assert_eq!(usage.finish_turn(None, None).unwrap().cost_micros, None);
    }

    #[test]
    fn other_currencies_are_left_out() {
        let mut usage = UsageTracker::new(OpenKind::New, InputTokens::Detect, false, None);
        let total = usage.on_update(1, 2, Some((3.0, "EUR")));
        assert_eq!(total.cost_micros, None);
    }
}
