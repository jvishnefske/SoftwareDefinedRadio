"""Tests for building, writing and parsing .kicad_sym symbol libraries.

Run from the repository root: ``python3 -m unittest kicad_lib.tests.test_symbol_library``.
"""

import glob
import os
import re
import tempfile
import unittest

from kicad_lib import (
    PinBuilder,
    PinElectricalType,
    PinShape,
    SymbolBuilder,
    SymbolLibraryBuilder,
    load_symbol_library,
    parse_symbol_library,
    write_symbol_library,
)
from kicad_lib.types.symbol import Circle, Polyline, Rectangle

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))


def _regulator():
    return (
        SymbolBuilder("LDO")
        .with_reference("U")
        .with_value("AMS1117")
        .with_footprint("Package_TO_SOT_SMD:SOT-223")
        .with_datasheet("https://example.invalid/ds.pdf")
        .with_keywords("ldo regulator")
        .with_description("3.3 V LDO")
        .with_property("LCSC", "C6186")
        .add_body_rectangle()
        .add_pin_left("1", "VIN", 2.54, "power_in")
        .add_pin_right("2", "VOUT", 2.54, "power_out")
        .add_pin_bottom("3", "GND", 0.0, "power_in")
        .add_pin_top("4", "EN", 0.0, "input")
        .add_circle(0, 0, 1.27)
        .add_polyline([(0, 0), (1.27, 1.27)])
        .add_pin(PinBuilder("5", "CLK").at(-10.16, -2.54, 0).clock().input().hidden().with_length(3.81).build())
        .add_pin(PinBuilder("6", "~RST").left(-10.16, -5.08).inverted().bidirectional().build())
        .hide_pin_names()
        .hide_pin_numbers()
        .exclude_from_bom()
        .exclude_from_board()
        .build()
    )


def _library():
    power = SymbolBuilder("PWR").as_power_symbol().add_pin_top("1", "VCC", 0, "power_out").build()
    return SymbolLibraryBuilder().add_symbol(_regulator()).add_symbol(power).build()


class PinBuilding(unittest.TestCase):
    def test_sides_set_the_pin_angle(self):
        angles = {
            "left": PinBuilder("1", "A").left(-5.08, 0).build().position.angle,
            "right": PinBuilder("1", "A").right(5.08, 0).build().position.angle,
            "top": PinBuilder("1", "A").top(0, 5.08).build().position.angle,
            "bottom": PinBuilder("1", "A").bottom(0, -5.08).build().position.angle,
        }
        self.assertEqual(angles, {"left": 0.0, "right": 180.0, "top": 270.0, "bottom": 90.0})

    def test_types_and_shapes(self):
        cases = [
            (PinBuilder("1", "A").output(), PinElectricalType.OUTPUT),
            (PinBuilder("1", "A").passive(), PinElectricalType.PASSIVE),
            (PinBuilder("1", "A").power_in(), PinElectricalType.POWER_IN),
            (PinBuilder("1", "A").power_out(), PinElectricalType.POWER_OUT),
            (PinBuilder("1", "A").no_connect(), PinElectricalType.NO_CONNECT),
            (PinBuilder("1", "A").with_type(PinElectricalType.TRI_STATE), PinElectricalType.TRI_STATE),
        ]
        for builder, expected in cases:
            self.assertEqual(builder.build().electrical_type, expected)
        self.assertEqual(PinBuilder("1", "A").with_shape(PinShape.INPUT_LOW).build().shape, PinShape.INPUT_LOW)
        pin = PinBuilder("7", "B").build()
        self.assertEqual((pin.electrical_type, pin.shape, pin.length, pin.hide), (PinElectricalType.PASSIVE, PinShape.LINE, 2.54, False))


class SymbolBuilding(unittest.TestCase):
    def test_properties_flags_and_graphics(self):
        sym = _regulator()
        props = {p.name: p.value for p in sym.properties}
        self.assertEqual(props["Reference"], "U")
        self.assertEqual(props["Value"], "AMS1117")
        self.assertEqual(props["Footprint"], "Package_TO_SOT_SMD:SOT-223")
        self.assertEqual(props["ki_keywords"], "ldo regulator")
        self.assertEqual(props["ki_description"], "3.3 V LDO")
        self.assertEqual(props["LCSC"], "C6186")
        self.assertEqual((sym.in_bom, sym.on_board, sym.pin_names_hide, sym.pin_numbers_hide), (False, False, True, True))
        unit = sym.units[0]
        self.assertEqual(unit.name, "LDO_0_1")
        self.assertEqual([type(g) for g in unit.graphics], [Rectangle, Circle, Polyline])
        self.assertEqual([p.number for p in unit.pins], ["1", "2", "3", "4", "5", "6"])

    def test_power_symbol(self):
        power = _library().symbols[1]
        self.assertTrue(power.power)


class WriteAndParse(unittest.TestCase):
    def test_pins_keep_their_type_and_shape(self):
        back = parse_symbol_library(write_symbol_library(_library())).unwrap()
        pins = {p.number: p for p in back.symbols[0].units[0].pins}
        self.assertEqual(pins["1"].electrical_type, PinElectricalType.POWER_IN)
        self.assertEqual(pins["2"].electrical_type, PinElectricalType.POWER_OUT)
        self.assertEqual(pins["4"].electrical_type, PinElectricalType.INPUT)
        self.assertEqual((pins["5"].electrical_type, pins["5"].shape), (PinElectricalType.INPUT, PinShape.CLOCK))
        self.assertTrue(pins["5"].hide)
        self.assertAlmostEqual(pins["5"].length, 3.81)
        self.assertEqual((pins["6"].electrical_type, pins["6"].shape), (PinElectricalType.BIDIRECTIONAL, PinShape.INVERTED))
        self.assertEqual(pins["6"].name, "~RST")
        self.assertEqual(back.symbols[1].units[0].pins[0].electrical_type, PinElectricalType.POWER_OUT)

    def test_symbol_fields_survive(self):
        original = _library()
        back = parse_symbol_library(write_symbol_library(original)).unwrap()
        self.assertEqual([s.name for s in back.symbols], ["LDO", "PWR"])
        for before, after in zip(original.symbols, back.symbols):
            self.assertEqual(
                [(p.name, p.value) for p in after.properties],
                [(p.name, p.value) for p in before.properties],
            )
            self.assertEqual(
                (after.in_bom, after.on_board, after.power, after.pin_names_hide, after.pin_numbers_hide),
                (before.in_bom, before.on_board, before.power, before.pin_names_hide, before.pin_numbers_hide),
            )
            self.assertEqual(after.units[0].graphics, before.units[0].graphics)
            self.assertEqual(
                [(p.number, p.name, p.electrical_type, p.shape, p.position, p.hide) for p in after.units[0].pins],
                [(p.number, p.name, p.electrical_type, p.shape, p.position, p.hide) for p in before.units[0].pins],
            )

    def test_writing_is_stable(self):
        text = write_symbol_library(_library())
        self.assertEqual(write_symbol_library(parse_symbol_library(text).unwrap()), text)

    def test_load_reads_a_file(self):
        text = write_symbol_library(_library())
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "lib.kicad_sym")
            with open(path, "w", encoding="utf-8") as f:
                f.write(text)
            self.assertEqual(load_symbol_library(path).unwrap(), parse_symbol_library(text).unwrap())
            self.assertTrue(load_symbol_library(os.path.join(d, "missing.kicad_sym")).is_err())

    def test_other_files_and_bad_syntax_are_refused(self):
        self.assertTrue(parse_symbol_library("(kicad_sch (version 1))").is_err())
        self.assertTrue(parse_symbol_library("(kicad_symbol_lib (version 1)").is_err())


class ProjectLibraries(unittest.TestCase):
    def test_every_custom_symbol_round_trips(self):
        paths = sorted(glob.glob(os.path.join(ROOT, "custom_lib", "symbol", "*.kicad_sym")))
        self.assertTrue(paths)
        for path in paths:
            with self.subTest(path=os.path.basename(path)):
                lib = load_symbol_library(path).unwrap()
                self.assertTrue(lib.symbols)
                pins = [p for s in lib.symbols for u in s.units for p in u.pins]
                self.assertTrue(pins)
                # Each pin reads the type and shape its file names, `(pin <type> <shape> ...`.
                with open(path, encoding="utf-8") as f:
                    named = re.findall(r"\(pin\s+([a-z_]+)\s+([a-z_]+)", f.read())
                self.assertEqual(
                    sorted((p.electrical_type.value, p.shape.value) for p in pins),
                    sorted(named),
                )
                text = write_symbol_library(lib)
                again = parse_symbol_library(text).unwrap()
                self.assertEqual(write_symbol_library(again), text)
                self.assertEqual(
                    [(p.number, p.electrical_type, p.shape) for s in again.symbols for u in s.units for p in u.pins],
                    [(p.number, p.electrical_type, p.shape) for p in pins],
                )


if __name__ == "__main__":
    unittest.main()
