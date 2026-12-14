//! A turn's usage: the tokens from the `session/prompt` answer, each counted once, the context
//! window from `usage_update`, and the turn's cost as the change in the running total
//! `usage_update` reports (Claude's cost is the session's total so far, and carries on across
//! `session/load` and `session/resume`). What the total goes up by between turns, from the
//! agent's own work after a turn, is reported on its own ([`UsageScope::AfterTurn`]). Agents that
//! report no cost (Codex, Antigravity) get none here, and the host keeps no price list to work
//! one out: their tokens count, and their cost stays unknown.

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
        // A measured zero is different from an absent or empty usage object.
        let measured = [
            "totalTokens",
            "total_tokens",
            "inputTokens",
            "input_tokens",
            "outputTokens",
            "output_tokens",
        ]
        .iter()
        .any(|key| fields.get(*key).is_some_and(Value::is_u64));
        (tokens != Self::default() || measured).then_some(tokens)
    }

    /// The input and output tokens as the module API counts them, so that no token is counted
    /// (or priced) twice: input without the cached tokens, and output without the reasoning ones.
    ///
    /// Agents differ on both. Codex and Antigravity leave the cached tokens out of their input,
    /// where Gemini's own counts put them in; Gemini's own counts leave reasoning out of the
    /// output, where OpenAI's and Antigravity's put it in. The adapter can say how its input is
    /// counted. Otherwise, and for reasoning always, the total decides: the parts are read so that
    /// they add up to it with each token counted once, and taken as they are when no reading does.
    pub(crate) fn counted(&self, accounting: InputTokens) -> CountedTokens {
        let cached = self.cached_read.saturating_add(self.cached_write);
        let inputs: &[bool] = match accounting {
            InputTokens::IncludesCached => &[true],
            InputTokens::ExcludesCached => &[false],
            _ => &[false, true],
        };
        // Which part holds another: the first reading that adds up wins, so when the counts
        // can't tell (as many cached as reasoning tokens) the input decides first, as Gemini
        // counts it.
        let readings = [false, true].into_iter().flat_map(|reasoning_in_output| {
            inputs
                .iter()
                .map(move |&cached_in_input| (cached_in_input, reasoning_in_output))
        });
        let (cached_in_input, reasoning_in_output) = readings
            .into_iter()
            .find(|&(cached_in_input, reasoning_in_output)| {
                self.adds_up(cached, cached_in_input, reasoning_in_output)
            })
            .unwrap_or((inputs[0], false));
        CountedTokens {
            input: if cached_in_input {
                self.input.saturating_sub(cached)
            } else {
                self.input
            },
            output: if reasoning_in_output {
                self.output.saturating_sub(self.thought)
            } else {
                self.output
            },
        }
    }

    /// Whether the parts add up to the total when the cached tokens are part of the input and
    /// the reasoning tokens part of the output as said.
    fn adds_up(&self, cached: u64, cached_in_input: bool, reasoning_in_output: bool) -> bool {
        if self.total == 0
            || (cached_in_input && self.input < cached)
            || (reasoning_in_output && self.output < self.thought)
        {
            return false;
        }
        let mut sum = self.input.saturating_add(self.output);
        if !cached_in_input {
            sum = sum.saturating_add(cached);
        }
        if !reasoning_in_output {
            sum = sum.saturating_add(self.thought);
        }
        sum == self.total
    }
}

/// A turn's input and output tokens with nothing counted twice ([`TurnTokens::counted`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CountedTokens {
    /// Input that was neither read from nor written to the cache.
    pub(crate) input: u64,
    /// Output without the reasoning tokens.
    pub(crate) output: u64,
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
    cost_updated: bool,
    /// A turn has ended in this session: what the total goes up by between turns from then on is
    /// the agent's own work after it.
    turn_ended: bool,
    warned_currency: bool,
    warned_decrease: bool,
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
            cost_updated: false,
            turn_ended: false,
            warned_currency: false,
            warned_decrease: false,
        }
    }

    /// The latest running cost, in millionths of a dollar.
    pub(crate) fn cost_total(&self) -> Option<u64> {
        self.cost_total
    }

    /// Warn at most once per session for each kind of lost or clamped cost.
    pub(crate) fn cost_warning(&mut self, cost: Option<(f64, &str)>) -> Option<&'static str> {
        let (amount, currency) = cost?;
        if !currency.eq_ignore_ascii_case("USD") {
            return (!std::mem::replace(&mut self.warned_currency, true))
                .then_some("acp.usage.cost_ignored reason=non_usd");
        }
        if !self.warned_decrease
            && self
                .cost_total
                .or(self.turn_start)
                .is_some_and(|last| micros(amount) < last)
        {
            self.warned_decrease = true;
            return Some("acp.usage.cost_decreased");
        }
        None
    }

    /// Takes in a `usage_update`, and returns the session's totals so far for the host, with,
    /// when the running cost went up between turns, what the agent used since the last turn
    /// ended ([`UsageScope::AfterTurn`]). The next turn starts from there, so it isn't counted
    /// twice.
    pub(crate) fn on_update(
        &mut self,
        used: u64,
        size: u64,
        cost: Option<(f64, &str)>,
    ) -> (UsageReport, Option<UsageReport>) {
        self.context = Some((used, size));
        let mut after_turn = None;
        if let Some((amount, currency)) = cost
            && currency.eq_ignore_ascii_case("USD")
        {
            let total = micros(amount);
            self.cost_total = Some(total);
            self.cost_updated = true;
            if !self.in_turn {
                match self.turn_start {
                    // A reopened session's total, before its first turn (or after one whose start
                    // wasn't known either): where the next turn starts.
                    None => self.turn_start = Some(total),
                    Some(start) if self.turn_ended && total > start => {
                        after_turn = Some(
                            UsageReport::new(UsageScope::AfterTurn)
                                .with_cost_micros(total - start)
                                .with_cost_is_estimate(self.cost_is_estimate),
                        );
                        self.turn_start = Some(total);
                    }
                    Some(_) => {}
                }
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
        (report, after_turn)
    }

    pub(crate) fn begin_turn(&mut self) {
        self.in_turn = true;
        // An initial charge before the first prompt belongs to that prompt.
        // A reopened baseline or a stale total from an earlier turn does not.
        self.cost_updated = !self.turn_ended && self.cost_total > self.turn_start;
    }

    /// The turn's report from its prompt answer's `usage`, or `None` when the agent reported
    /// nothing about it.
    pub(crate) fn finish_turn(
        &mut self,
        tokens: Option<TurnTokens>,
        model: Option<String>,
    ) -> Option<UsageReport> {
        self.in_turn = false;
        self.turn_ended = true;
        let cost = match (self.cost_total, self.turn_start) {
            (Some(end), Some(start)) if self.cost_updated => Some(end.saturating_sub(start)),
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
        let counted = tokens.counted(self.accounting);
        let mut report = UsageReport::new(UsageScope::Turn)
            .with_input_tokens(counted.input)
            .with_output_tokens(counted.output)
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

    fn counted(usage: Value, accounting: InputTokens) -> (u64, u64) {
        let counted = TurnTokens::from_json(&usage).unwrap().counted(accounting);
        (counted.input, counted.output)
    }

    #[test]
    fn input_tokens_leave_out_the_cached_ones() {
        // Codex: input already excludes the cached part, and the total adds both.
        let codex = json!({
            "totalTokens": 1100, "inputTokens": 600, "cachedReadTokens": 400, "outputTokens": 100
        });
        assert_eq!(counted(codex.clone(), InputTokens::Detect), (600, 100));
        // Gemini-style: input includes the cached part, and the total counts it once.
        let gemini = json!({
            "totalTokens": 1100, "inputTokens": 1000, "cachedReadTokens": 400, "outputTokens": 100
        });
        assert_eq!(counted(gemini.clone(), InputTokens::Detect), (600, 100));
        assert_eq!(counted(gemini, InputTokens::ExcludesCached), (1000, 100));
        assert_eq!(counted(codex, InputTokens::IncludesCached), (200, 100));
        // Claude: input, output and both cache counts side by side.
        let claude = json!({
            "totalTokens": 19_600, "inputTokens": 6, "outputTokens": 94,
            "cachedReadTokens": 18_000, "cachedWriteTokens": 1_500
        });
        assert_eq!(counted(claude, InputTokens::Detect), (6, 94));
        assert_eq!(TurnTokens::from_json(&json!({})), None);
    }

    #[test]
    fn output_tokens_leave_out_the_reasoning_ones() {
        // OpenAI-style: reasoning is part of the output, and the total counts it once.
        let inside = json!({
            "totalTokens": 1300, "inputTokens": 600, "cachedReadTokens": 400,
            "outputTokens": 300, "thoughtTokens": 200
        });
        assert_eq!(counted(inside.clone(), InputTokens::Detect), (600, 100));
        assert_eq!(counted(inside, InputTokens::ExcludesCached), (600, 100));
        // Gemini: thoughts beside the output, cached tokens inside the input.
        let beside = json!({
            "totalTokens": 1150, "inputTokens": 1000, "cachedReadTokens": 400,
            "outputTokens": 100, "thoughtTokens": 50
        });
        assert_eq!(counted(beside, InputTokens::Detect), (600, 100));
        // A total that fits no reading leaves the counts as they are.
        let odd = json!({
            "totalTokens": 7, "inputTokens": 600, "cachedReadTokens": 400,
            "outputTokens": 300, "thoughtTokens": 200
        });
        assert_eq!(counted(odd.clone(), InputTokens::Detect), (600, 300));
        assert_eq!(counted(odd, InputTokens::IncludesCached), (200, 300));
        // As many cached as reasoning tokens: either reading adds up, and the input decides.
        let even = json!({
            "totalTokens": 1500, "inputTokens": 1000, "cachedReadTokens": 200,
            "outputTokens": 300, "thoughtTokens": 200
        });
        assert_eq!(counted(even.clone(), InputTokens::Detect), (800, 300));
        assert_eq!(counted(even, InputTokens::ExcludesCached), (1000, 100));
    }

    #[test]
    fn cost_warnings_are_independent_and_once_per_session() {
        let mut usage =
            UsageTracker::new(OpenKind::Resume, InputTokens::Detect, false, Some(10_000));
        let foreign = Some((1., "EUR"));
        let lower = Some((0.005, "USD"));
        assert_eq!(
            usage.cost_warning(foreign),
            Some("acp.usage.cost_ignored reason=non_usd")
        );
        assert_eq!(usage.cost_warning(foreign), None);
        assert_eq!(usage.cost_warning(lower), Some("acp.usage.cost_decreased"));
        assert_eq!(usage.cost_warning(lower), None);
        usage.on_update(1, 2, lower);
        assert_eq!(usage.finish_turn(None, None).unwrap().cost_micros, Some(0));
    }

    #[test]
    fn the_turns_report_counts_each_token_once() {
        let mut usage = UsageTracker::new(OpenKind::New, InputTokens::Detect, false, None);
        usage.begin_turn();
        let turn = usage
            .finish_turn(
                TurnTokens::from_json(&json!({
                    "totalTokens": 1300, "inputTokens": 600, "cachedReadTokens": 300,
                    "cachedWriteTokens": 100, "outputTokens": 300, "thoughtTokens": 200
                })),
                Some("gpt-6-luna".into()),
            )
            .unwrap();
        assert_eq!(
            (
                turn.input_tokens,
                turn.cache_read_tokens,
                turn.cache_write_tokens,
                turn.output_tokens,
                turn.reasoning_tokens
            ),
            (600, 300, 100, 100, 200)
        );
        assert_eq!(turn.total_tokens(), 1300);
        assert_eq!(turn.cost_micros, None);
    }

    #[test]
    fn turn_costs_are_the_change_in_the_running_total() {
        let mut usage = UsageTracker::new(OpenKind::New, InputTokens::Detect, true, None);
        usage.begin_turn();
        let (total, after_turn) = usage.on_update(1_000, 200_000, Some((0.00116, "USD")));
        assert_eq!(after_turn, None);
        assert_eq!(total.scope, UsageScope::SessionTotal);
        assert_eq!(total.cost_micros, Some(1_160));
        let turn = usage
            .finish_turn(
                TurnTokens::from_json(
                    &json!({ "inputTokens": 10, "outputTokens": 5, "totalTokens": 15 }),
                ),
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
    fn a_reopened_estimate_needs_a_fresh_total_even_to_report_zero() {
        let mut usage = UsageTracker::new(OpenKind::Resume, InputTokens::Detect, true, Some(1392));
        for expected in [Some(1392), None, Some(0)] {
            usage.begin_turn();
            if expected.is_some() {
                usage.on_update(400, 1000, Some((0.002784, "USD")));
            }
            let turn = usage.finish_turn(None, None).unwrap();
            assert_eq!(turn.cost_micros, expected);
            assert_eq!(turn.cost_is_estimate, expected.is_some());
        }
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
    fn costs_between_turns_are_reported_on_their_own() {
        let mut usage = UsageTracker::new(OpenKind::Load, InputTokens::Detect, true, None);
        // The total a reopen reports is no turn's cost, and nothing was used after a turn yet.
        assert_eq!(usage.on_update(10, 100, Some((0.5, "USD"))).1, None);
        usage.begin_turn();
        usage.on_update(20, 100, Some((0.6, "USD")));
        assert_eq!(
            usage.finish_turn(None, None).unwrap().cost_micros,
            Some(100_000)
        );

        // The agent's own work after the turn: reported as it comes, estimate or not.
        let (total, after_turn) = usage.on_update(30, 100, Some((0.65, "USD")));
        assert_eq!(total.cost_micros, Some(650_000));
        let after_turn = after_turn.unwrap();
        assert_eq!(after_turn.scope, UsageScope::AfterTurn);
        assert_eq!(after_turn.cost_micros, Some(50_000));
        assert!(after_turn.cost_is_estimate);
        assert_eq!(after_turn.total_tokens(), 0);
        // The context window alone, a cost in another currency, or the same total again, is
        // nothing more.
        assert_eq!(usage.on_update(30, 100, None).1, None);
        assert_eq!(usage.on_update(30, 100, Some((0.9, "EUR"))).1, None);
        assert_eq!(usage.on_update(30, 100, Some((0.65, "USD"))).1, None);
        let more = usage.on_update(30, 100, Some((0.7, "USD"))).1.unwrap();
        assert_eq!(more.cost_micros, Some(50_000));

        // The next turn counts only its own.
        usage.begin_turn();
        usage.on_update(40, 100, Some((0.8, "USD")));
        assert_eq!(
            usage.finish_turn(None, None).unwrap().cost_micros,
            Some(100_000)
        );

        // A new session's total before its first turn is that turn's.
        let mut usage = UsageTracker::new(OpenKind::New, InputTokens::Detect, false, None);
        assert_eq!(usage.on_update(10, 100, Some((0.25, "USD"))).1, None);
        usage.begin_turn();
        assert_eq!(
            usage.finish_turn(None, None).unwrap().cost_micros,
            Some(250_000)
        );
    }

    #[test]
    fn other_currencies_are_left_out() {
        let mut usage = UsageTracker::new(OpenKind::New, InputTokens::Detect, false, None);
        let (total, after_turn) = usage.on_update(1, 2, Some((3.0, "EUR")));
        assert_eq!(total.cost_micros, None);
        assert_eq!(after_turn, None);
    }
}
