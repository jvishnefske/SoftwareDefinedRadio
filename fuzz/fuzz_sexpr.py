"""Fuzz kicad_lib's S-expression parser (kicad_lib/parser/sexpr.py).

KiCad files come from anywhere (downloads, JLC2KiCadLib imports), so the
parser must answer every input with ``Ok`` or ``Err`` and never raise.

Oracle: an expression that parses, written back by
``kicad_lib.writer.sexpr_writer.write_sexpr`` and parsed again, is the
same expression.

Run from the repository root:
    python3 fuzz/fuzz_sexpr.py fuzz/corpus/sexpr -max_total_time=60
"""

import os
import sys

import atheris

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))

with atheris.instrument_imports():
    from kicad_lib.parser.sexpr import parse_sexpr, parse_sexpr_file
    from kicad_lib.writer.sexpr_writer import write_sexpr


def test_one_input(data: bytes) -> None:
    text = atheris.FuzzedDataProvider(data).ConsumeUnicodeNoSurrogates(len(data))
    result = parse_sexpr(text)
    if result.is_ok():
        expr = result.unwrap()
        written = write_sexpr(expr)
        again = parse_sexpr(written)
        assert again.is_ok(), f"{written!r} does not parse: {again.unwrap_err()}"
        assert again.unwrap() == expr, f"{text!r} -> {written!r} -> {again.unwrap()!r}"
    parse_sexpr_file(text)


def main() -> None:
    atheris.Setup(sys.argv, test_one_input)
    atheris.Fuzz()


if __name__ == "__main__":
    main()
