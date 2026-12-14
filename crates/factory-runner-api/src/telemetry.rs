//! Only workers and committed operator decisions emit records. Loading a
//! journal, folding history or showing a saved run must remain side-effect free.
use factory_modules::telemetry::{Operation, Outcome, Span, SpanContext, Telemetry};
use factory_workflow_runtime::{checkpoint::RunTrace, journal::Journal};

/// The durable run ID already distinguishes a rerun from a retry. Derive the
/// same local identity even if a receiver has never acknowledged a single span.
pub fn root(t: &Telemetry, run_id: &str, state: &RunTrace, source: &str) -> Span {
    let id = t.opaque("run", run_id);
    let mut span = t.resume(
        SpanContext {
            trace_id: id.clone(),
            span_id: t.opaque("workflow.root", run_id)[..16].into(),
        },
        Operation::Run,
        state.start_ns,
    );
    span.restrict_routes(state.routes.clone());
    span.fields().run_id = Some(id);
    span.fields().workflow_id = Some(state.workflow_id.clone());
    span.fields().workflow_version = Some(t.opaque("workflow.version", source));
    span
}

fn saved(t: &Telemetry, journal: &Journal) -> Option<Span> {
    let host = journal.checkpoint().host();
    let mut span = root(
        t,
        journal.run_id(),
        host.trace.as_ref()?,
        &journal.checkpoint().frozen().workflow.source,
    );
    span.fields().active_ns = Some(host.elapsed_ms.saturating_mul(1_000_000));
    Some(span)
}

pub fn recovery(t: &Telemetry, journal: &Journal) -> Option<Span> {
    let root = saved(t, journal)?;
    let check = root.child(Operation::Recovery);
    root.suspend();
    Some(check)
}

/// Call only after winning the journal's revision check on a saved stop.
pub fn stopped(t: &Telemetry, journal: &Journal) {
    if let Some(root) = saved(t, journal) {
        root.finish(Outcome::Cancelled);
    }
}
