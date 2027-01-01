//! Workflow step types (`step.type`): the steps modules contribute, and running them for the
//! workflow runner.
//!
//! A workflow names a type as `module/<module id>/<step type id>` in `invoke.src`, so two
//! modules' types never clash. Its descriptor and form are asked for once, when the module is
//! turned on, and checked: the descriptor on its own, and the form against the descriptor's
//! inputs. Each step runs while the module counts as busy (so it can't be turned off under a
//! run), with inputs prepared and checked before the module sees them, the step's environment
//! behind a token that is good only for the call, and the run's secrets removed from every log
//! line, the outcome and the error. Usage a step reports is passed on as it is: a step that
//! reports tokens but no cost keeps no cost, as an agent's turn does.

use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use factory_module_api::{
    CancelToken, ModuleError, ModuleId, StepTypeId,
    settings::{SettingsMap, SettingsSchema},
    steps::{
        ModelRequest, StepExecOutcome, StepExecRequest, StepLogEntry, StepLogSink,
        StepTypeDescriptor, WorkflowStepHandler, step_type_uses,
    },
    verification::{Evidence, OperationId, OperationVerifier},
};
use factory_secrets::SecretRedactor;

use crate::{
    HostError, ModuleHost, SessionEnvironment,
    host::{Busy, ModuleActivity, guard},
    log::ActiveRedactors,
    telemetry::{Context, Operation, Outcome, Source, Span},
};

/// A step type a module that is on contributes, as the Workflow Editor offers it.
#[derive(Debug, Clone, PartialEq)]
pub struct StepTypeInfo {
    pub module_id: ModuleId,
    /// The name of the module it comes from, for its badge.
    pub module_name: String,
    /// Host routing key without the source prefix: `<module id>/<step type id>`.
    pub uses: String,
    pub descriptor: StepTypeDescriptor,
    /// The step inspector's form, whose values are a step's `with:`.
    pub schema: SettingsSchema,
}

/// A step type of a loaded module that is on.
#[derive(Clone)]
pub(crate) struct LoadedStepType {
    pub(crate) module_id: ModuleId,
    module_name: String,
    uses: String,
    handler: Arc<dyn WorkflowStepHandler>,
    /// Asked for once, when the module was turned on, as was the form.
    descriptor: StepTypeDescriptor,
    schema: SettingsSchema,
    ctx: crate::host::HostContext,
    activity: Arc<ModuleActivity>,
}

impl LoadedStepType {
    pub(crate) fn uses(&self) -> &str {
        &self.uses
    }

    fn info(&self) -> StepTypeInfo {
        StepTypeInfo {
            module_id: self.module_id.clone(),
            module_name: self.module_name.clone(),
            uses: self.uses.clone(),
            descriptor: self.descriptor.clone(),
            schema: self.schema.clone(),
        }
    }
}

/// One step a run asks a module's step type to do.
///
/// The host turns it into the module's [`StepExecRequest`]: it prepares and checks the inputs,
/// and gives the module a token for the environment instead of the values.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct StepRunRequest {
    telemetry: Option<Context>,
    /// The same durable key is used when recovering a lost result.
    pub operation_id: Option<OperationId>,
    pub run_id: String,
    /// The step's id in the workflow.
    pub step_id: String,
    pub step_name: String,
    /// The step's `with:`, its `{{ }}` expressions rendered.
    pub with: SettingsMap,
    pub working_dir: PathBuf,
    pub project_id: Option<u64>,
    pub project_name: String,
    pub issue_number: Option<u32>,
    /// The attempt, when the step is in a loop.
    pub attempt: Option<u32>,
    /// The project's variables and "Agent and steps" secrets.
    pub environment: SessionEnvironment,
    /// The run's redactor. Without one, the host builds one from the environment's secrets.
    pub redactor: Option<Arc<SecretRedactor>>,
}

impl StepRunRequest {
    pub fn new(step_id: impl Into<String>, working_dir: impl Into<PathBuf>) -> Self {
        Self {
            telemetry: None,
            operation_id: None,
            run_id: String::new(),
            step_id: step_id.into(),
            step_name: String::new(),
            with: SettingsMap::new(),
            working_dir: working_dir.into(),
            project_id: None,
            project_name: String::new(),
            issue_number: None,
            attempt: None,
            environment: SessionEnvironment::new(),
            redactor: None,
        }
    }

    #[must_use]
    pub fn with_telemetry(mut self, parent: Context) -> Self {
        self.telemetry = Some(parent);
        self
    }

    #[must_use]
    pub fn with_operation_id(mut self, id: OperationId) -> Self {
        self.operation_id = Some(id);
        self
    }

    #[must_use]
    pub fn with_run_id(mut self, run_id: impl Into<String>) -> Self {
        self.run_id = run_id.into();
        self
    }

    #[must_use]
    pub fn with_step_name(mut self, name: impl Into<String>) -> Self {
        self.step_name = name.into();
        self
    }

    #[must_use]
    pub fn with_inputs(mut self, with: SettingsMap) -> Self {
        self.with = with;
        self
    }

    #[must_use]
    pub fn with_project(mut self, id: Option<u64>, name: impl Into<String>) -> Self {
        self.project_id = id;
        self.project_name = name.into();
        self
    }

    #[must_use]
    pub fn with_issue_number(mut self, issue: Option<u32>) -> Self {
        self.issue_number = issue;
        self
    }

    #[must_use]
    pub fn with_attempt(mut self, attempt: Option<u32>) -> Self {
        self.attempt = attempt;
        self
    }

    #[must_use]
    pub fn with_environment(mut self, environment: SessionEnvironment) -> Self {
        self.environment = environment;
        self
    }

    #[must_use]
    pub fn with_redactor(mut self, redactor: Arc<SecretRedactor>) -> Self {
        self.redactor = Some(redactor);
        self
    }
}

/// Passes a step's log lines on with every live secret removed.
struct RedactingLog<'a> {
    pending: Mutex<VecDeque<StepLogEntry>>,
    telemetry: Option<&'a Context>,
    provider: &'a str,
    sink: &'a dyn StepLogSink,
    redactors: &'a ActiveRedactors,
}

struct Generation {
    request: Span,
    http: Option<Span>,
}

impl ModelRequest for Generation {
    fn response(&mut self, status: Option<u16>, outcome: Outcome) {
        if let Some(mut http) = self.http.take() {
            self.request.fields().http_status = status;
            http.fields().http_status = status;
            http.finish(outcome);
        }
    }

    fn finish(
        mut self: Box<Self>,
        outcome: Outcome,
        reported_model: Option<&str>,
        usage: Option<factory_module_api::agent::UsageReport>,
        incomplete: bool,
    ) {
        let fields = self.request.fields();
        fields.reported_model = reported_model.map(str::to_owned);
        fields.usage = usage;
        fields.incomplete = incomplete;
        fields.provider_outcome = Some(outcome);
        self.request.finish(outcome);
    }
}

impl StepLogSink for RedactingLog<'_> {
    fn model_request(&self, model: &str) -> Option<Box<dyn ModelRequest + '_>> {
        let mut request = self.telemetry?.child(Operation::ModelRequest);
        let fields = request.fields();
        fields.provider = Some(self.provider.to_owned());
        fields.requested_model = Some(model.to_owned());
        fields.source = Some(Source::Module);
        let mut http = request.child(Operation::HttpAttempt);
        http.fields().source = Some(Source::Module);
        Some(Box::new(Generation {
            request,
            http: Some(http),
        }))
    }

    fn log(&self, mut entry: StepLogEntry) {
        entry.message = self.redactors.redact(&entry.message);
        self.accept(Some(entry));
    }
}

impl RedactingLog<'_> {
    // Delay at most one record and a secret's worth of lookahead. A
    // blank line is a record boundary. Log labels never enter the matcher.
    fn accept(&self, next: Option<StepLogEntry>) {
        let mut pending = crate::lock(&self.pending);
        let flush = next.as_ref().is_none_or(|e| e.message.is_empty());
        pending.extend(next);
        let live = self.redactors.current();
        let needed = live.iter().map(|r| r.max_pattern_len()).max().unwrap_or(0);
        while let Some(head) = pending.front() {
            let mut lookahead = String::new();
            if !head.message.is_empty() {
                for entry in pending.iter().skip(1) {
                    if lookahead.len() >= needed {
                        break;
                    }
                    let n = entry
                        .message
                        .ceil_char_boundary((needed - lookahead.len()).min(entry.message.len()));
                    lookahead.push_str(&entry.message[..n]);
                }
                if !flush
                    && lookahead.len() < needed
                    && live
                        .iter()
                        .any(|r| r.needs_lookahead(&head.message, &lookahead))
                {
                    break;
                }
            }
            let mut entry = pending.pop_front().expect("front");
            let mut cut = 0;
            for redactor in &live {
                cut = cut.max(redactor.redact_record(&mut entry.message, &lookahead));
            }
            for tail in pending.iter_mut() {
                if cut == 0 {
                    break;
                }
                let take = cut.min(tail.message.len());
                tail.message.drain(..take);
                cut -= take;
            }
            // Short credentials can also match at an individual line end.
            entry.message = self.redactors.redact(&entry.message);
            self.sink.log(entry);
        }
    }
}

impl ModuleHost {
    /// The step types of the modules that are on, in load order.
    pub fn step_types(&self) -> Vec<StepTypeInfo> {
        let loaded = self.step_types_ref();
        let mut infos = Vec::new();
        for manifest in self.modules() {
            for id in &manifest.contributions.step_types {
                if let Some(step_type) = loaded.get(&step_type_uses(&manifest.id, id)) {
                    infos.push(step_type.info());
                }
            }
        }
        infos
    }

    /// The step type the invocation names, while its module is on.
    pub fn step_type(&self, uses: &str) -> Option<StepTypeInfo> {
        self.step_types_ref()
            .get(uses.trim())
            .map(LoadedStepType::info)
    }

    /// The module whose manifest lists the step type `uses` names, on or off.
    pub fn module_for_step_type(&self, uses: &str) -> Option<crate::ModuleInfo> {
        let (module, step) = factory_module_api::steps::split_step_type_uses(uses)?;
        self.module_info(module.as_str())
            .filter(|info| info.manifest.contributions.step_types.contains(&step))
    }

    /// The step type, with its module held busy until the result is dropped.
    fn loaded_step_type(&self, uses: &str) -> Result<(LoadedStepType, Busy), HostError> {
        if self.is_shut_down() {
            return Err(HostError::ShutDown);
        }
        if let Some(loaded) = self.step_types_ref().get(uses.trim()) {
            // Counted while the module is known to be on, so turning it off sees it.
            let busy = Busy::new(&loaded.activity);
            return Ok((loaded.clone(), busy));
        }
        match self.module_for_step_type(uses) {
            Some(module) => Err(HostError::ModuleOff {
                module: module.manifest.name,
            }),
            None => Err(HostError::UnknownStepType(uses.trim().to_owned())),
        }
    }

    /// Look up a receipt only after the operator has requested recovery and the caller
    /// has checked current permissions and the original provider, account and target.
    pub fn verify_step(
        &self,
        uses: &str,
        id: OperationId,
        cancel: &CancelToken,
    ) -> Option<Evidence> {
        let (loaded, _busy) = self.loaded_step_type(uses).ok()?;
        self.lookup_operation(id, cancel, || loaded.handler.operation_verifier())
    }

    pub(crate) fn lookup_operation<'a>(
        &self,
        id: OperationId,
        cancel: &CancelToken,
        verifier: impl FnOnce() -> Option<&'a dyn OperationVerifier>,
    ) -> Option<Evidence> {
        if cancel.is_cancelled() {
            return None;
        }
        let evidence = self
            .call("looking up an operation receipt", || match verifier() {
                Some(provider) => provider.lookup(id, cancel),
                None => Ok(None),
            })
            .ok()??;
        if cancel.is_cancelled() || evidence.operation_id != id {
            return None;
        }
        // Reject evidence containing a credential rather than delivering an altered
        // value to the workflow. This includes nested keys and variant names.
        fn safe(value: &serde_json::Value, redactors: &ActiveRedactors) -> bool {
            match value {
                serde_json::Value::String(text) => redactors.redact(text) == *text,
                serde_json::Value::Object(map) => map
                    .iter()
                    .all(|(k, v)| redactors.redact(k) == *k && safe(v, redactors)),
                serde_json::Value::Array(items) => items.iter().all(|v| safe(v, redactors)),
                _ => true,
            }
        }
        safe(
            &serde_json::to_value(&evidence).ok()?,
            &self.shared.redactors,
        )
        .then_some(evidence)
    }

    /// Runs one step of the step type `uses` names. Blocks; the run's thread calls it.
    ///
    /// The step's `with:` is prepared as
    /// [`StepTypeDescriptor::prepare_inputs`] says, and a step whose inputs don't fit fails
    /// ([`HostError::InvalidStepInputs`]) without reaching the module. While the module runs,
    /// its environment token resolves for it alone, and the run's redactor is live, so whatever
    /// the module logs through Bruk is redacted too. Each log line reaches `log` with every live
    /// secret removed, as do the outcome and the error; outputs the step type doesn't declare
    /// are left out, with a warning in the log. Usage the step reports tokens but no cost for
    /// keeps no cost: Bruk has no price list.
    pub fn run_step(
        &self,
        uses: &str,
        request: StepRunRequest,
        log: &dyn StepLogSink,
        cancel: &CancelToken,
    ) -> Result<StepExecOutcome, HostError> {
        let (loaded, _busy) = self.loaded_step_type(uses)?;
        let inputs = loaded
            .descriptor
            .prepare_inputs(&loaded.schema, &request.with)
            .map_err(|problems| HostError::InvalidStepInputs {
                step_type: loaded.descriptor.title.clone(),
                problems: self.shared.redactors.redact_value(problems),
            })?;
        let redactor = request
            .redactor
            .clone()
            .unwrap_or_else(|| Arc::new(request.environment.redactor()));
        let _redactor_lease = self.shared.redactors.register(redactor);
        let env_lease = loaded
            .ctx
            .environments
            .register(&loaded.module_id, request.environment);
        let mut exec = StepExecRequest::new(request.step_id.clone(), env_lease.token().clone())
            .with_run_id(request.run_id.clone())
            .with_step_name(request.step_name)
            .with_inputs(inputs)
            .with_working_dir(request.working_dir)
            .with_project_name(request.project_name);
        if let Some(id) = request.operation_id {
            exec = exec.with_operation_id(id);
        }
        if let Some(id) = request.project_id {
            exec = exec.with_project_id(id);
        }
        if let Some(issue) = request.issue_number {
            exec = exec.with_issue_number(issue);
        }
        if let Some(attempt) = request.attempt {
            exec = exec.with_attempt(attempt);
        }
        let redacting = RedactingLog {
            pending: Default::default(),
            telemetry: request
                .telemetry
                .as_ref()
                .filter(|c| c.belongs_to(&self.telemetry)),
            provider: loaded.module_id.as_str(),
            sink: log,
            redactors: &self.shared.redactors,
        };
        log::debug!(
            target: "bruk::modules",
            "step.started module={} step_type={} run_id={} invoke_id={}",
            loaded.module_id,
            loaded.uses,
            request.run_id,
            request.step_id
        );
        let outcome = self.call("running a workflow step", || {
            loaded.handler.execute(
                &loaded.ctx.for_project(request.project_id),
                exec,
                &redacting,
                cancel,
            )
        });
        redacting.accept(None);
        let mut outcome = match outcome {
            Ok(outcome) => self.shared.redactors.step_outcome(outcome),
            Err(err) => {
                // Host and provider errors can embed an entire request or response.
                // Keep that detail in the redacted transcript only.
                let code = match &err {
                    e if e.is_cancelled() => "cancelled",
                    HostError::Module(ModuleError::InvalidInput { .. }) => "invalid_input",
                    HostError::Module(ModuleError::Denied { .. }) => "access_denied",
                    HostError::Module(ModuleError::Process { .. }) => "process",
                    HostError::Module(ModuleError::Http { .. }) => "http",
                    HostError::Module(ModuleError::Storage { .. }) => "storage",
                    _ => "module_execution",
                };
                log::log!(
                    target: "bruk::modules",
                    if err.is_cancelled() { log::Level::Debug } else { log::Level::Warn },
                    "step.failed module={} step_type={} run_id={} invoke_id={} code={code}",
                    loaded.module_id,
                    loaded.uses,
                    request.run_id,
                    request.step_id
                );
                return Err(err);
            }
        };
        let undeclared: Vec<String> = outcome
            .outputs
            .keys()
            .filter(|id| loaded.descriptor.output(id).is_none())
            .cloned()
            .collect();
        for id in undeclared {
            outcome.outputs.remove(&id);
            redacting.warning(&format!(
                "{} gave the output `{id}`, which it doesn't declare, so Bruk left it out.",
                loaded.descriptor.title
            ));
        }
        redacting.accept(None);
        let (tokens, cost_micros) = outcome
            .usage
            .as_ref()
            .map_or((0, None), |usage| (usage.total_tokens(), usage.cost_micros));
        log::debug!(
            target: "bruk::modules",
            "step.finished module={} step_type={} run_id={} invoke_id={} status={:?} outputs={} tokens={tokens} cost_micros={cost_micros:?}",
            loaded.module_id,
            loaded.uses,
            request.run_id,
            request.step_id,
            outcome.status,
            outcome.outputs.len()
        );
        drop(env_lease);
        Ok(outcome)
    }
}

/// Checks the step types a module returns against its manifest, checks each descriptor and form,
/// and describes each. Called when the module is turned on, after [`Module::init`].
///
/// [`Module::init`]: factory_module_api::Module::init
pub(crate) fn collect_step_types(
    module_id: &ModuleId,
    module_name: &str,
    declared: &[StepTypeId],
    handlers: Vec<Arc<dyn WorkflowStepHandler>>,
    ctx: &crate::host::HostContext,
    activity: &Arc<ModuleActivity>,
) -> Result<Vec<LoadedStepType>, ModuleError> {
    let invalid = |message: String| ModuleError::InvalidManifest { message };
    let mut declared: Vec<&StepTypeId> = declared.iter().collect();
    let mut loaded: Vec<LoadedStepType> = Vec::new();
    for handler in handlers {
        let descriptor = guard("describing a step type", || handler.descriptor())?;
        let id = descriptor.id.clone();
        if loaded.iter().any(|step| step.descriptor.id == id) {
            return Err(invalid(format!(
                "module `{module_id}` returns step type `{id}` twice"
            )));
        }
        let Some(position) = declared.iter().position(|listed| **listed == id) else {
            return Err(invalid(format!(
                "module `{module_id}` returns step type `{id}`, which its manifest doesn't list"
            )));
        };
        declared.remove(position);
        descriptor
            .validate()
            .map_err(|err| invalid(format!("module `{module_id}`: {err}")))?;
        let schema = guard("describing a step type's form", || {
            handler.settings_schema(ctx)
        })
        .and_then(|schema| schema)?;
        schema.validate().map_err(|err| {
            invalid(format!(
                "module `{module_id}`: the form of step type `{id}` is malformed: {err}"
            ))
        })?;
        descriptor
            .check_schema(&schema)
            .map_err(|err| invalid(format!("module `{module_id}`: {err}")))?;
        loaded.push(LoadedStepType {
            module_id: module_id.clone(),
            module_name: module_name.to_owned(),
            uses: step_type_uses(module_id, &id),
            handler,
            descriptor,
            schema,
            ctx: ctx.clone(),
            activity: Arc::clone(activity),
        });
    }
    if let Some(missing) = declared.first() {
        return Err(invalid(format!(
            "module `{module_id}` lists step type `{missing}` but doesn't return it"
        )));
    }
    Ok(loaded)
}
