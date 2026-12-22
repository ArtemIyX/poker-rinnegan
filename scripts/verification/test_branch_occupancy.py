"""Focused Phase 25 analysis and independent-verification fixtures."""
import tempfile
from pathlib import Path
import unittest

import branch_occupancy as b


def query(path, *, index=0, bucket=0, category="unseen_history", missing=0,
          street=2, seat=0, witness=None):
    key = {"path": [{"ActionOrdinal": token} for token in path],
           "street": b.STREETS[street], "actor": b.SEATS[seat], "bucket": bucket}
    path_hex = b.exact_path(key).hex()
    decision = category == "unseen_history" and missing is None
    branch = None
    if missing is not None:
        event = {"kind": "action", "street": "preflop", "actor": "BB", "action": "call"}
        branch = {"namespace": b.NAMESPACE, "path_hex": path_hex[:4*(missing+1)],
                  "depth": missing+1, "street": 0, "actor": 2, "action": "call", "forced": False,
                  "event": event, "history": [event], "parent_witness": witness}
    return {"classification": {"index": index, "street": street, "seat": seat,
                               "category": category, "bucket": bucket, "semantic_key": "1"*64,
                               "first_missing_edge": missing, "missing_decision": decision,
                               "sibling_buckets": [[bucket, False]] if category == "exact" else (
                                   [[bucket+1, False]] if category == "unseen_bucket" else [])},
            "key": key, "actions": ["fold", "call"], "branch": branch, "path_hex": path_hex}


class OccupancyTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.db = b.database(Path(self.temp.name) / "fixture.sqlite")
        self.addCleanup(self.temp.cleanup)
        self.addCleanup(self.db.close)
        self.indices = {batch: 0 for batch in b.BATCHES}

    def row(self, batch, hand, branch, *, path=None, street=2, bucket=0, stratum="limped",
            category="missing_edge"):
        idx = self.indices[batch]
        self.indices[batch] += 1
        self.db.execute("INSERT OR IGNORE INTO hands VALUES(?,?,?)", (batch, stratum, hand))
        path = branch if path is None else path
        if category == "exact":
            branch = None
        values = (batch, stratum, hand, idx, street, 0, category, path, bucket,
                  '["fold","call"]', 2, branch, 0, 0, '"call"', 0, '{}',
                  b.digest([path.hex(), street, bucket]), "limped", "null", "limped", b.digest([batch,idx]))
        self.db.execute("INSERT INTO queries VALUES(" + ",".join("?"*22) + ")", values)

    def test_exact_path_and_parent_witness(self):
        a = query([0])
        self.assertEqual(b.normalized(a)[7], b"\x00\x00")
        parent = {"path": [{"ActionOrdinal": 0}]}
        longer = {"path": [{"ActionOrdinal": 0}, {"ActionOrdinal": 2}]}
        self.assertEqual(b.normalized(query([0,1,2], missing=1, witness=longer))[7], b"\x00\x00\x00\x01")
        invalid = query([0,1], missing=1, witness={"path": [{"ActionOrdinal": 0}, {"ActionOrdinal": 1}]})
        with self.assertRaisesRegex(ValueError, "parent witness"):
            b.normalized(invalid)
        self.assertEqual(b.normalized(query([0,1], missing=1, witness=parent))[2], "missing_edge")

    def test_classification_disjoint(self):
        self.assertEqual(b.normalized(query([], missing=None))[2], "missing_decision")
        self.assertEqual(b.normalized(query([0], category="unseen_bucket", missing=None))[2], "missing_bucket")
        self.assertEqual(b.normalized(query([0], category="exact", missing=None))[2], "exact")
        inconsistent = query([0], category="unseen_bucket", missing=None)
        inconsistent["classification"]["sibling_buckets"] = [[0, False]]
        with self.assertRaisesRegex(ValueError, "unseen bucket"):
            b.normalized(inconsistent)

    def test_rank_hands_then_attempts_then_exact_bytes(self):
        # A repeats within one hand. B covers two hands. C ties B. D has one
        # hand but three attempts. Prefix bytes, rather than digest or depth,
        # resolve ties between B and C.
        a, b1, c, d = (b"\x00"+bytes([i]) for i in range(4))
        for _ in range(2):
            self.row("discovery", 0, a)
        for hand in (1,2):
            self.row("discovery", hand, b1)
            self.row("discovery", hand, c)
        for _ in range(3):
            self.row("discovery", 3, d)
        self.assertEqual([x["path_hex"] for x in b.ranked(self.db)], [p.hex() for p in (b1,c,d,a)])
        self.assertTrue(b.freeze(self.db, "p", {})["saturated"])

    def test_control_reset_determinism(self):
        universe = [f"{i:04x}" for i in range(40)]
        draws = b.controls(universe)
        self.assertEqual(draws, b.controls(reversed(universe)))
        self.assertEqual(len(draws), 256)
        self.assertTrue(all(len(set(row)) == 32 and set(row).issubset(universe) for row in draws))
        self.assertGreater(len({tuple(draw) for draw in draws}), 1)
        self.assertEqual(b.controls(universe[:32]), [])

    def test_negative_heldout_and_cost_dedup(self):
        # 33 qualifying discovery branches. Top branch repeats in one hand;
        # fresh deals have unseen branches, which remain in E and M.
        for i in range(33):
            branch = i.to_bytes(2, "big")
            self.row("discovery", i, branch, path=branch+b"\x00\x00")
        self.row("discovery", 0, b"\x00\x00", path=b"\x00\x00\x00\x00")
        for batch in b.BATCHES[1:]:
            self.row(batch, 0, b"\x01\x00")
            self.row(batch, 1, None, path=b"\x01\x02", category="exact")
        selection = b.freeze(self.db, "p", {})
        self.assertFalse(selection["saturated"])
        metrics = b.metrics(self.db, selection)
        self.assertEqual(metrics["holdout1"]["deep"]["eligible"], 2)
        self.assertEqual(metrics["holdout1"]["deep"]["fallback"], 1)
        self.assertEqual(metrics["holdout1"]["deep"]["hits"], 0)
        evidence, decision = b.decide(metrics, {"lower_exact": [0,1]}, selection,
                                      {name:True for name in b.CHECK_FIELDS})
        self.assertEqual(evidence["fallback_share"], [0,0])
        self.assertFalse(decision["recommend"])
        costs = b.costs(self.db, selection)["discovery"]
        observed = costs["observed_support"]["candidate"]
        expanded = costs["all_legal_buckets"]["candidate"]
        self.assertEqual(observed["bucket_rows"], 32)
        self.assertEqual(observed["missing_continuations"], 64)
        self.assertEqual(observed["action_slots"], 64)
        self.assertEqual(expanded["bucket_rows"], 32*12)
        self.assertEqual(observed["f32_export_bytes"], 32*(8+4+26))

    def test_zero_denominators_and_whole_hand_bootstrap(self):
        empty = b.reduce_metrics(0,0,0,0,0,256)
        self.assertIsNone(empty["branch_share_of_fallback"])
        self.assertIsNone(empty["ranking_advantage_pp"])
        rows = [[[2,2,0,2,0]], [[4,4,0,0,0]]]
        report = b.bootstrap(rows, replicates=32)
        self.assertEqual(report["undefined"], 0)
        self.assertEqual(report["lower_exact"], [100,3])
        self.assertEqual(report["upper_exact"], [100,3])
        self.assertEqual(report, b.bootstrap(rows, replicates=32))
        self.assertEqual(b.bootstrap([[[0,0,0,0,0]]], replicates=32)["undefined"], 32)

    def test_gate_thresholds_and_missing_checks(self):
        result = b.reduce_metrics(100,50,50,5,0,256)
        metrics = {batch: {"deep": result, "strata": {s:result for s in b.STRATA}}
                   for batch in b.BATCHES[1:]}
        checks = {name:True for name in b.CHECK_FIELDS}
        selection = {"saturated": False}
        self.assertFalse(b.decide(metrics, {"lower_exact":[2,1]}, selection, checks)[1]["recommend"])
        self.assertTrue(b.decide(metrics, {"lower_exact":[201,100]}, selection, checks)[1]["recommend"])
        checks["rollback"] = False
        self.assertFalse(b.decide(metrics, {"lower_exact":[201,100]}, selection, checks)[1]["recommend"])

    def test_streamed_ingest_reordered_hand_receipts(self):
        directory = Path(self.temp.name) / "shards"
        directory.mkdir()
        index = 0
        for stratum in b.STRATA:
            lines = [{"version":"public-branch-occupancy-v1", "batch":"discovery",
                      "stratum":stratum, "protocol_sha256":"protocol", "corpus_blake3":"corpus",
                      "blueprint_digest":"source", "binding":{}}]
            hands = []
            for hand in (0,1):
                q = query([], category="exact", missing=None, index=index)
                q["classification"].update({"stratum":stratum, "achieved":"limped",
                                             "pot_category":"limped", "stack_pot_ratio":None,
                                             "query_digest":b.digest(index)})
                hands.append({"hand":hand, "stratum":stratum, "achieved":"limped", "queries":[q]})
                index += 1
            lines.extend(reversed(hands))
            (directory / f"{stratum}.jsonl").write_bytes(b"".join(b.canonical(row)+b"\n" for row in lines))
        self.assertEqual(len(b.ingest(self.db,directory,"discovery","protocol",expected_hands=2)),4)
        self.assertEqual(self.db.execute("SELECT COUNT(*) FROM queries").fetchone()[0],8)
        b.collision_check(self.db)

    def test_independent_reduces_frozen_lists_and_bootstrap(self):
        for i in range(33):
            branch = i.to_bytes(2, "big")
            self.row("discovery", i, branch)
        for batch in b.BATCHES[1:]:
            for stratum in b.STRATA:
                self.row(batch, 0, b"\x00\x01", stratum=stratum)
                self.row(batch, 1, None, path=b"\x01\x02", category="exact", stratum=stratum)
        selection = b.freeze(self.db, "p", {})
        report = {"metrics":b.metrics(self.db,selection),
                  "bootstrap":b.bootstrap(b.cells_for(self.db,selection))}
        b.verify_independent(self.db,selection,report)
        report["bootstrap"]["raw"][0][0] += 1
        with self.assertRaisesRegex(ValueError,"resample receipt"):
            b.verify_independent(self.db,selection,report)

    def test_digest_collision_and_resume_output(self):
        self.row("discovery", 0, b"\x00\x01")
        self.row("discovery", 1, b"\x00\x02")
        self.db.execute("UPDATE queries SET semantic='same'")
        with self.assertRaisesRegex(ValueError, "collision"):
            b.collision_check(self.db)
        output = Path(self.temp.name) / "receipt.json"
        b.publish(output, {"key":1})
        b.publish(output, {"key":1})
        with self.assertRaisesRegex(ValueError, "immutable"):
            b.publish(output, {"key":2})
        self.assertEqual(b.read(output), {"key":1})


if __name__ == "__main__":
    unittest.main()
