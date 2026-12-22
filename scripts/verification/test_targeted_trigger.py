"""Check the read-only trigger receipt verifier independently of the trainer."""
import copy
import unittest

from paired_arena import read
from targeted_trigger import PROTOCOL, validate_source


class TriggerReceiptTests(unittest.TestCase):
    def setUp(self):
        self.protocol = read(PROTOCOL)
        self.expected = self.protocol["parent"]
        identity = self.protocol["identity"]
        self.namespace = {"rules": [1] * 32, "menu": [2] * 32}
        self.paths = ["00010002", "00010003", "00020000"]
        reports = [
            {"path_hex": path, "depth": 2, "indexed_longest_prefix": matched,
             "sequential_longest_prefix": matched, "longest_prefix_hex": path[:matched * 4],
             "child_present": matched == 2, "status": status, "replay": [{}, {}]}
            for path, matched, status in zip(self.paths, (1, 2, 0), (
                "represented_parent_absent_child", "child_already_represented",
                "earlier_divergence"), strict=True)
        ]
        self.report = {"schema": "targeted-branch-source-trigger-v1",
                       "scanned_rows": 99, "passing": 1, "already_present": 1,
                       "earlier_divergence": 1, "admitted": False, "paths": reports,
                       "metadata": {
                           "source": {"source_boundary": self.expected["boundary"],
                                      "rows": 99, "identity": {
                                          **self.namespace, "seed": identity["seed"],
                                          "artifact": list(bytes.fromhex(identity["model"]))},
                                      "regret_format": {"kind": identity["regrets"]},
                                      "averaging": None},
                           "variant": identity["variant"], "encoding": identity["inference"],
                           "buckets": identity["buckets"],
                           "street_policy_ids": [identity["policy"]] * 4,
                           "namespace": self.protocol["selection"]["namespace"],
                           "seat_order": identity["seat_order"]}}

    def validate(self, report):
        return validate_source(report, self.protocol, self.expected, self.paths, self.namespace)

    def test_validate_three_distinct_statuses(self):
        self.assertEqual(self.validate(self.report), {
            "represented_parent_absent_child": 1,
            "child_already_represented": 1,
            "earlier_divergence": 1,
        })

    def test_false_admission_is_refused(self):
        forged = copy.deepcopy(self.report)
        forged["admitted"] = True
        with self.assertRaises(RuntimeError):
            self.validate(forged)

    def test_identity_change_and_scan_mismatch_refused(self):
        wrong = copy.deepcopy(self.report)
        wrong["metadata"]["source"]["source_boundary"] += 1
        with self.assertRaises(RuntimeError):
            self.validate(wrong)
        wrong = copy.deepcopy(self.report)
        wrong["paths"][0]["sequential_longest_prefix"] -= 1
        with self.assertRaises(RuntimeError):
            self.validate(wrong)

    def test_order_and_layout_change_refused(self):
        wrong = copy.deepcopy(self.report)
        wrong["paths"].reverse()
        with self.assertRaises(RuntimeError):
            self.validate(wrong)
        wrong = copy.deepcopy(self.report)
        wrong["metadata"]["street_policy_ids"][1] = "average-v1"
        with self.assertRaises(RuntimeError):
            self.validate(wrong)


if __name__ == "__main__":
    unittest.main()
