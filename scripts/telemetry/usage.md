# Reconciling usage

Use closed `agent.turn` records for managed ACP providers. A lead may
ask a helper to act. Count both turns once. A step with 360 lead tokens
and 120 helper tokens shows 480 in Bruk. Its inclusive total contributes
nothing extra to telemetry. For a direct OpenRouter step the module's
`model.request` owns the report, even if validation of its output fails.

For each turn, compare the sum of uncached input, cache reads, cache
writes, output and reasoning with Bruk's usage report. A Codex output
count of 20 including 7 reasoning tokens becomes 13 output and 7
reasoning. With 70 uncached and 30 cached tokens this gives 120.
Context window occupancy, title requests, model rows, native spans and
response details never increment this sum. A cumulative ACP update is
provisional until the final prompt result arrives. The last known
snapshot can survive a failed stream as incomplete usage.

Costs remain integer millionths of a US dollar in Bruk. A cumulative
Claude cost rising from 1,392 to 2,784 contributes 1,392. The exported
USD amount is 0.001392. Subscription estimates retain the estimate
flag. The chat's distinct `after_turn` cost increments appear on
`agent.usage`, separate from model requests. An unknown baseline on
reopen leaves the first cost unknown. Missing cost and zero cost are
distinct. With only a cost report, `tokens_reported=false` means no
token measurement. With no report the turn has no additive usage.

## Comparing destinations

Compare `bruk.usage.tokens` and `bruk.usage.cost` with the corresponding
closed operations from the same export window and capture scope. A
partial report contributes its known values. Missing spans during an
outage or capture disabled for part of a run can produce lower totals.
Use Bruk's local Dashboard for accounting. Destination-side prices
inferred from a model name are external estimates and never feed back
into Bruk. A configured selector and requested model can both differ
from the reported model. Only a provider report can identify the latter.
