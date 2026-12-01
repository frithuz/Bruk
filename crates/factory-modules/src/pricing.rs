//! Bruk's model price list, for agents that report tokens but no cost (Codex, Antigravity): the
//! host works each turn's cost out from it and marks it an estimate
//! ([`UsageReport::cost_is_estimate`]).
//!
//! The prices are the providers' standard list prices per million tokens, for prompts in the
//! shortest context tier, from OpenAI's and Google's API pricing pages as of 2026-11-29 (Gemini
//! 3.7, 3.6 and 3.5 Flash and 3.1 Pro as of 2026-11-30). Where a page announces a dated change
//! (Gemini 4 Carbon and Argon on 2026-12-01, Gemini 3.8 and 3.6 Flash on 2027-01-01), the price
//! after it is used, so the list doesn't go stale when a launch price ends. A model the page no
//! longer lists, whose API requests go to a newer one, gets the newer one's price. A turn's usage
//! says nothing about long prompts, fast or priority processing, or batches, so their rates are
//! left out: these are estimates, never bills. Claude is missing on purpose, since it reports its
//! own cost.
//!
//! Keep the list current as providers change prices and agents offer new models. A model that
//! isn't on it gets no cost at all rather than a made-up one, and the host logs it.

use factory_module_api::agent::UsageReport;

/// One model's list prices, in millionths of a US dollar per million tokens (`2_000_000` is $2
/// per million).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelPrices {
    /// Input that was neither read from nor written to the prompt cache.
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
    pub reasoning: u64,
}

impl ModelPrices {
    /// Prices for a model whose cache writes cost as much as other input, and whose reasoning
    /// costs as much as other output, as OpenAI and Google charge unless they say otherwise.
    const fn new(input: u64, cache_read: u64, output: u64) -> Self {
        Self {
            input,
            cache_read,
            cache_write: input,
            output,
            reasoning: output,
        }
    }

    const fn with_cache_write(mut self, cache_write: u64) -> Self {
        self.cache_write = cache_write;
        self
    }

    /// What `usage`'s tokens cost at these prices, in millionths of a dollar (rounded to the
    /// nearest). Each kind of token is priced once: `usage` counts the cached tokens apart from
    /// the input and the reasoning apart from the output, as the module API says.
    pub fn cost_micros(&self, usage: &UsageReport) -> u64 {
        let priced = [
            (usage.input_tokens, self.input),
            (usage.cache_read_tokens, self.cache_read),
            (usage.cache_write_tokens, self.cache_write),
            (usage.output_tokens, self.output),
            (usage.reasoning_tokens, self.reasoning),
        ];
        let per_million: u128 = priced
            .iter()
            .map(|&(tokens, price)| u128::from(tokens) * u128::from(price))
            .sum();
        u64::try_from((per_million + 500_000) / 1_000_000).unwrap_or(u64::MAX)
    }
}

/// Models by name, with their prices. A name matches a model that only adds a reasoning effort
/// or a date to it (see [`model_prices`]).
const PRICE_LIST: &[(&str, ModelPrices)] = &[
    // OpenAI, the models Codex offers. Cache writes are the 30-minute rate.
    (
        "gpt-6.2-astra",
        ModelPrices::new(8_000_000, 400_000, 40_000_000).with_cache_write(10_000_000),
    ),
    (
        "gpt-6.2-sol",
        ModelPrices::new(2_000_000, 100_000, 10_000_000).with_cache_write(2_500_000),
    ),
    (
        "gpt-6.1-sol",
        ModelPrices::new(2_000_000, 100_000, 10_000_000).with_cache_write(2_500_000),
    ),
    (
        "gpt-6.1-terra",
        ModelPrices::new(1_000_000, 50_000, 5_000_000).with_cache_write(1_250_000),
    ),
    (
        "gpt-6-astra",
        ModelPrices::new(10_000_000, 1_000_000, 50_000_000).with_cache_write(12_500_000),
    ),
    (
        "gpt-6-sol",
        ModelPrices::new(2_000_000, 200_000, 10_000_000).with_cache_write(2_500_000),
    ),
    (
        "gpt-6-luna",
        ModelPrices::new(100_000, 10_000, 500_000).with_cache_write(125_000),
    ),
    // The page lists GPT-5.6 Sol's promotion as ending on 2026-11-30 without saying what comes
    // after it: this is the price it shows.
    (
        "gpt-5.6-sol",
        ModelPrices::new(4_000_000, 400_000, 20_000_000).with_cache_write(5_000_000),
    ),
    (
        "gpt-5.6-terra",
        ModelPrices::new(2_000_000, 200_000, 12_000_000).with_cache_write(2_500_000),
    ),
    (
        "gpt-5.6-luna",
        ModelPrices::new(200_000, 20_000, 1_200_000).with_cache_write(250_000),
    ),
    ("gpt-5.5", ModelPrices::new(5_000_000, 500_000, 30_000_000)),
    ("gpt-5.4", ModelPrices::new(2_500_000, 250_000, 15_000_000)),
    (
        "gpt-5.3-codex",
        ModelPrices::new(1_750_000, 175_000, 14_000_000),
    ),
    // Google, the Gemini models Antigravity offers. Thinking is billed as output.
    (
        "gemini-4-neon",
        ModelPrices::new(3_000_000, 150_000, 15_000_000),
    ),
    (
        "gemini-4-carbon",
        ModelPrices::new(4_000_000, 200_000, 20_000_000),
    ),
    (
        "gemini-4-argon",
        ModelPrices::new(4_000_000, 200_000, 20_000_000),
    ),
    (
        "gemini-4-hydrogen",
        ModelPrices::new(1_500_000, 75_000, 7_500_000),
    ),
    (
        "gemini-3.8-flash",
        ModelPrices::new(1_500_000, 150_000, 7_500_000),
    ),
    // No longer on the page: the API answers its requests with Gemini 3.8 Flash.
    (
        "gemini-3.7-flash",
        ModelPrices::new(1_500_000, 150_000, 7_500_000),
    ),
    (
        "gemini-3.6-flash",
        ModelPrices::new(1_500_000, 150_000, 7_500_000),
    ),
    // No longer on the page: the API answers its requests with Gemini 3.6 Flash.
    (
        "gemini-3.5-flash",
        ModelPrices::new(1_500_000, 150_000, 7_500_000),
    ),
    (
        "gemini-3.5-flash-lite",
        ModelPrices::new(300_000, 30_000, 2_500_000),
    ),
    // The page's `gemini-3.1-pro-preview`.
    (
        "gemini-3.1-pro",
        ModelPrices::new(2_000_000, 200_000, 12_000_000),
    ),
];

/// Words after a model's name that leave its price as it is: reasoning efforts and thinking
/// levels (Antigravity's `gemini-4-neon-high` and `gemini-4-neon-extra_high`). Numbers are left
/// as they are too, for dated snapshots (`gpt-6-luna-2026-09-22`).
const SAME_PRICE_WORDS: &[&str] = &[
    "none",
    "minimal",
    "low",
    "medium",
    "high",
    "xhigh",
    "extra_high",
    "max",
    "ultra",
    "latest",
];

/// The list prices of `model`, as an agent names it, or `None` when Bruk has no price for it.
///
/// Case doesn't matter, and neither does a provider in front of the name (`openai/gpt-6.2-sol`)
/// or settings after a slash. Beyond its name a model may only add a reasoning effort or a date:
/// `gpt-6.2-sol-high` is priced as `gpt-6.2-sol`, but `gpt-5.5-pro` and
/// `gemini-3.8-flash-lite` are other models, with other prices, and get `None`.
pub fn model_prices(model: &str) -> Option<ModelPrices> {
    let model = model.trim().to_ascii_lowercase();
    model.split('/').find_map(prices_by_name)
}

/// What `usage`'s tokens cost at `model`'s list prices, in millionths of a dollar, or `None` when
/// Bruk has no price for the model.
pub fn estimate_cost_micros(model: &str, usage: &UsageReport) -> Option<u64> {
    model_prices(model).map(|prices| prices.cost_micros(usage))
}

fn prices_by_name(name: &str) -> Option<ModelPrices> {
    PRICE_LIST
        .iter()
        .filter(|(listed, _)| {
            name.strip_prefix(listed)
                .is_some_and(|rest| rest.is_empty() || same_price_suffix(rest))
        })
        .max_by_key(|(listed, _)| listed.len())
        .map(|&(_, prices)| prices)
}

/// `-high`, `-2026-09-22`: words that don't make it another model.
fn same_price_suffix(rest: &str) -> bool {
    rest.strip_prefix('-').is_some_and(|words| {
        words.split('-').all(|word| {
            !word.is_empty()
                && (word.bytes().all(|byte| byte.is_ascii_digit())
                    || SAME_PRICE_WORDS.contains(&word))
        })
    })
}

#[cfg(test)]
mod tests {
    use factory_module_api::agent::UsageScope;

    use super::*;

    fn usage() -> UsageReport {
        UsageReport::new(UsageScope::Turn)
    }

    #[test]
    fn each_kind_of_token_is_priced_once_at_its_own_rate() {
        let sol = model_prices("gpt-6.2-sol").unwrap();
        let million = 1_000_000;
        assert_eq!(
            sol.cost_micros(&usage().with_input_tokens(million)),
            2_000_000
        );
        assert_eq!(
            sol.cost_micros(&usage().with_cache_read_tokens(million)),
            100_000
        );
        assert_eq!(
            sol.cost_micros(&usage().with_cache_write_tokens(million)),
            2_500_000
        );
        assert_eq!(
            sol.cost_micros(&usage().with_output_tokens(million)),
            10_000_000
        );
        assert_eq!(
            sol.cost_micros(&usage().with_reasoning_tokens(million)),
            10_000_000
        );
        // A Codex turn: 600 new input tokens, 400 read from the cache, 100 out and 50 reasoning.
        // Pricing all 1,000 input tokens as new would make it 0.0036; the cache saves 0.00076.
        let turn = usage()
            .with_input_tokens(600)
            .with_cache_read_tokens(400)
            .with_output_tokens(100)
            .with_reasoning_tokens(50);
        assert_eq!(sol.cost_micros(&turn), 1_200 + 40 + 1_000 + 500);
        assert_eq!(estimate_cost_micros("gpt-6.2-sol", &turn), Some(2_740));
    }

    #[test]
    fn costs_round_to_the_nearest_millionth_of_a_dollar() {
        // $0.10 per million: four tokens are 0.4 micros, five are 0.5.
        let luna = model_prices("gpt-6-luna").unwrap();
        assert_eq!(luna.cost_micros(&usage().with_input_tokens(4)), 0);
        assert_eq!(luna.cost_micros(&usage().with_input_tokens(5)), 1);
        assert_eq!(luna.cost_micros(&usage()), 0);
        // Huge counts don't overflow.
        let all = usage()
            .with_input_tokens(u64::MAX)
            .with_output_tokens(u64::MAX);
        let astra = model_prices("gpt-6.2-astra").unwrap();
        assert_eq!(astra.cost_micros(&all), u64::MAX);
    }

    #[test]
    fn models_are_found_by_name_with_an_effort_or_date_after_it() {
        let neon = model_prices("gemini-4-neon");
        assert!(neon.is_some());
        for name in [
            "gemini-4-neon-high",
            "gemini-4-neon-medium",
            "Gemini-4-Neon",
            "models/gemini-4-neon",
            " gemini-4-neon-latest ",
        ] {
            assert_eq!(model_prices(name), neon, "{name}");
        }
        let luna = model_prices("gpt-6-luna");
        for name in [
            "gpt-6-luna-2026-09-22",
            "openai/gpt-6-luna",
            "gpt-6-luna/low",
        ] {
            assert_eq!(model_prices(name), luna, "{name}");
        }
        // Each version has its own entry, never a neighbour's.
        assert_ne!(model_prices("gpt-6.1-sol"), model_prices("gpt-6-sol"));
        assert_eq!(
            model_prices("gemini-3.8-flash-low").map(|p| p.output),
            Some(7_500_000)
        );
    }

    #[test]
    fn models_bruk_has_no_price_for_get_none_rather_than_zero() {
        for name in [
            "",
            "gpt-6",
            "gpt-6.2",
            "gpt-6.2-solar",
            "gpt-5.5-pro",
            "gpt-6.2-sol-fast",
            "gemini-3.8-flash-lite",
            "gemini-4-neon-preview",
            "claude-opus-5-5",
            "default",
        ] {
            assert_eq!(model_prices(name), None, "{name}");
            assert_eq!(
                estimate_cost_micros(name, &usage().with_input_tokens(1_000)),
                None,
                "{name}"
            );
        }
    }

    #[test]
    fn every_model_antigravity_offers_has_a_price() {
        // The values of its `model` option, and the `<model>-<level>` ids it offers instead for a
        // model with only one thinking level.
        for (model, _) in factory_module_antigravity::MODELS {
            let prices = model_prices(model);
            assert!(prices.is_some(), "{model}");
            for level in ["low", "medium", "high", "extra_high"] {
                assert_eq!(
                    model_prices(&format!("{model}-{level}")),
                    prices,
                    "{model}-{level}"
                );
            }
        }
        // Gemini 3.7 and 3.5 Flash cost what the API answers their requests with.
        assert_eq!(
            model_prices("gemini-3.7-flash"),
            model_prices("gemini-3.8-flash")
        );
        assert_eq!(
            model_prices("gemini-3.5-flash"),
            model_prices("gemini-3.6-flash")
        );
        assert_ne!(
            model_prices("gemini-3.5-flash"),
            model_prices("gemini-3.5-flash-lite")
        );
        let pro = model_prices("gemini-3.1-pro").unwrap();
        assert_eq!(
            (pro.input, pro.cache_read, pro.output),
            (2_000_000, 200_000, 12_000_000)
        );
    }

    #[test]
    fn the_list_is_consistent() {
        let mut names: Vec<&str> = PRICE_LIST.iter().map(|(name, _)| *name).collect();
        for (name, prices) in PRICE_LIST {
            assert_eq!(*name, name.to_ascii_lowercase(), "{name}");
            assert_eq!(model_prices(name), Some(*prices), "{name}");
            assert!(prices.input > 0 && prices.output > 0, "{name}");
            assert!(prices.cache_read < prices.input, "{name}");
            assert!(prices.cache_write >= prices.input, "{name}");
            assert!(prices.output >= prices.input, "{name}");
        }
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), PRICE_LIST.len());
    }
}
