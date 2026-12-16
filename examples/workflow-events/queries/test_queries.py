"""Run with python3 -B test_queries.py."""

from copy import deepcopy
import unittest

from example import Run, attributes, batch, examples
from run import query


def row(rows, **fields):
    match, = [r for r in rows if all(r[k] == v for k, v in fields.items())]
    return match


class Queries(unittest.TestCase):
    def setUp(self):
        self.batches = list(examples())
        self.result = query(self.batches)

    def test_decisions(self):
        self.assertEqual(self.result["duplicates"], {"logs": 2, "spans": 1})
        self.assertEqual(self.result["reviewers"], [
            dict(reviewer="correctness", reviews=2, reviews_with_gaps=0, findings=1, valid=1, invalid=0,
                 unknown_verdict=0, fixed=1, dismissed=0, unresolved=0, missing_disposition=0),
            dict(reviewer="style", reviews=2, reviews_with_gaps=0, findings=3, valid=0, invalid=1,
                 unknown_verdict=2, fixed=0, dismissed=1, unresolved=1, missing_disposition=1),
        ])
        self.assertEqual(self.result["red_tests"], [
            dict(eligible=5, edited=1, unchanged=2, missing_comparisons=2, classified=3)])
        self.assertEqual(self.result["rework"], [
            dict(reopens=1, reopens_without_criteria=0, missing_references=0, retries=1, starts=2)])
        self.assertEqual(self.result["criteria"], [
            dict(criterion="correctness", reason="omission", reopens=1),
            dict(criterion="coverage", reason="omission", reopens=1)])
        self.assertEqual(self.result["divergence"], [
            dict(assessed=2, deviates=1, matches=1, unassessed=1,
                 unmatched_approval=1, units_without_comparison=1)])

    def test_do_not_promote_claims_or_match_on_slice_alone(self):
        run = Run("d")
        run.step("review.correctness")
        for review in (1, 2):
            run.event("finding_reported", reviewer="correctness", review=review, finding=1, work_unit=1)
        run.event("finding_disposition", finding=1, verdict="valid", disposition="fixed")
        run.step("tests.baseline")
        run.event("red_baseline", work_unit=1, baseline=1)
        run.event("green_test_comparison", work_unit=1, baseline=2, comparison="edited")
        run.step("implementation.solve")
        run.event("green_test_comparison", work_unit=1, baseline=1, comparison="edited")
        run.event("slice_transition", work_unit=1, phase="red", reason="retry", rework=1)
        run.event("criterion_rework", work_unit=1, rework=1, criterion="coverage", reason="defect")
        result = query([batch("Logs", "logRecords", run.logs)])
        r, = result["reviewers"]
        self.assertEqual((r["findings"], r["valid"], r["unknown_verdict"]), (1, 0, 1))
        self.assertEqual(result["criteria"], [])
        self.assertEqual(result["red_tests"][0]["classified"], 0)

    def test_missing_finding_and_criterion_and_out_of_order_disposition(self):
        run = Run("d")
        run.step("review.style")
        run.event("review_completed", reviewer="style", review=1, findings=2)
        run.event("finding_reported", reviewer="style", review=1, finding=1, work_unit=1)
        run.step("planning.decide")
        run.event("finding_disposition", finding=1, verdict="unknown", disposition="unresolved")
        run.step("planning.decide")
        run.event("finding_disposition", finding=1, verdict="valid", disposition="fixed")
        run.step("tests.compare")
        run.event("slice_transition", work_unit=1, phase="red", reason="reopen", rework=1)
        run.event("slice_transition", work_unit=2, phase="red", reason="reopen")
        result = query([batch("Logs", "logRecords", run.logs[::-1])])
        r, = result["reviewers"]
        self.assertEqual((r["reviews_with_gaps"], r["findings"], r["valid"], r["fixed"]), (1, 1, 1, 1))
        self.assertEqual(result["rework"], [
            dict(reopens=1, reopens_without_criteria=1, missing_references=1, retries=0, starts=0)])

    def test_plans_before_approval(self):
        self.assertEqual({p["planning_model"]: (p["samples"], p["mean_revisions"], p["retries"])
                          for p in self.result["plans"]},
                         {"gpt-5.5": (1, 1, 1), "mixed": (1, 1, 0), "unknown": (1, 0, 0)})
        run = Run("d")
        run.step("planning.write", model="gpt-5.5")
        run.event("plan_written", plan=1, version=1, revision=0)
        run.event("plan_written", plan=2, version=1, revision=0)
        run.step("planning.decide")
        run.event("plan_approved", plan=1, version=2)
        run.step("planning.write", model="claude-opus-4-6")
        run.event("plan_revised", plan=1, version=2, revision=1, reason="scope")
        plans, = query([batch("Logs", "logRecords", run.logs[::-1])])["plans"]
        self.assertEqual(plans, dict(planning_model="gpt-5.5", plans=2, samples=0, revisions=None,
                                     mean_revisions=None, retries=0, missing_history=1, not_approved=1))

    def test_repeated_zero_cannot_fill_gap_in_revision_history(self):
        run = Run("d")
        run.step("planning.write", model="gpt-5.5")
        run.event("plan_written", plan=1, version=1, revision=0)
        for version, revision in ((2, 0), (3, 2)):
            run.step("planning.write", model="gpt-5.5")
            run.event("plan_revised", plan=1, version=version, revision=revision, reason="scope")
        run.step("planning.decide")
        run.event("plan_approved", plan=1, version=3)
        plans, = query([batch("Logs", "logRecords", run.logs)])["plans"]
        self.assertEqual((plans["missing_history"], plans["mean_revisions"]), (1, None))

    def test_late_accounting(self):
        costs = self.result["costs"]
        self.assertEqual(row(costs, reported_micros=200)["estimated_micros"], 400)
        second = row(costs, reported_micros=800)
        self.assertEqual((second["observations"], second["unreported"]), (3, 1))
        self.assertEqual(second["coverage"], "partial")
        self.assertEqual({r["coverage"] for r in costs if r["run_id"] == "b" * 32}, {"no_accounting"})
        before = row(query(self.batches[:3])["costs"], work_unit=second["work_unit"])
        self.assertEqual(before["reported_micros"], 300)
        self.assertEqual(row(costs, bucket="shared")["reported_micros"], 50)
        self.assertEqual(row(costs, bucket="unlinked")["reported_micros"], 2200)
        self.assertEqual(sum(r["observations"] for r in costs), 8)
        self.assertEqual(self.result["trends"][0]["total"], 7)
        self.assertEqual(query(reversed(self.batches)), self.result)

    def test_zero_is_a_price_and_separate_spans_can_share_a_step(self):
        run = Run("d")
        run.step("implementation.solve")
        run.event("slice_transition", work_unit=1, phase="green", reason="advance")
        run.charge(0)
        run.charge(12, estimated=True)
        run.span("agent.usage", 1, {"bruk.source": "module", "bruk.usage.scope": "after_turn",
                                   "bruk.usage.cost_micros": 3, "bruk.usage.cost_is_estimate": True})
        for op, source, scope in [("agent.usage", "transcript", "after_turn"),
                                  ("agent.turn", "module", "session_total"),
                                  ("model.request", "native", "turn")]:
            run.span(op, 1, {"bruk.source": source, "bruk.usage.scope": scope,
                             "bruk.usage.cost_micros": 999, "bruk.usage.cost_is_estimate": False})
        costs, = query([batch("Logs", "logRecords", run.logs), batch("Spans", "spans", run.spans)])["costs"]
        self.assertEqual((costs["observations"], costs["reported_micros"], costs["estimated_micros"]),
                         (3, 0, 15))

    def test_duration_cohorts_and_restart(self):
        periods = [r for r in self.result["durations"] if r["step_id"] == "tests.baseline"]
        self.assertEqual(sum(r["timed"] for r in periods), 6)
        self.assertEqual({(r["cpu_model"], r["physical_cores"], r["launch_gib_floor"],
                           r["finish_gib_floor"], r["timed"], r["mean_ms"]) for r in periods},
                         {("Apple M4", 10, 8, 4, 1, 100), ("Apple M4", 10, 8, 4, 2, 115),
                          ("Apple M2", 8, 0, 0, 1, 170), ("Apple M2", 8, 0, 0, 2, 200)})
        self.assertTrue(all(r["unmatched_run"] is None and r["timing"] == "span" for r in periods))
        self.assertEqual(self.result["waits"][0]["mean_ms"], 40)
        unknown = row(self.result["durations"], timing="unknown")
        self.assertEqual((unknown["missing_metadata"], unknown["timed"], unknown["mean_ms"]), (1, 0, None))

    def test_partial_machine_and_opaque_ids(self):
        run = Run("d")
        run.launch(None, None, 8, 3, "24G90")
        run.step("tests.check", ms=250)
        run.step_fields["bruk.step_id"] = "f" * 32
        run.step_fields["bruk.duration_ns"] = 240000000
        run.event("slice_transition", work_unit=1, phase="done", reason="advance")
        logs = batch("Logs", "logRecords", run.logs)
        spans = batch("Spans", "spans", run.spans)
        duration, = query([logs, spans])["durations"]
        self.assertEqual(duration["unmatched_run"], run.id)
        self.assertEqual((duration["cpu_model"], duration["physical_cores"]), (None, None))
        self.assertEqual((duration["missing_metadata"], duration["partial"]), (0, 1))
        self.assertEqual(duration["mean_ms"], 250)
        self.assertEqual(query([logs])["durations"][0]["mean_ms"], 240)

    def test_unidentified_operations_do_not_share_a_mean(self):
        run = Run("d")
        run.launch("Apple M4", 10, 16, 9, "24F74")
        run.step("tests.baseline", ms=50)
        run.step("tests.check", ms=750)
        run.spans[-1]["attributes"] += attributes({"bruk.active_ns": 100000000})
        result = query([batch("Logs", "logRecords", run.logs), batch("Spans", "spans", run.spans)])
        self.assertEqual({(r["mean_ms"], r["active_samples"], r["mean_active_ms"])
                          for r in result["durations"]}, {(50, 0, None), (750, 1, 100)})
        self.assertTrue(all(r["unmatched_run"] == run.id and r["unidentified_attempt"]
                            for r in result["durations"]))

    def test_logs_only_and_unsupported_input(self):
        wrong_scope = deepcopy(self.batches[0])
        wrong_scope["resourceLogs"][0]["scopeLogs"][0]["scope"]["name"] = "other"
        future = batch("Logs", "logRecords", [{"attributes": attributes({
            "bruk.schema_version": 2, "bruk.run_id": "a" * 32, "bruk.event_id": "b" * 32,
        })}])
        missing = {"resourceLogs": [{}]}
        result = query(self.batches[:2] + [wrong_scope, future, missing])
        for name in ("reviewers", "red_tests", "plans", "rework", "criteria", "divergence"):
            self.assertEqual(result[name], self.result[name])
        self.assertEqual(len(result["costs"]), 6)
        self.assertEqual({r["coverage"] for r in result["costs"]}, {"no_traces"})
        self.assertTrue(all(r["observations"] == 0 and r["reported_micros"] is None
                            and r["estimated_micros"] is None for r in result["costs"]))
        self.assertEqual({r["timing"] for r in result["durations"]}, {"log", "unknown"})
        self.assertEqual(result["duplicates"], {"logs": 2, "spans": 0})
        self.assertFalse(result["waits"] or result["trends"])


if __name__ == "__main__":
    unittest.main()
