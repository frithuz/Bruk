//! Observe the edge the interpreter actually selected. A private emission
//! carries only an index into this definition's immutable projection. Strip
//! it at the adapter boundary, even when the system log is disabled.
use super::*;
use crate::projection::Projection;

const TARGET: &str = "bruk::workflow";
const EDGE: &str = "bruk.transition";

#[derive(Clone)]
pub(super) struct Trace {
    view: Arc<Projection>,
    parent: NodePath,
}

impl Machine {
    pub(crate) fn with_projection(mut self, view: Arc<Projection>) -> Self {
        self.trace = Some(Trace {
            view,
            parent: NodePath::new(),
        });
        self
    }
}

impl Trace {
    pub(super) fn under(&self, parent: &NodePath) -> Self {
        Self {
            parent: parent.clone(),
            view: self.view.clone(),
        }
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

impl Run {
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

    pub(super) fn observations(&self, mut emitted: Vec<Value>) -> Vec<Value> {
        let Some(trace) = &self.trace else {
            return emitted;
        };
        emitted.retain(|event| {
            if event["type"] != EDGE {
                return true;
            }
            if log::log_enabled!(target: TARGET, log::Level::Trace)
                && let Some(index) = event["edge"].as_u64()
                && let Some(edge) = trace.view.transitions.get(index as usize)
            {
                let invocation = edge.invoke_id.as_deref().unwrap_or("-");
                let attempt = edge.invoke_id.as_ref()
                    .and_then(|id| self.pending.iter().find(|w| w.invoke_id == *id))
                    .map_or("-", |w| w.id.attempt.as_str());
                let targets = edge.to.iter().map(|p| trace.qualify(p)).collect::<Vec<_>>().join(",");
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
