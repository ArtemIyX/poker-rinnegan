"""Small independent telemetry and source-wire regression fixtures."""
import copy
from pathlib import Path
import struct
import tempfile
import unittest

import targeted_branch_telemetry as t


def counters(fields):
    return {field: 0 for field in fields}


def grid(fields):
    return [[counters(fields) for _ in t.STREETS] for _ in t.SEATS]


def fixture():
    prefix = [[counters(t.PREFIX_FIELDS) for _ in t.SEATS] for _ in range(2)]
    for row in prefix[0]:
        row["reach"] = 1
    prefix[0][0]["opponent_opportunities"] = 1
    prefix[1][0].update(reach=1, child_entries=1, sampled_entries=1, desired_opportunities=1)
    outcomes = grid(t.OUTCOME_FIELDS)
    outcomes[0][0].update(target_decisions=1, emitted_deltas=2, nonzero_contributions=2)
    committed = grid(t.COMMITTED_FIELDS)
    committed[0][0].update(contributions=1, nonzero_contributions=1, reduced_rows=1, new_rows=1)
    weights = [[{"count": 0, "sum": 0, "sum_squared": 0, "maximum": 0, "histogram": [0] * 32}
                for _ in t.STREETS] for _ in t.SEATS]
    weights[0][0].update(count=1, sum=1, sum_squared=1, maximum=1)
    weights[0][0]["histogram"][int(32 / t.MAX_WEIGHT)] = 1
    start = [{"action_slots": 0, "target_visits": 0, "new_rows": 0} for _ in t.STREETS]
    end = copy.deepcopy(start)
    end[0].update(action_slots=2, target_visits=1, new_rows=1)
    path = [{"ActionOrdinal": 1}]
    row = {"key": {"path": path, "actor": "BTN", "street": "preflop", "bucket": 0},
           "actions": ["fold", "call"], "contributions": 1, "nonzero_contributions": 1}
    payload = {"contract": t.TARGETED_CONTRACT, "identity": {"activation_pass": 96, "paths": [path]},
               "initial_counters": {"streets": start}, "initial_rows": 0, "provenance": [row],
               "telemetry": {"prefix": prefix, "branches": [outcomes], "pooled": outcomes,
                             "weights": weights, "traces": []},
               "committed_branches": [committed], "committed_pooled": committed,
               "deal_digests": ["a" * 64] * 6}
    identity = {field: [0] * 32 for field in ("experiment", "rules", "menu", "artifact")}
    identity.update(seed=17, stop_after_passes=192)
    state = {"identity": identity, "next_pass": 102, "counters": {"streets": end}}
    source_receipt = {"next_pass": 102, "rows": 1, "rows_by_street": [1, 0, 0, 0], "policy_digest": "aa" * 32}
    header = b"RNGPOL01" + t.CONTRACT + bytes(128) + struct.pack("<8Q", 17, 192, 102, 1, 1, 0, 0, 0)
    key = struct.pack("<HBBBBH", 1, 0, 1, 0, 0, 0)
    source = header + key + b"\x02" + t.actions_bytes(row["actions"]) + struct.pack("<2f", .25, .75) + bytes.fromhex("aa"*32)
    return payload, state, source_receipt, source


class TelemetryTests(unittest.TestCase):
    def run_fixture(self, mutate=lambda *_: None):
        payload, state, receipt, source = fixture()
        changed = mutate(payload, state, receipt, source)
        if changed is not None:
            source = changed
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "policy.bin"
            path.write_bytes(source)
            return t.reconcile(payload, state, path, {"buckets": [169, 4, 4, 4]}, receipt)

    def test_exact_selected_export_and_counters(self):
        report = self.run_fixture()
        self.assertEqual(report["evaluated_actions"], 2)
        self.assertEqual(report["pooled"]["selected_sampled_entries"], 1)
        self.assertEqual(report["pooled"]["committed_totals"]["new_rows"], 1)
        self.assertEqual(report["exported_provenance"]["exact_exported_rows"], 1)
        self.assertEqual(report["exported_provenance"]["one_update_rows"], 1)
        self.assertEqual(report["weights_by_seat_street"][0][0]["quantile_bounds"]["0.5"], [1., 1.])
        t.assert_positive_fixture(report)

    def test_reject_corrupt_provenance_action(self):
        def corrupt(payload, *_):
            payload["provenance"][0]["actions"] = ["fold", "check"]
        with self.assertRaisesRegex(RuntimeError, "action layout"):
            self.run_fixture(corrupt)

    def test_reject_corrupt_work(self):
        def corrupt(_, state, *__):
            state["counters"]["streets"][0]["action_slots"] = 1
        with self.assertRaisesRegex(RuntimeError, "evaluated action work"):
            self.run_fixture(corrupt)

    def test_reject_edge_aggregate(self):
        def corrupt(payload, *_):
            payload["telemetry"]["prefix"][1][0]["desired_zero_support"] = 1
        with self.assertRaisesRegex(RuntimeError, "desired edge reconciliation"):
            self.run_fixture(corrupt)

    def test_reject_corrupt_commit(self):
        def corrupt(payload, *_):
            payload["committed_pooled"][0][0]["new_rows"] = 0
        with self.assertRaisesRegex(RuntimeError, "selected committed versus exact"):
            self.run_fixture(corrupt)

    def test_independent_weight_bounds(self):
        hist = [0] * 32
        hist[2], hist[6] = 1, 1
        result = t.weight_report({"count": 2, "sum": 1.75, "sum_squared": 1.8125,
                                  "maximum": 1.25, "histogram": hist})
        self.assertEqual(result["mean"], .875)
        self.assertAlmostEqual(result["variance"], .140625)
        low, high = result["quantile_bounds"]["0.5"]
        self.assertLessEqual(low, .875)
        self.assertGreaterEqual(high, .875)
        self.assertAlmostEqual(result["effective_sample_size"], 1.75**2 / 1.8125)

    def test_common_deals(self):
        a = self.run_fixture()
        b = copy.deepcopy(a)
        self.assertEqual(t.check_common_deals(a, b)["common_passes"], 6)
        b["deal_digests"][1] = "b" * 64
        with self.assertRaisesRegex(RuntimeError, "chance deals differ"):
            t.check_common_deals(a, b)

    def test_overlap_node_identity(self):
        nodes, branches = t.prefixes([((0, 1),), ((0, 1), (0, 2)), ((0, 3),)])
        self.assertEqual(len(nodes), 4)
        self.assertEqual(branches, [[0, 1], [0, 1, 2], [0, 3]])


if __name__ == "__main__":
    unittest.main()
