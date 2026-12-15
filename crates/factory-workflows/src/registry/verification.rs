//! Only an exact receipt can resolve an interrupted dispatch. No execution
//! request or provider credentials are part of the stored correlation.

use super::{Descriptor, Operation};
use crate::machine::Work;
pub use factory_module_api::verification::{Evidence, OperationId, Verification};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerificationMethod {
    /// Local, durable gate answer or completed child snapshot.
    Checkpoint,
    /// Ask the original provider only when it supplies a read-only verifier.
    Provider,
    /// A fresh observation of files, process state or labels cannot prove an effect.
    Unsupported,
}

impl Descriptor {
    pub fn verification_method(&self) -> VerificationMethod {
        match self.operation {
            Operation::Gate | Operation::Composite(_) => VerificationMethod::Checkpoint,
            Operation::Module(..) | Operation::Comment => VerificationMethod::Provider,
            _ => VerificationMethod::Unsupported,
        }
    }

    fn complete(&self, value: &Value, review_id: Option<&str>) -> bool {
        let Some(fields) = value.as_object() else {
            return false;
        };
        // File reviews add one occurrence-specific output. Legacy gates
        // must still return exactly their original set of fields.
        let gate = self.operation == Operation::Gate;
        if gate && value["review_id"].as_str() != review_id {
            return false;
        }
        let mut expected = self
            .outputs
            .iter()
            .filter(|(key, _)| !(gate && review_id.is_none() && key.as_str() == "review_id"));
        // Even a port that was optional for authoring can affect a guard. Require
        // the entire declared result, with no unexpected or private fields.
        fields.len() == expected.clone().count()
            && expected.all(|(key, port)| {
                fields
                    .get(key)
                    .is_some_and(|value| port.value_type.accepts(value))
            })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Correlation {
    id: OperationId,
    src: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    review_id: Option<String>,
}

impl Correlation {
    /// Use stable, non-secret account and target identifiers. Never pass credentials
    /// or a request body. The random attempt token changes even on snapshot rewind.
    pub fn new(work: &Work, provider: &str, account: &str, target: &str) -> Result<Self, String> {
        if [
            provider,
            account,
            target,
            &work.src,
            &work.invoke_id,
            &work.id.run_id,
            &work.id.runtime_id,
            &work.id.attempt,
        ]
        .iter()
        .any(|s| s.trim().is_empty())
            || work.id.path.is_empty()
        {
            return Err(
                "Cannot bind an operation without its original identity and destination".into(),
            );
        }
        let bytes = serde_json::to_vec(&(
            "bruk.operation.v1",
            &work.id,
            &work.invoke_id,
            &work.src,
            provider,
            account,
            target,
        ))
        .map_err(|_| "Cannot encode operation identity")?;
        Ok(Self {
            id: OperationId::from_digest(Sha256::digest(bytes).into()),
            src: work.src.clone(),
            review_id: work.review_id().map(str::to_owned),
        })
    }

    pub fn id(&self) -> OperationId {
        self.id
    }

    /// Recompute `current` from the outstanding work and live destination before
    /// lookup, then check it again here. The result can be committed before delivery.
    pub fn accept(
        &self,
        descriptor: &Descriptor,
        current: &Self,
        receipt: Option<Evidence>,
    ) -> Evidence {
        let unknown = || Evidence::new(self.id, Verification::Unknown);
        let Some(evidence) = receipt else {
            return unknown();
        };
        if self != current
            || descriptor.src != self.src
            || evidence.operation_id != self.id
            || descriptor.verification_method() == VerificationMethod::Unsupported
        {
            return unknown();
        }
        let valid = match &evidence.outcome {
            Verification::Completed(output) => {
                descriptor.complete(output, self.review_id.as_deref())
            }
            Verification::Failed(error) => {
                error["message"]
                    .as_str()
                    .is_some_and(|m| !m.trim().is_empty())
                    && error.get("code").is_none_or(Value::is_string)
                    && error.as_object().is_some_and(|map| {
                        map.keys()
                            .all(|key| matches!(key.as_str(), "message" | "code"))
                    })
            }
            Verification::NeverExecuted => evidence.usage.is_none(),
            _ => false,
        };
        if valid { evidence } else { unknown() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{machine::WorkId, registry::Registry};
    use serde_json::json;

    fn work(src: &str) -> Work {
        Work {
            id: WorkId {
                run_id: "r1".into(),
                path: "review/check".parse().unwrap(),
                runtime_id: "w1".into(),
                attempt: "a1".into(),
            },
            invoke_id: "check".into(),
            src: src.into(),
            input: json!({"body":"private content"}),
        }
    }

    #[test]
    fn credentials_and_arguments_are_absent_and_other_receipts_cannot_match() {
        let registry = Registry::default();
        let desc = registry.resolve("bruk.comment").unwrap();
        let job = work(&desc.src);
        let bind = |w: &Work| Correlation::new(w, "tracker", "personal", "private target").unwrap();
        let saved = bind(&job);
        let json = serde_json::to_string(&saved).unwrap();
        for item in ["private", "personal", "tracker"] {
            assert!(!json.contains(item));
        }
        assert_eq!(serde_json::from_str::<Correlation>(&json).unwrap(), saved);
        let mut others = vec![
            Correlation::new(&job, "tracker", "personal", "other target").unwrap(),
            Correlation::new(&job, "tracker", "shared", "private target").unwrap(),
            Correlation::new(&job, "fork", "personal", "private target").unwrap(),
            bind(&work("bruk.status")),
        ];
        let mut changed = job.clone();
        changed.id.attempt = "a2".into();
        others.push(bind(&changed));
        changed = job.clone();
        changed.id.path = "report/check".parse().unwrap();
        others.push(bind(&changed));
        changed = job.clone();
        changed.id.run_id = "r2".into();
        others.push(bind(&changed));
        let receipt = Evidence::new(saved.id(), Verification::NeverExecuted);
        assert_eq!(saved.accept(desc, &saved, Some(receipt.clone())), receipt);
        for other in others {
            let wrong = Evidence::new(other.id(), Verification::NeverExecuted);
            assert_eq!(
                saved.accept(desc, &saved, Some(wrong)).outcome,
                Verification::Unknown
            );
            assert_eq!(
                saved.accept(desc, &other, Some(receipt.clone())).outcome,
                Verification::Unknown
            );
        }
        assert_eq!(
            saved.accept(desc, &saved, None).outcome,
            Verification::Unknown
        );
    }

    #[test]
    fn only_the_reviewed_occurrence_can_supply_the_review_reference() {
        let registry = Registry::default();
        let desc = registry.resolve("bruk.gate").unwrap();
        let mut job = work(&desc.src);
        job.input = json!({"artifacts":{"inputs":{}}});
        let saved = Correlation::new(&job, "bruk", "local", "gate").unwrap();
        for reference in ["a1", "a2"] {
            let answer = Verification::Completed(json!({
                "choice":"approve","note":"","output":"","exit_code":0,"status":"completed",
                "review_id":reference
            }));
            let receipt = Evidence::new(saved.id(), answer.clone());
            assert_eq!(
                saved.accept(desc, &saved, Some(receipt)).outcome,
                if reference == "a1" {
                    answer
                } else {
                    Verification::Unknown
                }
            );
        }
    }

    #[test]
    fn only_complete_results_and_execution_errors_can_be_recovered() {
        let registry = Registry::default();
        let desc = registry.resolve("bruk.gate").unwrap();
        let saved = Correlation::new(&work(&desc.src), "bruk", "local", "gate").unwrap();
        let verify = |result| {
            saved
                .accept(desc, &saved, Some(Evidence::new(saved.id(), result)))
                .outcome
        };
        let answer = Verification::Completed(json!({
            "choice":"request_changes","note":"tighten tests","output":"tighten tests",
            "exit_code":1,"status":"failed"
        }));
        assert_eq!(verify(answer.clone()), answer);
        let failure = Verification::Failed(json!({"message":"gate unavailable"}));
        assert_eq!(verify(failure.clone()), failure);
        for bad in [
            Verification::Completed(json!({"choice":"approve"})),
            Verification::Completed(
                json!({"choice":"approve","note":"","output":"","exit_code":"0","status":"ok"}),
            ),
            Verification::Failed(json!({})),
            Verification::Failed(json!({"message":""})),
            Verification::Unknown,
        ] {
            assert_eq!(verify(bad), Verification::Unknown);
        }
        let secret = Verification::Failed(json!({"message":"secret"}));
        assert!(!format!("{secret:?}").contains("secret"));
        let desc = registry.resolve("bruk.shell").unwrap();
        let shell = Correlation::new(&work(&desc.src), "bruk", "local", "shell").unwrap();
        let unprovable = Evidence::new(shell.id(), Verification::NeverExecuted);
        assert_eq!(
            shell.accept(desc, &shell, Some(unprovable)).outcome,
            Verification::Unknown
        );
    }
}
