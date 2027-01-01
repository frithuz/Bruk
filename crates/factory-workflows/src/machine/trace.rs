//! Observe the edge the interpreter actually selected. A private emission
//! identifies a site in this definition's immutable projection. Strip
//! private events at the adapter even when the system log is disabled.
use super::*;
use crate::{
    events::Observation,
    projection::{Projection, StateKind, Transition},
};

const TARGET: &str = "bruk::workflow";
const EDGE: &str = "bruk.transition";

#[derive(Clone)]
pub(super) struct Trace {
    view: Arc<Projection>,
    observer: Option<Arc<dyn crate::registry::SimulationObserver>>,
    policy: Option<Arc<dyn crate::events::BindingPolicy>>,
    parent: NodePath,
    invocation: Option<String>,
    enclosing_lane: Option<String>,
}

impl Machine {
    pub(crate) fn with_projection(
        mut self,
        view: Arc<Projection>,
        observer: Option<Arc<dyn crate::registry::SimulationObserver>>,
        policy: Option<Arc<dyn crate::events::BindingPolicy>>,
    ) -> Self {
        self.trace = Some(Trace {
            view,
            observer,
            policy,
            parent: NodePath::new(),
            invocation: None,
            enclosing_lane: None,
        });
        self
    }

    /// A child can complete without dispatching a single worker. Carry
    /// its caller's lane into both fresh and restored child machines.
    pub fn under_call(&self, caller: &Run, call: &Work) -> Self {
        let mut machine = self.under(&call.id.path);
        if let Some(trace) = &mut machine.trace
            && let Some(parent) = &caller.trace
            && let Some(mut state) = parent.view.invocations.get(&call.invoke_id).cloned()
        {
            state.pop();
            trace.invocation = Some(call.id.attempt.clone());
            trace.enclosing_lane = parent.lane_id(&state, caller.run_id(), |block| {
                caller.parallel_visit(block)
            });
        }
        machine
    }
}

impl Trace {
    pub(super) fn under(&self, parent: &NodePath) -> Self {
        Self {
            parent: parent.clone(),
            ..self.clone()
        }
    }

    fn lane_id(
        &self,
        state: &NodePath,
        run: &str,
        visit: impl FnOnce(&NodePath) -> Option<u64>,
    ) -> Option<String> {
        let policy = self.policy.as_ref()?;
        let Some(block) = self
            .view
            .states
            .iter()
            .filter(|s| s.kind == StateKind::Parallel && state.is_within(&s.path))
            .max_by_key(|s| s.path.ids().len())
        else {
            return self.enclosing_lane.clone();
        };
        let lane = block.path.child(&state.ids()[block.path.ids().len()]);
        let key =
            serde_json::to_string(&(run, &self.invocation, lane, visit(&block.path)?)).ok()?;
        Some(policy.opaque("workflow.lane", &key))
    }

    fn bind_observation(
        &self,
        event: &Value,
        pending: &[Work],
        run_id: &str,
    ) -> Option<Observation> {
        let policy = self.policy.as_ref()?;
        let index = event["index"].as_u64()?;
        let site = self.view.attachments.get(index as usize)?;
        if !policy.allows(&site.name) {
            return None;
        }
        let work = site
            .invoke
            .as_ref()
            .and_then(|id| pending.iter().find(|job| job.invoke_id == *id))
            .map(|job| job.id.clone());
        Some(Observation {
            parent: self.parent.clone(),
            state: site.state.clone(),
            pointer: site.pointer.clone(),
            work,
            lane_id: self.lane_id(&site.state, run_id, |_| event["visit"].as_u64()),
            name: site.name.clone(),
            kind: site.kind,
            provenance: site.provenance,
            fields: site.bind(&event["fields"], run_id, policy.as_ref()),
        })
    }

    fn qualify(&self, path: &NodePath) -> String {
        let path = self
            .parent
            .ids()
            .iter()
            .chain(path.ids())
            .cloned()
            .collect::<Vec<_>>()
            .join("/");
        if path.is_empty() {
            "/".into()
        } else {
            path.escape_debug().to_string()
        }
    }
}

fn attempt_limit(edge: &Transition) -> Option<u64> {
    let guard = edge.guard.as_ref()?;
    if guard["type"] == "bruk.attempts_left" {
        guard["params"]["limit"].as_u64()
    } else {
        None
    }
}

impl Run {
    pub(super) fn trace_stopped_loops(&self) {
        if let Some(trace) = &self.trace
            && log::log_enabled!(target: TARGET, log::Level::Info)
        {
            for job in &self.pending {
                if let Some((edge, max)) = trace
                    .view
                    .transitions
                    .iter()
                    .filter(|edge| edge.invoke_id.as_deref() == Some(job.invoke_id.as_str()))
                    .find_map(|edge| Some((edge, attempt_limit(edge)?)))
                {
                    log::info!(target: TARGET,
                        "workflow.loop.judged run_id={} loop={} attempt={} max={max} result=stopped",
                        self.run_id.escape_debug(), trace.qualify(&edge.from), job.id.attempt.escape_debug());
                }
            }
        }
    }

    pub(super) fn trace_state(&self, reason: &str) {
        if let Some(trace) = &self.trace
            && log::log_enabled!(target: TARGET, log::Level::Trace)
        {
            let active = self
                .active_states()
                .into_iter()
                .filter_map(|s| trace.view.path(s))
                .map(|p| trace.qualify(p))
                .collect::<Vec<_>>()
                .join(",");
            log::trace!(target: TARGET,
                "workflow.machine.state run_id={} reason={reason} scope={} active=[{active}] status={:?} time_ms={} deadline_ms={:?}",
                self.run_id.escape_debug(), trace.qualify(&NodePath::new()), self.status(), self.now(), self.next_deadline());
        }
    }

    pub(super) fn observations(&mut self, mut emitted: Vec<Value>) -> Vec<Value> {
        let Some(trace) = &self.trace else {
            return emitted;
        };
        emitted.retain(|event| {
            if event["type"] == "bruk.observation" {
                if let Some(observation) = trace.bind_observation(event, &self.pending, &self.run_id) {
                    self.observed.push(observation);
                }
                return false;
            }
            if event["type"] != EDGE {
                return true;
            }
            if let Some(index) = event["edge"].as_u64().map(|i|i as usize)
                && let Some(edge)=trace.view.transitions.get(index) {
                self.taken.push(Taken {
                    frame:trace.parent.clone(),
                    invocation:trace.invocation.clone(),
                    edge:index,
                    attempt:edge.invoke_id.as_ref().and_then(|id|self.pending.iter().find(|w| w.invoke_id==*id)).map(|w|w.id.attempt.clone()),
                    join:None,
                });
            }
            if let Some(observer) = &trace.observer
                && let Some(index) = event["edge"].as_u64()
                && let Some(edge) = trace.view.transitions.get(index as usize)
            {
                observer.transition(&trace.parent, edge);
            }
            if log::log_enabled!(target: TARGET, log::Level::Info)
                && let Some(index) = event["edge"].as_u64()
                && let Some(edge) = trace.view.transitions.get(index as usize)
            {
                let invocation = edge.invoke_id.as_deref().unwrap_or("-");
                let attempt = edge.invoke_id.as_ref()
                    .and_then(|id| self.pending.iter().find(|w| w.invoke_id == *id))
                    .map_or("-", |w| w.id.attempt.as_str());
                let targets = edge.to.iter().map(|p| trace.qualify(p)).collect::<Vec<_>>().join(",");
                let run_id = self.run_id.escape_debug();
                let source = trace.qualify(&edge.from);
                if matches!(edge.trigger.as_str(), "onError" | "onTimeout" | "onRejection") {
                    log::info!(target: TARGET,
                        "workflow.step.handled run_id={run_id} step={source} handler={} target=[{targets}] attempt={attempt}",
                        edge.trigger);
                }
                // A statechart has ordered alternatives, not a separate loop node.
                // Read only the selected edge and the declared attempt limit. Never
                // copy the guard expression, a gate note, or the current context.
                let alternatives = trace.view.transitions.iter().enumerate().filter(|(_, other)| {
                    other.from == edge.from && other.trigger == edge.trigger && other.invoke_id == edge.invoke_id
                });
                if alternatives.clone().any(|(_, other)| other.guard.is_some()) {
                    log::info!(target: TARGET,
                        "workflow.branch.taken run_id={run_id} branch={source} case=[{targets}] edge={index} attempt={attempt}");
                }
                if let Some((at, max)) = alternatives
                    .filter_map(|(at, edge)| Some((at, attempt_limit(edge)?)))
                    .min_by_key(|(at, _)| at.abs_diff(index as usize))
                {
                    let result = match (index as usize).cmp(&at) {
                        std::cmp::Ordering::Less => "passed",
                        std::cmp::Ordering::Equal => "again",
                        std::cmp::Ordering::Greater => "out_of_attempts",
                    };
                    log::info!(target: TARGET,
                        "workflow.loop.judged run_id={run_id} loop={source} attempt={attempt} max={max} result={result} target=[{targets}]");
                }
                log::trace!(target: TARGET,
                    "workflow.machine.transition run_id={} path={} invoke={} attempt={} trigger={} to=[{targets}] edge={} guarded={}",
                    self.run_id.escape_debug(), trace.qualify(&edge.from), invocation.escape_debug(), attempt.escape_debug(),
                    edge.trigger.escape_debug(), edge.pointer.escape_debug(), edge.guard.is_some());
            }
            false
        });
        emitted
    }
}

impl WorkId {
    /// The path ends in the authored invocation ID. Never format a Work,
    /// event or snapshot for the system log, as these also carry payloads.
    pub fn log_fields(&self) -> impl std::fmt::Display + '_ {
        std::fmt::from_fn(move |f| {
            write!(
                f,
                "run_id={} path={} invoke={} attempt={}",
                self.run_id.escape_debug(),
                self.path.to_string().escape_debug(),
                self.path.id().unwrap_or("-").escape_debug(),
                self.attempt.escape_debug()
            )
        })
    }
}
use crate::route::{Frame, JoinResult, LaneResult, Taken};

fn field<'a>(ctx: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(ctx, |value, key| value.get(key))
}

impl Run {
    /// Publish only the selected site, recognized outcomes and counters.
    /// A frame can finish and disappear within a single outer turn.
    pub fn take_route(&mut self) -> Vec<Taken> {
        let mut taken = std::mem::take(&mut self.taken);
        if let Some(trace) = &self.trace {
            for step in &mut taken {
                if let Some((name, _)) = &trace.view.transitions[step.edge].join
                    && let Some(result) = field(&self.context()["context"], name)
                    && let Some(lanes) = result["lanes"].as_array()
                {
                    let members = trace
                        .view
                        .states
                        .iter()
                        .filter(|s| {
                            let mut parent = s.path.clone();
                            parent.pop().is_some()
                                && parent == trace.view.transitions[step.edge].from
                        })
                        .filter_map(|s| s.path.id())
                        .collect::<Vec<_>>();
                    step.join = Some(JoinResult {
                        ok: result["status"] == "ok",
                        lanes: lanes
                            .iter()
                            .filter_map(|lane| {
                                let id = lane["id"].as_str()?;
                                if !members.contains(&id) {
                                    return None;
                                }
                                let status = lane["status"].as_str()?;
                                if !matches!(status, "ok" | "failed" | "stopped") {
                                    return None;
                                }
                                Some(LaneResult {
                                    id: id.into(),
                                    status: status.into(),
                                    kept: result["kept"]
                                        .as_array()
                                        .is_some_and(|ids| ids.iter().any(|s| s == id)),
                                })
                            })
                            .collect(),
                    });
                }
            }
        }
        taken
    }

    pub fn route_frame(&self) -> Option<Frame> {
        let trace = self.trace.as_ref()?;
        let counters = trace
            .view
            .transitions
            .iter()
            .filter_map(|edge| {
                let guard = edge.guard.as_ref()?;
                if guard["type"] != "bruk.attempts_left" {
                    return None;
                }
                let name = guard["params"]["field"].as_str()?;
                Some((
                    name.to_owned(),
                    u32::try_from(field(&self.context()["context"], name)?.as_u64()?).ok()?,
                ))
            })
            .collect();
        Some(Frame {
            path: trace.parent.clone(),
            invocation: trace.invocation.clone(),
            active: self
                .active_states()
                .into_iter()
                .filter_map(|s| trace.view.path(s))
                .cloned()
                .collect(),
            counters,
        })
    }
}
