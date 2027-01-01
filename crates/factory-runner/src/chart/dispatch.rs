use super::*;

/// Decode already-bound arguments straight into the executor's request.
/// Invocation and operation identities come only from the live machine.
pub(super) fn arguments<T: serde::de::DeserializeOwned>(
    work: &Work,
    title: &str,
) -> Result<T, RunnerError> {
    let mut args = work.dispatch_input();
    args["id"] = json!(work.invoke_id);
    args["name"] = json!(title);
    serde_json::from_value(args)
        .map_err(|e| RunnerError::Process(format!("Invalid {} arguments: {e}", work.src)))
}

pub(super) fn dispatch(
    env: &mut StepEnv<'_>,
    index: usize,
    work: &Work,
    desc: &Descriptor,
    title: &str,
    operation: &StepDispatch,
    attempt: Option<u32>,
) -> StepResult {
    let input = StepInput {
        machine: Some((work, operation)),
        index,
        path: work.id.path.clone(),
        attempt,
        max_attempts: None,
    };
    let mut result = || -> Result<StepResult, RunnerError> {
        Ok(match &desc.operation {
            Operation::Agent => arguments::<AgentTaskStepDef>(work, title)?.run(env, &input),
            Operation::Shell => arguments::<ShellCommandStepDef>(work, title)?.run(env, &input),
            Operation::Gate => arguments::<ApprovalGateStepDef>(work, title)?.run(env, &input),
            Operation::Comment => arguments::<CommentOnIssueStepDef>(work, title)?.run(env, &input),
            Operation::Status => arguments::<SetIssueStatusStepDef>(work, title)?.run(env, &input),
            Operation::Module(module, step) => ModuleStepDef {
                id: work.invoke_id.clone(),
                name: title.into(),
                uses: factory_module_api::steps::step_type_uses(module, step),
                with: serde_json::from_value({
                    let mut args = work.input.clone();
                    if desc.accepts_artifacts()
                        && let Some(map) = args.as_object_mut()
                    {
                        map.remove("artifacts");
                        map.remove("artifact_versions");
                    }
                    args
                })
                .map_err(|e| RunnerError::ModuleStep(e.to_string()))?,
            }
            .run(env, &input),
            Operation::Reset => {
                if !env.is_isolated_worktree && env.lane.is_none() {
                    return Err(RunnerError::Worktree(
                        "Cannot discard changes in the project checkout".into(),
                    ));
                }
                run_git(&env.working_dir, &["checkout", "--", "."])
                    .map_err(RunnerError::Worktree)?;
                log::info!(target: "bruk::workflow",
                    "workflow.loop.discarded {} step_index={index}", work.id.log_fields());
                Ok(StepOutput::default()).into()
            }
            _ => {
                return Err(RunnerError::Process(format!(
                    "Unexpected host request {}",
                    work.src
                )));
            }
        })
    };
    result().unwrap_or_else(|e| Err(e).into())
}

pub(super) fn completed(
    work: &Work,
    desc: &Descriptor,
    output: StepOutput,
) -> Result<Value, String> {
    let capture = output.capture;
    let mut result =
        json!({"output":capture.output,"exit_code":capture.exit_code,"status":"completed"});
    match desc.operation {
        Operation::Agent => {
            result["final_message"] = json!(
                output
                    .outputs
                    .get(&format!("{}.final_message", work.invoke_id))
                    .ok_or("Missing final message")?
            );
        }
        Operation::Shell => {
            result["stdout"] = Value::String(capture.stdout);
            result["stderr"] = Value::String(capture.stderr);
        }
        Operation::Gate => {
            result["choice"] = json!(
                output
                    .outputs
                    .get(&format!("{}.choice", work.invoke_id))
                    .ok_or("Missing gate choice")?
            );
            result["note"] = json!(capture.output);
            if let Some(reference) = work.review_id() {
                result["review_id"] = json!(reference);
            }
        }
        Operation::Module(..) => {
            for (name, port) in &desc.outputs {
                if result.get(name).is_some() {
                    continue;
                }
                let Some(raw) = output.outputs.get(&format!("{}.{name}", work.invoke_id)) else {
                    if port.required {
                        return Err(format!("Missing required output '{name}'"));
                    }
                    continue;
                };
                let value = if port.value_type == StepValueType::Text {
                    json!(raw)
                } else {
                    serde_json::from_str(raw).map_err(|_| format!("Invalid output '{name}'"))?
                };
                if !port.value_type.accepts(&value) {
                    return Err(format!("Unexpected type for output '{name}'"));
                }
                result[name] = value;
            }
        }
        _ => {}
    }
    if let Some(files) = desc.artifacts(&work.input)? {
        for name in files.outputs.keys() {
            if let Some(version) = output
                .outputs
                .get(&format!("{}.artifacts.{name}", work.invoke_id))
            {
                result["artifacts"][name] = json!(version);
            }
        }
    }
    Ok(result)
}
