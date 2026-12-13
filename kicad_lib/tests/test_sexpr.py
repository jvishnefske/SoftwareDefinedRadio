"""Regression tests for the S-expression parser and writer.

Run from the repository root: ``python3 -m unittest kicad_lib.tests.test_sexpr``.
The inputs here were found by fuzz/fuzz_sexpr.py.
"""

import unittest

from kicad_lib.parser.sexpr import MAX_DEPTH, parse_sexpr, parse_sexpr_file
from kicad_lib.writer.sexpr_writer import write_sexpr


class DeepNesting(unittest.TestCase):
    def test_nesting_past_the_limit_is_an_error_not_a_recursion_error(self):
        text = "(" * 3000 + ")" * 3000
        self.assertTrue(parse_sexpr(text).is_err())
        self.assertTrue(parse_sexpr_file(text).is_err())

    def test_nesting_at_the_limit_parses_and_round_trips(self):
        text = "(" * MAX_DEPTH + ")" * MAX_DEPTH
        expr = parse_sexpr(text).unwrap()
        self.assertEqual(parse_sexpr(write_sexpr(expr)).unwrap(), expr)


class RoundTrip(unittest.TestCase):
    def test_string_starting_with_semicolon_is_quoted(self):
        expr = parse_sexpr('(property "Value" ";x")').unwrap()
        self.assertEqual(expr, ["property", "Value", ";x"])
        self.assertEqual(parse_sexpr(write_sexpr(expr)).unwrap(), expr)

    def test_escapes_round_trip(self):
        expr = parse_sexpr('(a "b \\"c\\" \\\\ d\\n" "")').unwrap()
        self.assertEqual(parse_sexpr(write_sexpr(expr)).unwrap(), expr)


if __name__ == "__main__":
    unittest.main()
