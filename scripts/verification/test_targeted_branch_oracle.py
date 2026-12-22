from fractions import Fraction
import math
import unittest

from targeted_branch_oracle import GRID, baseline_counts, proposal_counts, weighted_reference


class FiniteGridOracleTests(unittest.TestCase):
    def test_exact_half_open_grid_and_zero_support(self):
        self.assertEqual(baseline_counts([0., .25, 0., .75, 0.]),
                         [0, GRID // 4, 0, 3 * GRID // 4, 0])
        self.assertEqual(baseline_counts([0., math.nextafter(0., 1.), 1.]),
                         [0, 1, GRID - 1])

    def test_last_positive_fallback(self):
        below = math.nextafter(1., 0.)
        self.assertEqual(baseline_counts([below, 0.]), [GRID, 0])

    def test_canonical_remainder_tie(self):
        baseline, proposal = proposal_counts([.25, .25, .5], 0b011)
        self.assertEqual(baseline, [GRID // 4, GRID // 4, GRID // 2])
        self.assertGreaterEqual(proposal[0], proposal[1])
        self.assertLessEqual(proposal[0] - proposal[1], 1)
        self.assertLessEqual(Fraction(baseline[2], proposal[2]), Fraction(5, 4))

    def test_no_effective_selected_support(self):
        baseline, proposal = proposal_counts([.5, 0., .5], 0b010)
        self.assertEqual(baseline, proposal)

    def test_weighted_rational_reference(self):
        self.assertEqual(weighted_reference(), [
            Fraction(-9, 8), Fraction(3, 8), Fraction(-3, 2), Fraction(1, 2),
        ])

    def test_deterministic_support_and_bound(self):
        for count in range(1, 20):
            policy = [1 / count] * count
            for mask in (0, 1, (1 << count) - 1):
                baseline, proposal = proposal_counts(policy, mask)
                self.assertEqual(sum(baseline), GRID)
                self.assertEqual(sum(proposal), GRID)


if __name__ == "__main__":
    unittest.main()
