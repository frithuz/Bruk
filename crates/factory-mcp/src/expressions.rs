use crate::server::Help;
use factory_workflows::expressions::{Expression, Template};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

pub fn register(help: &mut Help) {
    help.add(
        "evaluate_expression",
        "Evaluate one expression or template against supplied JSON roots.",
        evaluate,
    );
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Expression,
    Template,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Sample {
    mode: Mode,
    source: String,
    #[serde(default)]
    inputs: Value,
    #[serde(default)]
    steps: Value,
    #[serde(default)]
    context: Value,
    #[serde(default)]
    event: Value,
}

fn evaluate(a: Sample) -> Result<Value, &'static str> {
    let scope = json!({
        "inputs": a.inputs,
        "steps": a.steps,
        "context": a.context,
        "event": a.event
    });
    let result = match a.mode {
        Mode::Expression => Expression::parse(&a.source).and_then(|expr| expr.evaluate(&scope)),
        Mode::Template => {
            Template::parse(&Value::String(a.source)).and_then(|t| t.evaluate(&scope))
        }
    };
    Ok(match result {
        Ok(value) => json!({"value": value}),
        Err(diagnostic) => json!({"diagnostic": diagnostic}),
    })
}
