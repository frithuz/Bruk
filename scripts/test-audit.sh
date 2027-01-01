#!/usr/bin/env bash
# Release check for the synthetic workflows, recovery, export and receiver.
# Set BRUK_AUDIT_OTELCOL to the installed Collector for the upstream check.
set -euo pipefail

bash scripts/nextest.sh --locked -p factory-workflow-runtime -p factory-runner \
    -p factory-storage -p factory-store -p factory-app --test-threads 3 \
    -E 'test(audit) | test(storage::delivery::) | test(steps::revision::) | test(publication_recovery) | test(approval_in_an_isolated_worktree)'
if [[ -n "${BRUK_AUDIT_OTELCOL:-}" ]]; then
    bash scripts/nextest.sh --locked -p factory-storage --lib --run-ignored only upstream_collector_preserves_every_signed_record
fi
