"""Tests for the .kicad_sch parser and the ERC rules.

Run from the repository root: ``python3 -m unittest kicad_lib.tests.test_schematic``.
"""

import glob
import os
import tempfile
import unittest

from kicad_lib import (
    ErcRunner,
    LabelShape,
    Point,
    Severity,
    load_schematic,
    parse_schematic,
    run_erc,
)
from kicad_lib.validation.erc import HierLabelMismatchRule

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

# One sheet with every element the parser reads. The wires meet at a junction at
# (50.8, 50.8); their other ends are a local label, a hierarchical label and a global
# label. A short wire at (10, 10) is off the grid and connected to nothing, the label
# FLOATING sits away from any wire, and R1 is used twice.
SHEET = """(kicad_sch (version 20231120) (generator eeschema)
  (uuid "11111111-2222-3333-4444-555555555555")
  (paper "A3")
  (title_block (title "Test sheet") (date "2026-12-27") (rev "B") (company "Example")
    (comment 1 "first"))
  (junction (at 50.8 50.8) (diameter 0) (color 0 0 0 0) (uuid "aaaaaaaa-0000-0000-0000-000000000001"))
  (no_connect (at 76.2 25.4) (uuid "aaaaaaaa-0000-0000-0000-000000000002"))
  (wire (pts (xy 25.4 50.8) (xy 50.8 50.8)) (stroke (width 0) (type default)) (uuid "aaaaaaaa-0000-0000-0000-000000000003"))
  (wire (pts (xy 50.8 50.8) (xy 50.8 76.2)) (stroke (width 0) (type default)) (uuid "aaaaaaaa-0000-0000-0000-000000000004"))
  (wire (pts (xy 50.8 50.8) (xy 101.6 50.8)) (stroke (width 0) (type default)) (uuid "aaaaaaaa-0000-0000-0000-000000000005"))
  (wire (pts (xy 10.0 10.0) (xy 12.7 10.0)) (stroke (width 0) (type default)) (uuid "aaaaaaaa-0000-0000-0000-000000000006"))
  (bus (pts (xy 0 0) (xy 25.4 0)) (stroke (width 0) (type default)) (uuid "aaaaaaaa-0000-0000-0000-000000000007"))
  (label "SDA" (at 25.4 50.8 0) (effects (font (size 1.27 1.27)) (justify left bottom)) (uuid "aaaaaaaa-0000-0000-0000-000000000008"))
  (label "FLOATING" (at 200 200 0) (effects (font (size 1.27 1.27))) (uuid "aaaaaaaa-0000-0000-0000-000000000009"))
  (global_label "VBUS" (shape input) (at 101.6 50.8 180) (effects (font (size 1.27 1.27)) (justify right))
    (uuid "aaaaaaaa-0000-0000-0000-00000000000a")
    (property "Intersheetrefs" "${INTERSHEET_REFS}" (at 0 0 0) (effects (font (size 1.27 1.27)) hide)))
  (hierarchical_label "CLK" (shape output) (at 50.8 76.2 270) (effects (font (size 1.27 1.27)) (justify right)) (uuid "aaaaaaaa-0000-0000-0000-00000000000b"))
  (text "Note" (at 10 150 0) (effects (font (size 1.27 1.27))) (uuid "aaaaaaaa-0000-0000-0000-00000000000c"))
  (symbol (lib_id "Device:R") (at 127 50.8 90) (unit 1) (in_bom yes) (on_board yes) (dnp no)
    (uuid "aaaaaaaa-0000-0000-0000-00000000000d")
    (property "Reference" "R1" (at 127 45 90) (effects (font (size 1.27 1.27))))
    (property "Value" "10k" (at 127 48 90) (effects (font (size 1.27 1.27))))
    (property "Footprint" "Resistor_SMD:R_0603" (at 0 0 0) (effects (font (size 1.27 1.27)) hide))
    (pin "1" (uuid "aaaaaaaa-0000-0000-0000-00000000000e"))
    (pin "2" (uuid "aaaaaaaa-0000-0000-0000-00000000000f")))
  (symbol (lib_id "Device:R") (at 127 76.2 0) (unit 1) (in_bom no) (on_board yes) (mirror x)
    (uuid "aaaaaaaa-0000-0000-0000-000000000010")
    (property "Reference" "R1" (at 0 0 0) (effects (font (size 1.27 1.27))))
    (property "Value" "1k" (at 0 0 0) (effects (font (size 1.27 1.27)))))
  (symbol (lib_id "power:GND") (at 50.8 101.6 0) (unit 1)
    (uuid "aaaaaaaa-0000-0000-0000-000000000011")
    (property "Reference" "#PWR01" (at 0 0 0) (effects (font (size 1.27 1.27)) hide))
    (property "Value" "GND" (at 0 0 0) (effects (font (size 1.27 1.27)))))
  (symbol (lib_id "power:GND") (at 76.2 101.6 0) (unit 1)
    (uuid "aaaaaaaa-0000-0000-0000-000000000012")
    (property "Reference" "#PWR01" (at 0 0 0) (effects (font (size 1.27 1.27)) hide)))
  (sheet (at 152.4 25.4) (size 25.4 15.24) (fields_autoplaced)
    (stroke (width 0.1524) (type solid)) (fill (color 0 0 0 0.0000))
    (uuid "aaaaaaaa-0000-0000-0000-000000000013")
    (property "Sheetname" "Clock" (at 152.4 24.6 0) (effects (font (size 1.27 1.27)) (justify left bottom)))
    (property "Sheetfile" "clock.kicad_sch" (at 152.4 41 0) (effects (font (size 1.27 1.27)) (justify left top)))
    (pin "CLK" output (at 177.8 30.48 0) (effects (font (size 1.27 1.27)) (justify right)) (uuid "aaaaaaaa-0000-0000-0000-000000000014")))
)
"""


class ParseSheet(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.sch = parse_schematic(SHEET).unwrap()

    def test_header_and_title_block(self):
        sch = self.sch
        self.assertEqual(sch.version, "20231120")
        self.assertEqual(sch.generator, "eeschema")
        self.assertEqual(sch.uuid.value, "11111111-2222-3333-4444-555555555555")
        self.assertEqual((sch.page.size, sch.page.width, sch.page.height), ("A3", 297.0, 210.0))
        tb = sch.title_block
        self.assertEqual((tb.title, tb.date, tb.revision, tb.company), ("Test sheet", "2026-12-27", "B", "Example"))
        self.assertEqual(tb.comment1, "first")

    def test_wires_bus_junction_and_no_connect(self):
        sch = self.sch
        self.assertEqual(len(sch.wires), 4)
        first = sch.wires[0]
        self.assertEqual((first.start, first.end), (Point(25.4, 50.8), Point(50.8, 50.8)))
        self.assertTrue(first.is_horizontal)
        self.assertFalse(first.is_vertical)
        self.assertAlmostEqual(first.length, 25.4)
        self.assertTrue(first.contains_point(Point(30, 50.8)))
        self.assertFalse(first.contains_point(Point(30, 60)))
        self.assertTrue(sch.wires[1].is_vertical)
        self.assertEqual(len(sch.buses), 1)
        self.assertEqual(sch.buses[0].end, Point(25.4, 0))
        self.assertEqual([(j.position.x, j.position.y) for j in sch.junctions], [(50.8, 50.8)])
        self.assertEqual([(n.position.x, n.position.y) for n in sch.no_connects], [(76.2, 25.4)])

    def test_labels_and_text(self):
        sch = self.sch
        self.assertEqual([label.text for label in sch.labels], ["SDA", "FLOATING"])
        sda = sch.labels[0]
        self.assertEqual((sda.effects.justify_h, sda.effects.justify_v), ("left", "bottom"))
        vbus = sch.global_labels[0]
        self.assertEqual((vbus.text, vbus.shape, vbus.position.angle), ("VBUS", LabelShape.INPUT, 180.0))
        self.assertEqual(vbus.properties[0].name, "Intersheetrefs")
        self.assertTrue(vbus.properties[0].effects.hide)
        clk = sch.hierarchical_labels[0]
        self.assertEqual((clk.text, clk.shape, clk.position.angle), ("CLK", LabelShape.OUTPUT, 270.0))
        self.assertEqual([t.text for t in sch.texts], ["Note"])

    def test_symbols(self):
        sch = self.sch
        self.assertEqual(len(sch.symbols), 4)
        r1 = sch.symbols[0]
        self.assertEqual((r1.lib_id, r1.reference, r1.value), ("Device:R", "R1", "10k"))
        self.assertEqual((r1.position.x, r1.position.y, r1.position.angle), (127.0, 50.8, 90.0))
        self.assertEqual(r1.footprint, "Resistor_SMD:R_0603")
        self.assertEqual([p.number for p in r1.pins], ["1", "2"])
        self.assertTrue(r1.in_bom)
        second = sch.symbols[1]
        self.assertFalse(second.in_bom)
        self.assertEqual(second.mirror, "x")
        self.assertEqual(sch.symbols[2].reference, "#PWR01")

    def test_sheet(self):
        sheet = self.sch.sheets[0]
        self.assertEqual((sheet.position.x, sheet.position.y), (152.4, 25.4))
        self.assertEqual(sheet.size, Point(25.4, 15.24))
        self.assertEqual((sheet.sheet_name, sheet.file_name), ("Clock", "clock.kicad_sch"))
        self.assertEqual([(p.name, p.shape.value) for p in sheet.pins], [("CLK", "output")])


class ParseErrors(unittest.TestCase):
    def test_other_files_and_bad_syntax_are_refused(self):
        self.assertTrue(parse_schematic("(kicad_symbol_lib (version 1))").is_err())
        self.assertTrue(parse_schematic("(kicad_sch (version 1)").is_err())
        self.assertTrue(parse_schematic("").is_err())

    def test_missing_file_is_an_error(self):
        with tempfile.TemporaryDirectory() as d:
            result = load_schematic(os.path.join(d, "missing.kicad_sch"))
        self.assertTrue(result.is_err())

    def test_a_file_loads_like_its_text(self):
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "sheet.kicad_sch")
            with open(path, "w", encoding="utf-8") as f:
                f.write(SHEET)
            self.assertEqual(load_schematic(path).unwrap(), parse_schematic(SHEET).unwrap())


class Erc(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.result = run_erc(parse_schematic(SHEET).unwrap(), "test.kicad_sch")

    def test_dangling_wire_ends(self):
        # Ends at the junction and at each kind of label count as connected.
        ends = sorted((v.location.x, v.location.y) for v in self.result.by_rule("wire_dangling"))
        self.assertEqual(ends, [(10.0, 10.0), (12.7, 10.0)])

    def test_dangling_label(self):
        labels = self.result.by_rule("label_dangling")
        self.assertEqual([v.message for v in labels], ['Label "FLOATING" is not connected to a wire'])
        self.assertEqual(labels[0].severity, Severity.ERROR)

    def test_duplicate_references_ignore_power_symbols(self):
        dups = self.result.by_rule("duplicate_reference")
        self.assertEqual([v.message for v in dups], ['Duplicate reference designator "R1"'])
        self.assertEqual((dups[0].location.x, dups[0].location.y), (127.0, 76.2))

    def test_off_grid_ends(self):
        ends = sorted((v.location.x, v.location.y) for v in self.result.by_rule("endpoint_off_grid"))
        self.assertEqual(ends, [(10.0, 10.0), (12.7, 10.0)])

    def test_counts_and_report(self):
        result = self.result
        self.assertEqual((result.error_count, result.warning_count), (2, 4))
        self.assertTrue(result.has_errors)
        self.assertFalse(result.passed)
        self.assertEqual(len(result.by_severity(Severity.WARNING)), 4)
        report = result.format_report()
        self.assertTrue(report.startswith("ERC Report for: test.kicad_sch\nErrors: 2, Warnings: 4\n"))
        self.assertIn("[ERROR] duplicate_reference:", report)
        self.assertTrue(all(v.sheet_path == "test.kicad_sch" for v in result.violations))

    def test_runner_with_chosen_rules(self):
        sch = parse_schematic(SHEET).unwrap()
        result = ErcRunner([]).add_rule(HierLabelMismatchRule()).check(sch)
        self.assertTrue(result.passed)
        self.assertIn("No violations found.", result.format_report())


class ProjectSchematics(unittest.TestCase):
    def test_every_project_sheet_parses_and_checks(self):
        paths = sorted(glob.glob(os.path.join(ROOT, "sdr_kicad", "*.kicad_sch")))
        self.assertTrue(paths)
        for path in paths:
            with self.subTest(path=os.path.basename(path)):
                sch = load_schematic(path).unwrap()
                self.assertTrue(sch.version.isdigit())
                self.assertTrue(sch.symbols or sch.sheets)
                for wire in sch.wires:
                    self.assertGreaterEqual(wire.length, 0.0)
                result = run_erc(sch, os.path.basename(path))
                self.assertEqual(result.error_count + result.warning_count, len(result.violations))


if __name__ == "__main__":
    unittest.main()
