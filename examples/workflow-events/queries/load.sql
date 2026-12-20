-- Split JSON Lines without treating a literal \n in a captured string as
-- a record boundary. json_quote escapes each backslash as a pair. Encode
-- those pairs separately before splitting on the remaining escaped LFs.
CREATE TABLE batches(doc TEXT NOT NULL CHECK (
    json_valid(doc) AND json_type(doc) = 'object'
    AND coalesce(json_type(doc, '$.resourceLogs'), 'array') = 'array'
    AND coalesce(json_type(doc, '$.resourceSpans'), 'array') = 'array'
    AND coalesce(json_type(doc, '$.resourceMetrics'), 'array') = 'array'
    AND coalesce(json_type(doc, '$.resourceLogs'), json_type(doc, '$.resourceSpans'),
                 json_type(doc, '$.resourceMetrics')) IS NOT NULL
));
INSERT INTO batches
SELECT line.value
FROM files, json_each('[' || replace(replace(json_quote(body), '\\', '\u005c'), '\n', '","') || ']') line
WHERE trim(line.value, ' ' || char(9) || char(13)) <> ''
ORDER BY files.rowid, line.key;
DROP TABLE files;

-- json_each also walks objects. Check the array type at each accepted
-- level, before expanding it, including when the collection is empty.
-- Missing paths leave json_type NULL and contribute no rows. A non-object
-- array element instead fails NOT NULL, even when it is itself JSON text.
CREATE TABLE resources(
    id INTEGER PRIMARY KEY, signal, scopes, items, resource NOT NULL, accepted,
    CHECK(json_type(resource, '$.resource.attributes') = 'array'),
    CHECK(NOT accepted OR json_type(resource, scopes) = 'array')
);
WITH signals(signal, resources, scopes, items) AS (VALUES
    ('log', '$.resourceLogs', '$.scopeLogs', '$.logRecords'),
    ('span', '$.resourceSpans', '$.scopeSpans', '$.spans'),
    ('metric', '$.resourceMetrics', '$.scopeMetrics', '$.metrics')
)
INSERT INTO resources(signal, scopes, items, resource, accepted)
SELECT signal, scopes, items,
       CASE WHEN r.type = 'object' AND NOT EXISTS (
           SELECT 1 FROM json_each(r.value, '$.resource.attributes') WHERE type <> 'object'
       ) THEN r.value END,
       (SELECT json_extract(field.value, '$.value.stringValue')
        FROM json_each(r.value, '$.resource.attributes') field
        WHERE json_extract(field.value, '$.key') = 'service.name'
        ORDER BY field.key DESC LIMIT 1) = 'Bruk'
FROM batches b CROSS JOIN signals CROSS JOIN json_each(b.doc, resources) r
ORDER BY b.rowid, r.key;
DROP TABLE batches;

CREATE TABLE accepted_scopes(
    id INTEGER PRIMARY KEY, signal, items, body NOT NULL,
    CHECK(json_type(body, '$.scope.attributes') = 'array'),
    CHECK(json_type(body, items) = 'array')
);
INSERT INTO accepted_scopes(signal, items, body)
SELECT signal, items,
       CASE WHEN g.type = 'object' AND NOT EXISTS (
           SELECT 1 FROM json_each(g.value, '$.scope.attributes') WHERE type <> 'object'
       ) THEN g.value END
FROM resources r CROSS JOIN json_each(r.resource, scopes) g
WHERE accepted AND (g.type <> 'object' OR (
    json_extract(g.value, '$.scope.name') = 'dev.bruk'
    AND json_extract(g.value, '$.scope.version') = '1'
))
ORDER BY r.id, g.key;
DROP TABLE resources;

-- Preserve file, line and array order for first-delivery semantics.
CREATE TABLE records(
    id INTEGER PRIMARY KEY, signal, item NOT NULL, metric,
    CHECK(json_type(item, '$.attributes') = 'array'),
    CHECK(signal <> 'metric' OR json_type(item, '$.sum.dataPoints') = 'array'),
    CHECK(signal <> 'metric' OR json_type(item, '$.sum.aggregationTemporality') = 'integer'),
    CHECK(signal <> 'delta' OR json_type(item, '$.asDouble') IN ('integer', 'real'))
);
INSERT INTO records(signal, item)
SELECT signal, CASE WHEN entry.type = 'object' AND NOT EXISTS (
    SELECT 1 FROM json_each(entry.value, '$.attributes') WHERE type <> 'object'
) THEN entry.value END
FROM accepted_scopes g CROSS JOIN json_each(g.body, items) entry
ORDER BY g.id, entry.key;
DROP TABLE accepted_scopes;

-- Delta windows have no stable replay key. Keep every matching point.
INSERT INTO records(signal, item, metric)
SELECT 'delta', CASE WHEN p.type = 'object' AND NOT EXISTS (
    SELECT 1 FROM json_each(p.value, '$.attributes') WHERE type <> 'object'
) THEN p.value END, json_extract(item, '$.name')
FROM records r, json_each(r.item, '$.sum.dataPoints') p
WHERE signal = 'metric'
  AND json_extract(item, '$.name') IN ('bruk.usage.cost', 'bruk.operation.completed')
  AND json_extract(item, '$.sum.aggregationTemporality') = 1
ORDER BY r.id, p.key;
DELETE FROM records WHERE signal = 'metric';

-- Only these fields can reach the views. Never import bodies, nested
-- attributes, span events or provider payloads as report columns.
CREATE TABLE wanted(signal, wire, name, PRIMARY KEY(signal, wire)) WITHOUT ROWID;
INSERT INTO wanted VALUES
    ('log', 'bruk.schema_version', 'schema_version'),
    ('log', 'bruk.run_id', 'run_id'),
    ('log', 'bruk.step_execution_id', 'execution'),
    ('log', 'bruk.step_attempt', 'visit'),
    ('log', 'bruk.outcome', 'outcome'),
    ('log', 'gen_ai.response.model', 'model'),
    ('log', 'bruk.event_id', 'event_id'),
    ('log', 'bruk.provenance', 'provenance'),
    ('log', 'bruk.workflow_id', 'workflow_id'),
    ('log', 'bruk.step_id', 'step_id'),
    ('log', 'bruk.agent_sha256', 'agent_sha256'),
    ('log', 'bruk.duration_ns', 'duration_ns'),
    ('log', 'bruk.environment', 'environment'),
    ('log', 'bruk.workflow.plan', 'plan'),
    ('log', 'bruk.workflow.version', 'version'),
    ('log', 'bruk.workflow.revision', 'revision'),
    ('log', 'bruk.workflow.review', 'review'),
    ('log', 'bruk.workflow.reviewer', 'reviewer'),
    ('log', 'bruk.workflow.findings', 'findings'),
    ('log', 'bruk.workflow.finding', 'finding'),
    ('log', 'bruk.workflow.verdict', 'verdict'),
    ('log', 'bruk.workflow.disposition', 'disposition'),
    ('log', 'bruk.workflow.baseline', 'baseline'),
    ('log', 'bruk.workflow.comparison', 'comparison'),
    ('log', 'bruk.workflow.work_unit', 'work_unit'),
    ('log', 'bruk.workflow.phase', 'phase'),
    ('log', 'bruk.workflow.reason', 'reason'),
    ('log', 'bruk.workflow.rework', 'rework'),
    ('log', 'bruk.workflow.criterion', 'criterion'),
    ('log', 'bruk.workflow.assessment', 'assessment'),
    ('log', 'bruk.metadata.workflow.id', 'launch_workflow'),
    ('log', 'bruk.metadata.workflow.source_sha256', 'source_sha256'),
    ('log', 'bruk.metadata.frozen_execution_sha256', 'frozen_sha256'),
    ('log', 'bruk.metadata.partial', 'partial'),
    ('log', 'bruk.metadata.bruk_version', 'bruk_version'),
    ('log', 'bruk.metadata.system.cpu_model', 'cpu_model'),
    ('log', 'bruk.metadata.system.physical_cores', 'physical_cores'),
    ('log', 'bruk.metadata.system.logical_cores', 'logical_cores'),
    ('log', 'bruk.metadata.system.os_name', 'os_name'),
    ('log', 'bruk.metadata.system.os_build', 'os_build'),
    ('log', 'bruk.metadata.conditions.installed_bytes', 'installed_bytes'),
    ('log', 'bruk.metadata.conditions.available_bytes', 'launch_bytes'),
    ('log', 'bruk.conditions.available_bytes', 'finish_bytes'),
    ('span', 'bruk.run_id', 'run_id'),
    ('span', 'bruk.step_execution_id', 'execution'),
    ('span', 'bruk.step_attempt', 'visit'),
    ('span', 'bruk.outcome', 'outcome'),
    ('span', 'gen_ai.response.model', 'model'),
    ('span', 'bruk.source', 'source'),
    ('span', 'bruk.incomplete', 'incomplete'),
    ('span', 'bruk.active_ns', 'active_ns'),
    ('span', 'bruk.usage.scope', 'usage_scope'),
    ('span', 'bruk.usage.cost_micros', 'micros'),
    ('span', 'bruk.usage.cost_is_estimate', 'estimated'),
    ('delta', 'bruk.operation', 'operation'),
    ('delta', 'bruk.outcome', 'outcome'),
    ('delta', 'bruk.kind', 'kind');

-- OTLP int64s arrive as decimal strings or JSON integers. Check the exact
-- round trip before conversion so SQLite cannot silently clamp or round.
-- json_extract returns 0 and 1 for JSON booleans, so retain the wire type.
CREATE TABLE fields(
    record, name, encoding, number, scalar, PRIMARY KEY(record, name),
    CONSTRAINT decimal_int64 CHECK(number IS NULL OR
        (encoding IN ('text', 'integer') AND typeof(number) IN ('text', 'integer')
         AND CAST(CAST(number AS INTEGER) AS TEXT) = CAST(number AS TEXT)))
) WITHOUT ROWID;
INSERT OR REPLACE INTO fields
SELECT r.id, w.name, json_type(f.value, '$.value.intValue'), json_extract(f.value, '$.value.intValue'),
       CASE WHEN w.name IN ('schema_version', 'micros', 'duration_ns', 'active_ns') THEN NULL
            WHEN json_type(f.value, '$.value.boolValue') IN ('true','false')
            THEN json_extract(f.value, '$.value.boolValue')
            WHEN json_type(f.value, '$.value.stringValue') = 'text'
            THEN json_extract(f.value, '$.value.stringValue') END
FROM records r CROSS JOIN json_each(r.item, '$.attributes') f
JOIN wanted w ON w.signal = r.signal AND w.wire = json_extract(f.value, '$.key')
ORDER BY r.id, f.key;

WITH times(signal, name, path) AS (VALUES
    ('log', 'ns', '$.timeUnixNano'),
    ('span', 'start_ns', '$.startTimeUnixNano'),
    ('span', 'end_ns', '$.endTimeUnixNano')
)
INSERT INTO fields(record, name, encoding, number)
SELECT id, name, json_type(item, path), json_extract(item, path)
FROM records JOIN times USING (signal);

CREATE VIEW projected AS
SELECT r.id, r.signal, r.item, r.metric,
       json_group_object(f.name, coalesce(CAST(f.number AS INTEGER), f.scalar)) AS a
FROM records r JOIN fields f ON f.record = r.id GROUP BY r.id;

CREATE TABLE log_rows AS
SELECT json_extract(item, '$.eventName') AS name, json_extract(a, '$.ns') AS ns,
       json_extract(a, '$.schema_version') AS schema_version,
       json_extract(a, '$.run_id') AS run_id,
       json_extract(a, '$.execution') AS execution,
       json_extract(a, '$.visit') AS visit,
       json_extract(a, '$.outcome') AS outcome,
       json_extract(a, '$.model') AS model,
       json_extract(a, '$.event_id') AS event_id,
       json_extract(a, '$.provenance') AS provenance,
       json_extract(a, '$.workflow_id') AS workflow_id,
       json_extract(a, '$.step_id') AS step_id,
       json_extract(a, '$.agent_sha256') AS agent_sha256,
       json_extract(a, '$.duration_ns') AS duration_ns,
       json_extract(a, '$.environment') AS environment,
       json_extract(a, '$.plan') AS plan,
       json_extract(a, '$.version') AS version,
       json_extract(a, '$.revision') AS revision,
       json_extract(a, '$.review') AS review,
       json_extract(a, '$.reviewer') AS reviewer,
       json_extract(a, '$.findings') AS findings,
       json_extract(a, '$.finding') AS finding,
       json_extract(a, '$.verdict') AS verdict,
       json_extract(a, '$.disposition') AS disposition,
       json_extract(a, '$.baseline') AS baseline,
       json_extract(a, '$.comparison') AS comparison,
       json_extract(a, '$.work_unit') AS work_unit,
       json_extract(a, '$.phase') AS phase,
       json_extract(a, '$.reason') AS reason,
       json_extract(a, '$.rework') AS rework,
       json_extract(a, '$.criterion') AS criterion,
       json_extract(a, '$.assessment') AS assessment,
       json_extract(a, '$.launch_workflow') AS launch_workflow,
       json_extract(a, '$.source_sha256') AS source_sha256,
       json_extract(a, '$.frozen_sha256') AS frozen_sha256,
       json_extract(a, '$.partial') AS partial,
       json_extract(a, '$.bruk_version') AS bruk_version,
       json_extract(a, '$.cpu_model') AS cpu_model,
       json_extract(a, '$.physical_cores') AS physical_cores,
       json_extract(a, '$.logical_cores') AS logical_cores,
       json_extract(a, '$.os_name') AS os_name,
       json_extract(a, '$.os_build') AS os_build,
       json_extract(a, '$.installed_bytes') AS installed_bytes,
       json_extract(a, '$.launch_bytes') AS launch_bytes,
       json_extract(a, '$.finish_bytes') AS finish_bytes
FROM projected
WHERE signal = 'log' AND schema_version = 1 AND ns IS NOT NULL
  AND json_type(item, '$.eventName') = 'text' AND name <> ''
  AND run_id <> '' AND event_id <> ''
ORDER BY id;

CREATE TABLE span_rows AS
SELECT json_extract(item, '$.traceId') AS trace_id, json_extract(item, '$.spanId') AS span_id,
       json_extract(item, '$.name') AS operation,
       json_extract(a, '$.start_ns') AS start_ns, json_extract(a, '$.end_ns') AS end_ns,
       json_extract(a, '$.run_id') AS run_id,
       json_extract(a, '$.execution') AS execution,
       json_extract(a, '$.visit') AS visit,
       json_extract(a, '$.outcome') AS outcome,
       json_extract(a, '$.model') AS model,
       json_extract(a, '$.source') AS source,
       json_extract(a, '$.incomplete') AS incomplete,
       json_extract(a, '$.active_ns') AS active_ns,
       json_extract(a, '$.usage_scope') AS usage_scope,
       json_extract(a, '$.micros') AS micros,
       json_extract(a, '$.estimated') AS estimated
FROM projected
WHERE signal = 'span' AND run_id <> ''
  AND json_type(item, '$.traceId') = 'text' AND trace_id <> ''
  AND json_type(item, '$.spanId') = 'text' AND span_id <> ''
  AND json_type(item, '$.name') = 'text'
ORDER BY id;

-- An out-of-range JSON number or a sum of finite deltas can become
-- infinity. Reject both before the CLI can emit a non-JSON total.
CREATE TABLE deltas(metric, operation, kind, outcome,
    value NOT NULL CHECK(value BETWEEN -1.7976931348623157e308 AND 1.7976931348623157e308)
);
INSERT INTO deltas
SELECT metric, json_extract(a, '$.operation') AS operation, json_extract(a, '$.kind') AS kind,
       json_extract(a, '$.outcome') AS outcome, json_extract(item, '$.asDouble') AS value
FROM projected
WHERE signal = 'delta' AND operation <> '' AND outcome <> ''
  AND json_type(item, '$.asDouble') IS NOT NULL
ORDER BY id;
CREATE TABLE totals(
    total NOT NULL CHECK(total BETWEEN -1.7976931348623157e308 AND 1.7976931348623157e308)
);
INSERT INTO totals SELECT sum(value) FROM deltas GROUP BY metric, operation, kind, outcome;
DROP TABLE totals;
DROP VIEW projected;
DROP TABLE fields;
DROP TABLE wanted;
DROP TABLE records;

CREATE TABLE logs AS SELECT * FROM log_rows WHERE rowid IN (
    SELECT min(rowid) FROM log_rows GROUP BY run_id, event_id
);
CREATE TABLE spans AS SELECT * FROM span_rows WHERE rowid IN (
    SELECT min(rowid) FROM span_rows GROUP BY trace_id, span_id
);
CREATE TABLE duplicates AS SELECT json_object(
    'logs', (SELECT count(*) FROM log_rows) - (SELECT count(*) FROM logs),
    'spans', (SELECT count(*) FROM span_rows) - (SELECT count(*) FROM spans)
) AS counts;
DROP TABLE log_rows;
DROP TABLE span_rows;
