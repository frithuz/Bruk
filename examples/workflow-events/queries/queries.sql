-- Input tables and wire keys are in load.sql. Logs and spans are already
-- unique on (run_id, event_id) and (trace_id, span_id), respectively.
CREATE VIEW delivery AS
SELECT * FROM logs WHERE name LIKE 'delivery.%' AND workflow_id = 'delivery.two_slices';

-- 1. A role can complete a review with no findings or report the same
-- finding in several reviews. Keep those denominators independent.
CREATE VIEW reviewers AS
WITH reports AS (
    SELECT DISTINCT reviewer, run_id, review, finding FROM delivery
    WHERE name = 'delivery.finding_reported' AND finding IS NOT NULL
), reviews AS (
    SELECT c.reviewer, c.run_id, c.review,
           max(c.findings) IS NOT count(DISTINCT f.finding) AS gap
    FROM delivery c LEFT JOIN reports f USING (reviewer, run_id, review)
    WHERE c.name = 'delivery.review_completed' AND c.review IS NOT NULL
    GROUP BY c.reviewer, c.run_id, c.review
), findings AS (
    SELECT DISTINCT reviewer, run_id, finding FROM reports
), decisions AS (
    SELECT run_id, finding, disposition,
           CASE WHEN provenance <> 'agent_claim' THEN verdict END AS validation,
           row_number() OVER (
        PARTITION BY run_id, finding ORDER BY ns DESC, event_id DESC
    ) AS position FROM delivery WHERE name = 'delivery.finding_disposition'
), roles AS (
    SELECT reviewer FROM reviews UNION SELECT reviewer FROM reports
)
SELECT r.reviewer,
       (SELECT count(*) FROM reviews WHERE reviewer = r.reviewer) AS reviews,
       (SELECT count(*) FROM reviews WHERE reviewer = r.reviewer AND gap) AS reviews_with_gaps,
       count(f.finding) AS findings,
       count(*) FILTER (WHERE validation = 'valid') AS valid,
       count(*) FILTER (WHERE validation = 'invalid') AS invalid,
       count(f.finding) FILTER (WHERE coalesce(validation, 'unknown') = 'unknown') AS unknown_verdict,
       count(*) FILTER (WHERE disposition = 'fixed') AS fixed,
       count(*) FILTER (WHERE disposition = 'dismissed') AS dismissed,
       count(*) FILTER (WHERE disposition = 'unresolved') AS unresolved,
       count(f.finding) FILTER (WHERE disposition IS NULL) AS missing_disposition
FROM roles r LEFT JOIN findings f USING (reviewer)
LEFT JOIN decisions d ON d.run_id = f.run_id AND d.finding = f.finding AND d.position = 1
WHERE r.reviewer IS NOT NULL GROUP BY r.reviewer;

-- 2. Follow each baseline independently across reopens, then count slices.
CREATE VIEW red_tests AS
WITH baselines AS (
    SELECT run_id, work_unit, baseline, min(ns) AS started FROM delivery
    WHERE name = 'delivery.red_baseline' AND work_unit IS NOT NULL
    GROUP BY run_id, work_unit, baseline
), checks AS (
    SELECT b.run_id, b.work_unit, b.baseline,
           max(c.comparison = 'edited') AS edited,
           count(*) FILTER (WHERE c.comparison IN ('edited', 'unchanged')) AS compared
    FROM baselines b LEFT JOIN delivery c
      ON c.name = 'delivery.green_test_comparison' AND c.provenance <> 'agent_claim'
     AND c.run_id = b.run_id
     AND c.work_unit = b.work_unit AND c.baseline = b.baseline AND c.ns >= b.started
    GROUP BY b.run_id, b.work_unit, b.baseline
), slices AS (
    SELECT run_id, work_unit, max(edited) AS edited, max(compared = 0) AS gap
    FROM checks GROUP BY run_id, work_unit
)
SELECT count(*) AS eligible,
       count(*) FILTER (WHERE edited) AS edited,
       count(*) FILTER (WHERE NOT edited AND NOT gap) AS unchanged,
       count(*) FILTER (WHERE gap) AS missing_comparisons,
       count(*) FILTER (WHERE edited OR NOT gap) AS classified
FROM slices;

-- 3. First approval per plan. Preserve incomplete histories for inspection.
CREATE VIEW approvals AS
SELECT *, row_number() OVER (PARTITION BY run_id, plan ORDER BY ns, event_id) AS position
FROM delivery WHERE name = 'delivery.plan_approved' AND plan IS NOT NULL;

CREATE VIEW plan_samples AS
WITH histories AS (
    SELECT d.*, a.version AS approved, a.ns AS cutoff
    FROM delivery d LEFT JOIN approvals a
      ON a.run_id = d.run_id AND a.plan = d.plan AND a.position = 1
    WHERE d.name IN ('delivery.plan_written', 'delivery.plan_revised',
                     'delivery.plan_retry', 'delivery.plan_approved')
      AND d.plan IS NOT NULL AND (a.ns IS NULL OR d.ns <= a.ns)
), totals AS (
    SELECT run_id, plan, cutoff,
           count(*) FILTER (WHERE name = 'delivery.plan_retry') AS retries,
           count(DISTINCT revision) FILTER (WHERE name = 'delivery.plan_revised') AS revisions,
           count(*) FILTER (WHERE name = 'delivery.plan_written' AND revision = 0) AS originals
    FROM histories GROUP BY run_id, plan, cutoff
), drafts AS (
    SELECT run_id, plan, count(DISTINCT model) AS models, max(model) AS model,
           count(*) FILTER (WHERE model IS NULL) AS unknown_models,
           count(*) FILTER (WHERE revision IS NULL OR version IS NULL
                                OR (name = 'delivery.plan_written' AND revision <> 0)
                                OR (name = 'delivery.plan_revised' AND revision = 0)) AS invalid_drafts,
           count(DISTINCT version) AS versions, max(revision) AS last_revision,
           max(revision) FILTER (WHERE version = approved) AS approved_revision
    FROM histories WHERE name IN ('delivery.plan_written', 'delivery.plan_revised')
    GROUP BY run_id, plan
)
SELECT run_id, plan,
       CASE WHEN models > 1 THEN 'mixed'
            WHEN unknown_models > 0 THEN 'unknown'
            ELSE coalesce(model, 'unknown') END AS planning_model,
       revisions, retries,
       CASE WHEN cutoff IS NULL THEN 'not_approved'
            WHEN originals > 0 AND invalid_drafts = 0 AND versions = revisions + 1
             AND approved_revision = revisions AND last_revision = revisions
            THEN 'complete' ELSE 'missing_history' END AS coverage
FROM totals LEFT JOIN drafts USING (run_id, plan);

CREATE VIEW plans AS
SELECT planning_model, count(*) AS plans,
       count(*) FILTER (WHERE coverage = 'complete') AS samples,
       sum(revisions) FILTER (WHERE coverage = 'complete') AS revisions,
       avg(revisions) FILTER (WHERE coverage = 'complete') AS mean_revisions,
       sum(retries) AS retries,
       count(*) FILTER (WHERE coverage = 'missing_history') AS missing_history,
       count(*) FILTER (WHERE coverage = 'not_approved') AS not_approved
FROM plan_samples GROUP BY planning_model;

-- 4. Collapse the many-to-many links BEFORE joining observations. A shared
-- attempt has its own bucket. Never copy its price onto every linked slice.
CREATE VIEW costs AS
WITH owners AS (
    SELECT run_id, execution, count(DISTINCT work_unit) AS units,
           min(work_unit) AS unit
    FROM delivery WHERE execution IS NOT NULL AND work_unit IS NOT NULL
    GROUP BY run_id, execution
), accounting AS (
    SELECT * FROM spans
    WHERE run_id IN (SELECT run_id FROM delivery)
      AND coalesce(source, '') NOT IN ('native', 'transcript')
      AND coalesce(usage_scope, '') <> 'session_total'
      AND (operation = 'agent.turn'
        OR (operation = 'agent.usage' AND usage_scope = 'after_turn')
        OR (operation = 'model.request' AND source = 'module'))
), attempts AS (
    SELECT run_id, execution FROM owners UNION SELECT run_id, execution FROM accounting
), assigned AS (
    SELECT t.run_id, t.execution,
           CASE WHEN o.units = 1 THEN 'slice' WHEN o.units > 1 THEN 'shared'
                ELSE 'unlinked' END AS bucket,
           CASE WHEN o.units = 1 THEN o.unit END AS work_unit,
           a.span_id, a.micros, a.estimated, a.incomplete
    FROM attempts t LEFT JOIN owners o USING (run_id, execution)
    LEFT JOIN accounting a ON a.run_id = t.run_id AND a.execution IS t.execution
    UNION ALL
    -- A visible unit may have no attempt ID, or only shared attempts.
    SELECT DISTINCT d.run_id, NULL, 'slice', d.work_unit, NULL, NULL, NULL, NULL
    FROM delivery d WHERE d.work_unit IS NOT NULL
)
SELECT run_id, bucket, work_unit, count(DISTINCT execution) AS attempts,
       count(DISTINCT execution) FILTER (WHERE span_id IS NULL) AS attempts_without_usage,
       count(span_id) AS observations,
       CASE WHEN run_id NOT IN (SELECT run_id FROM spans) THEN 'no_traces'
            WHEN count(span_id) = 0 THEN 'no_accounting'
            WHEN count(span_id) FILTER (WHERE incomplete OR micros IS NULL OR estimated IS NULL) > 0
            THEN 'partial' ELSE 'observed' END AS coverage,
       count(span_id) FILTER (WHERE micros IS NULL OR estimated IS NULL) AS unreported,
       count(span_id) FILTER (WHERE incomplete) AS incomplete,
       sum(micros) FILTER (WHERE estimated = 0) AS reported_micros,
       sum(micros) FILTER (WHERE estimated = 1) AS estimated_micros
FROM assigned GROUP BY run_id, bucket, work_unit;

-- 5. Key a reopen, then attach one or more criterion links to it. No join
-- on the slice alone: a later retry may belong to the very same slice.
CREATE VIEW reopens AS
SELECT DISTINCT run_id, work_unit, rework FROM delivery
WHERE name = 'delivery.slice_transition' AND phase = 'red' AND reason = 'reopen'
  AND work_unit IS NOT NULL AND rework IS NOT NULL;

CREATE VIEW criterion_links AS
SELECT DISTINCT run_id, work_unit, rework, criterion, reason
FROM delivery JOIN reopens USING (run_id, work_unit, rework)
WHERE name = 'delivery.criterion_rework' AND criterion IS NOT NULL AND reason IS NOT NULL;

CREATE VIEW criteria AS
SELECT criterion, reason, count(*) AS reopens FROM criterion_links GROUP BY criterion, reason;

CREATE VIEW rework AS
SELECT (SELECT count(*) FROM reopens) AS reopens,
       (SELECT count(*) FROM reopens LEFT JOIN criterion_links USING (run_id, work_unit, rework)
        WHERE criterion IS NULL) AS reopens_without_criteria,
       count(*) FILTER (WHERE reason = 'reopen' AND phase = 'red' AND
                              (work_unit IS NULL OR rework IS NULL)) AS missing_references,
       count(*) FILTER (WHERE reason = 'retry') AS retries,
       count(*) FILTER (WHERE reason = 'start') AS starts
FROM delivery WHERE name = 'delivery.slice_transition';

-- 6. A comparison is one change. Only an earlier approval for both exact
-- keys makes it eligible. Keep units with no comparison visible as gaps.
CREATE VIEW divergence AS
WITH comparisons AS (
    SELECT d.*, EXISTS (
        SELECT 1 FROM approvals a WHERE a.run_id = d.run_id AND a.plan = d.plan
          AND a.version = d.version AND a.ns <= d.ns
    ) AS approved FROM delivery d WHERE d.name = 'delivery.plan_comparison'
), missing AS (
    SELECT run_id, work_unit FROM delivery
    WHERE name IN ('delivery.red_baseline', 'delivery.slice_transition') AND work_unit IS NOT NULL
    EXCEPT SELECT run_id, work_unit FROM comparisons
)
SELECT count(*) FILTER (WHERE approved AND assessment IN ('matches', 'deviates')) AS assessed,
       count(*) FILTER (WHERE approved AND assessment = 'deviates') AS deviates,
       count(*) FILTER (WHERE approved AND assessment = 'matches') AS matches,
       count(*) FILTER (WHERE approved AND (assessment = 'unassessed' OR assessment IS NULL)) AS unassessed,
       count(*) FILTER (WHERE NOT approved) AS unmatched_approval,
       (SELECT count(*) FROM missing) AS units_without_comparison
FROM comparisons;

-- 7. Reuse operations when grouping by a different machine property.
-- A step and its Log use the same attempt key. A launch can be absent.
CREATE VIEW operations AS
WITH launches AS (
    SELECT * FROM logs WHERE name = 'run.metadata' AND provenance = 'host_observation'
    GROUP BY run_id HAVING count(*) = 1
), events AS (
    SELECT run_id, execution, max(workflow_id) AS workflow_id, max(step_id) AS step_id,
           max(visit) AS visit, max(outcome) AS outcome, max(environment) AS environment,
           max(model) AS model, max(agent_sha256) AS agent_sha256,
           max(finish_bytes) AS finish_bytes, max(duration_ns) AS duration_ns,
           max(CASE WHEN name = 'delivery.plan_retry' OR
                         (name = 'delivery.slice_transition' AND reason = 'retry')
                    THEN 1 ELSE 0 END) AS retry_requested
    FROM logs WHERE execution IS NOT NULL GROUP BY run_id, execution
), steps AS (
    SELECT *, CASE WHEN end_ns >= start_ns AND start_ns > 0
                   THEN end_ns - start_ns END AS elapsed
    FROM spans WHERE operation IN ('workflow.step', 'workflow.composite')
                 AND execution = span_id
), attempts AS (
    SELECT run_id, execution FROM events UNION SELECT run_id, execution FROM steps
), waiting AS (
    SELECT run_id, execution, count(*) AS wait_spans FROM spans
    WHERE operation LIKE 'wait.%' GROUP BY run_id, execution
)
SELECT t.run_id, t.execution, e.workflow_id, e.step_id, m.source_sha256, m.frozen_sha256,
       CASE WHEN e.workflow_id = m.launch_workflow AND e.step_id IS NOT NULL
             AND (length(e.workflow_id) <> 32 OR e.workflow_id GLOB '*[^a-f0-9]*')
             AND (length(e.step_id) <> 32 OR e.step_id GLOB '*[^a-f0-9]*')
             AND m.source_sha256 IS NOT NULL AND m.frozen_sha256 IS NOT NULL
            THEN 1 ELSE 0 END AS comparable,
       m.run_id IS NULL AS missing_metadata, m.partial, m.cpu_model,
       m.physical_cores, m.logical_cores, m.installed_bytes, m.os_name, m.os_build, m.bruk_version,
       CAST(m.launch_bytes / 4294967296 AS INTEGER) * 4 AS launch_gib_floor,
       CAST(e.finish_bytes / 4294967296 AS INTEGER) * 4 AS finish_gib_floor,
       e.environment, e.model, e.agent_sha256, coalesce(e.outcome, s.outcome) AS outcome,
       coalesce(e.visit, s.visit) AS visit, e.retry_requested,
       w.wait_spans, s.active_ns, s.operation,
       CASE WHEN s.elapsed IS NOT NULL THEN 'span'
            WHEN e.duration_ns IS NOT NULL THEN 'log' ELSE 'unknown' END AS timing,
       coalesce(s.elapsed, e.duration_ns) AS elapsed_ns
FROM attempts t LEFT JOIN events e USING (run_id, execution)
LEFT JOIN steps s USING (run_id, execution)
LEFT JOIN launches m USING (run_id)
LEFT JOIN waiting w USING (run_id, execution);

CREATE VIEW durations AS
SELECT workflow_id, step_id, source_sha256, frozen_sha256,
       CASE WHEN NOT comparable THEN run_id END AS unmatched_run,
       CASE WHEN step_id IS NULL THEN execution END AS unidentified_attempt,
       missing_metadata, partial, cpu_model, physical_cores, logical_cores,
       installed_bytes, launch_gib_floor, finish_gib_floor, os_name, os_build, bruk_version,
       environment, model, agent_sha256, outcome, visit > 1 AS repeat_visit, retry_requested,
       operation, timing, count(DISTINCT run_id) AS runs, count(*) AS attempts,
       count(elapsed_ns) AS timed, avg(elapsed_ns) / 1e6 AS mean_ms,
       min(elapsed_ns) / 1e6 AS min_ms, max(elapsed_ns) / 1e6 AS max_ms,
       sum(wait_spans) AS wait_spans, count(active_ns) AS active_samples,
       avg(active_ns) / 1e6 AS mean_active_ms
FROM operations
GROUP BY workflow_id, step_id, source_sha256, frozen_sha256, unmatched_run, unidentified_attempt,
         missing_metadata, partial, cpu_model, physical_cores, logical_cores,
         installed_bytes, launch_gib_floor, finish_gib_floor, os_name, os_build, bruk_version,
         environment, model, agent_sha256, outcome, repeat_visit, retry_requested, operation, timing;

-- Waits may overlap. Machine waits have no attempt ID. Do not charge each
-- parallel lane with the whole wait or subtract it from elapsed time.
CREATE VIEW waits AS
SELECT run_id, execution, operation, count(*) AS waits,
       avg(CASE WHEN end_ns >= start_ns AND start_ns > 0
                THEN end_ns - start_ns END) / 1e6 AS mean_ms
FROM spans WHERE operation LIKE 'wait.%' GROUP BY run_id, execution, operation;

-- Optional receiver-wide deltas. They have no run or work-unit identity.
CREATE VIEW trends AS
SELECT metric, operation, kind, outcome, sum(value) AS total
FROM deltas GROUP BY metric, operation, kind, outcome;
