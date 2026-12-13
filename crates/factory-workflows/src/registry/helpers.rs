//! Pure implementations used by the statechart bindings. Parsing never reads a run's
//! context, consumes randomness or requests work. Fields are relative to user context.

use serde_json::{Map, Value};

pub(super) fn parameters<'a>(
    spec: &'a Value,
    name: &str,
    extra: &[&str],
) -> Result<(&'a Map<String, Value>, String), String> {
    let object = spec.as_object().ok_or("Expected a named implementation")?;
    if spec["type"].as_str() != Some(name) {
        return Err(format!("Expected type '{name}'"));
    }
    if let Some(key) = object
        .keys()
        .find(|k| !matches!(k.as_str(), "type" | "params"))
    {
        return Err(format!("{name} does not accept '{key}'"));
    }
    let params = spec["params"]
        .as_object()
        .ok_or_else(|| format!("{name} needs params"))?;
    if let Some(key) = params
        .keys()
        .find(|k| *k != "field" && !extra.contains(&k.as_str()))
    {
        return Err(format!("{name} does not accept params.{key}"));
    }
    let field = spec["params"]["field"].as_str().unwrap_or_default();
    validate_field(field)?;
    Ok((params, field.to_owned()))
}

fn validate_field(field: &str) -> Result<(), String> {
    // Bound nesting even for a field that will create missing parent objects.
    if field.split('.').count() > 32
        || field.split('.').any(|part| {
            part.is_empty()
                || !part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        })
    {
        return Err(
            "params.field must name a context field with 1–32 dot-separated identifiers".into(),
        );
    }
    Ok(())
}

fn positive(params: &Map<String, Value>, key: &str) -> Result<u32, String> {
    params
        .get(key)
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| *n > 0)
        .ok_or_else(|| format!("params.{key} must be an integer from 1 to {}", u32::MAX))
}

fn counter(context: &Value, field: &str) -> Result<u32, String> {
    field
        .split('.')
        .try_fold(context, |value, key| value.get(key))
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| {
            format!(
                "context.{field} must be an initialized counter from 0 to {}",
                u32::MAX
            )
        })
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Increment { field: String },
    Reset { field: String },
    Assign { field: String, value: Value },
}

impl Action {
    pub fn parse(spec: &Value) -> Result<Self, String> {
        match spec["type"].as_str() {
            Some("bruk.increment") => Ok(Self::Increment {
                field: parameters(spec, "bruk.increment", &[])?.1,
            }),
            Some("bruk.reset") => Ok(Self::Reset {
                field: parameters(spec, "bruk.reset", &[])?.1,
            }),
            Some("bruk.assign") => {
                let (params, field) = parameters(spec, "bruk.assign", &["value"])?;
                let value = params
                    .get("value")
                    .ok_or("bruk.assign needs params.value")?
                    .clone();
                Ok(Self::Assign { field, value })
            }
            _ => Err("Expected a bruk.assign, bruk.increment or bruk.reset action".into()),
        }
    }

    /// Static write set for parallel ownership checks. Expressions can supply an
    /// assignment's value, never its destination.
    pub fn field(&self) -> &str {
        match self {
            Self::Increment { field } | Self::Reset { field } | Self::Assign { field, .. } => field,
        }
    }

    /// The caller renders the assignment value against the same scope as its guard.
    /// Reset initializes the counter to zero. Increment requires an initialized counter.
    pub fn apply(&self, context: &mut Value) -> Result<(), String> {
        let field = self.field();
        validate_field(field)?;
        let next = match self {
            Self::Increment { .. } => Value::from(
                counter(context, field)?
                    .checked_add(1)
                    .ok_or_else(|| format!("context.{field} counter overflow"))?,
            ),
            Self::Reset { .. } => Value::from(0),
            Self::Assign { value, .. } => value.clone(),
        };
        let mut slot = context;
        for key in field.split('.') {
            slot = slot
                .as_object_mut()
                .ok_or_else(|| format!("Cannot write context.{field} through a non-object"))?
                .entry(key)
                .or_insert_with(|| Value::Object(Map::new()));
        }
        *slot = next;
        Ok(())
    }
}

/// Increment before starting each attempt. The limit counts the first attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttemptsLeft {
    field: String,
    limit: u32,
}

impl AttemptsLeft {
    pub fn parse(spec: &Value) -> Result<Self, String> {
        let (params, field) = parameters(spec, "bruk.attempts_left", &["limit"])?;
        Ok(Self {
            field,
            limit: positive(params, "limit")?,
        })
    }

    pub fn evaluate(&self, context: &Value) -> Result<bool, String> {
        Ok(counter(context, &self.field)? < self.limit)
    }
}

/// Exponential delay in whole milliseconds. The first retry waits base_ms.
/// Jitter is an optional symmetric fraction of the capped delay, from 0 to 1.
#[derive(Debug, Clone, PartialEq)]
pub struct Backoff {
    field: String,
    base_ms: u32,
    max_ms: u32,
    jitter: f64,
}

impl Backoff {
    pub fn parse(spec: &Value) -> Result<Self, String> {
        let (params, field) = parameters(spec, "bruk.backoff", &["base_ms", "max_ms", "jitter"])?;
        let base_ms = positive(params, "base_ms")?;
        let max_ms = positive(params, "max_ms")?;
        if base_ms > max_ms {
            return Err("params.max_ms must be at least params.base_ms".into());
        }
        let jitter = match params.get("jitter") {
            None => 0.0,
            Some(n) => n
                .as_f64()
                .filter(|n| (0.0..=1.0).contains(n))
                .ok_or("params.jitter must be a fraction from 0 to 1")?,
        };
        Ok(Self {
            field,
            base_ms,
            max_ms,
            jitter,
        })
    }

    /// Sample 0.5 yields the nominal delay. A positive lower bound prevents
    /// turning a timer into an automatic transition at the jitter minimum.
    pub fn millis(&self, context: &Value, sample: f64) -> Result<u64, String> {
        if !(0.0..=1.0).contains(&sample) {
            return Err("Expected a jitter sample from 0 to 1".into());
        }
        let attempt = counter(context, &self.field)?;
        let exponent = attempt
            .checked_sub(1)
            .ok_or("Backoff requires at least one attempt")?;
        let delay = (u64::from(self.base_ms) << exponent.min(32)).min(u64::from(self.max_ms));
        let factor = 1.0 + self.jitter * (2.0 * sample - 1.0);
        Ok((delay as f64 * factor)
            .round()
            .clamp(1.0, f64::from(self.max_ms)) as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_actions_change_their_declared_context_fields() {
        let reset =
            Action::parse(&json!({"type":"bruk.reset","params":{"field":"tests.count"}})).unwrap();
        let increment =
            Action::parse(&json!({"type":"bruk.increment","params":{"field":"tests.count"}}))
                .unwrap();
        let assign = Action::parse(
            &json!({"type":"bruk.assign","params":{"field":"tests.result","value":[1,true,null]}}),
        )
        .unwrap();
        let guard = AttemptsLeft::parse(
            &json!({"type":"bruk.attempts_left","params":{"field":"tests.count","limit":3}}),
        )
        .unwrap();
        let mut context = json!({"review":{"count":7}});
        assert_eq!(reset.field(), "tests.count");
        assert_eq!(increment.field(), reset.field());
        assert_eq!(assign.field(), "tests.result");
        reset.apply(&mut context).unwrap();
        for attempt in 1..=3 {
            assert!(guard.evaluate(&context).unwrap());
            increment.apply(&mut context).unwrap();
            assert_eq!(context["tests"]["count"], attempt);
        }
        assert!(!guard.evaluate(&context).unwrap());
        assign.apply(&mut context).unwrap();
        reset.apply(&mut context).unwrap();
        assert!(guard.evaluate(&context).unwrap());
        assert_eq!(
            context,
            json!({"review":{"count":7}, "tests":{"count":0,"result":[1,true,null]}})
        );
    }

    #[test]
    fn invalid_actions_and_counters_fail_without_mutation() {
        for bad in [
            json!({}),
            json!({"field":"a..b"}),
            json!({"field":"{{ event.path }}"}),
            json!({"field":"n","value":99}),
            json!({"field":"a.".repeat(32)+"z"}),
        ] {
            assert!(Action::parse(&json!({"type":"bruk.increment","params":bad})).is_err());
        }
        let action =
            Action::parse(&json!({"type":"bruk.increment","params":{"field":"n"}})).unwrap();
        for original in [
            json!({}),
            json!({"n":null}),
            json!({"n":-1}),
            json!({"n":u32::MAX}),
            json!({"n":1.5}),
            json!({"n":"secret"}),
        ] {
            let mut context = original.clone();
            assert!(!action.apply(&mut context).unwrap_err().contains("secret"));
            assert_eq!(context, original);
        }
        let reset = Action::Reset {
            field: "n.count".into(),
        };
        assert!(reset.apply(&mut json!({"n":1})).is_err());
        for limit in [json!(0), json!(-2), json!("3"), json!(4294967296_u64)] {
            assert!(
                AttemptsLeft::parse(
                    &json!({"type":"bruk.attempts_left","params":{"field":"n","limit":limit}})
                )
                .is_err()
            );
        }
    }

    #[test]
    fn exponential_waits_are_bounded_even_at_extreme_counts_and_jitter() {
        let mut spec =
            json!({"type":"bruk.backoff","params":{"field":"n","base_ms":100,"max_ms":500}});
        let delay = Backoff::parse(&spec).unwrap();
        for (n, expected) in [(1, 100), (2, 200), (3, 400), (4, 500), (u32::MAX, 500)] {
            assert_eq!(delay.millis(&json!({"n":n}), 0.0), Ok(expected));
        }
        assert!(delay.millis(&json!({"n":0}), 0.5).is_err());
        spec["params"]["jitter"] = json!(1.0);
        let delay = Backoff::parse(&spec).unwrap();
        let context = json!({"n":3});
        for (sample, expected) in [(0., 1), (0.25, 200), (0.5, 400), (1., 500)] {
            assert_eq!(delay.millis(&context, sample), Ok(expected));
        }
        assert!(delay.millis(&context, f64::NAN).is_err());
    }

    #[test]
    fn invalid_delay_parameters_fail_during_inspection() {
        for (key, value) in [
            ("base_ms", json!(0)),
            ("max_ms", json!(10)),
            ("max_ms", json!(11.1)),
            ("jitter", json!(1.1)),
            ("jitter", json!("0.1")),
            ("extra", json!(true)),
        ] {
            let mut spec = json!({"type":"bruk.backoff","params":{"field":"count","base_ms":100,"max_ms":500}});
            spec["params"][key] = value;
            assert!(Backoff::parse(&spec).unwrap_err().contains(key));
        }
    }
}
