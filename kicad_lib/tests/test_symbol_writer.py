"""Tests for the .kicad_sym writer.

Run from the repository root: ``python3 -m unittest kicad_lib.tests.test_symbol_writer``.
"""

import unittest

from kicad_lib.parser.symbol_parser import parse_symbol_library
from kicad_lib.types.symbol import DEFAULT_PIN_NAMES_OFFSET, SymbolDef, SymbolLibrary
from kicad_lib.writer.symbol_writer import write_symbol_library


def _written(offset: float) -> str:
    lib = SymbolLibrary(symbols=(SymbolDef(name="X", pin_names_offset=offset),))
    return write_symbol_library(lib)


class PinNamesOffset(unittest.TestCase):
    def test_default_offset_is_not_written(self):
        self.assertNotIn("offset", _written(DEFAULT_PIN_NAMES_OFFSET))

    def test_offset_equal_to_default_after_float_noise_is_not_written(self):
        self.assertNotIn("offset", _written(DEFAULT_PIN_NAMES_OFFSET + 1e-9))

    def test_other_offset_is_written_and_parses_back(self):
        text = _written(1.016)
        self.assertIn("(offset 1.016)", text)
        sym = parse_symbol_library(text).unwrap().symbols[0]
        self.assertAlmostEqual(sym.pin_names_offset, 1.016)

    def test_default_offset_parses_back_as_default(self):
        sym = parse_symbol_library(_written(DEFAULT_PIN_NAMES_OFFSET)).unwrap().symbols[0]
        self.assertIs(sym.pin_names_offset, DEFAULT_PIN_NAMES_OFFSET)


if __name__ == "__main__":
    unittest.main()
