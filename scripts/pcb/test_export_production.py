"""Tests for export_production's filtering and cross-checks. Run: python3 -m unittest discover -s scripts/pcb"""
import unittest

from export_production import (ASSEMBLY_HEADER, ExportError, assembly_bom, bom_refs, cross_check,
                               drc_problems, jlcpcb_missing_lcsc, placement_refs)

STACKUP_BOM = """Refs,Quantity,Value,Footprint,MF,MPN,LCSC,Mouser,DigiKey,Hand,DNP
"C5,C7","2","100nF","Capacitor_SMD:C_0603_1608Metric","YAGEO","CC0603KRX7R9BB104","C14663","","","",""
"J1","1","Conn_01x02","TerminalBlock_WAGO:TB","WAGO","2601-1102","","1089-2601-1102","","Yes","Yes"
"J3,J4","2","JST XH 3-pin","Connector_JST:XH","JST","B3B-XH-A(LF)(SN)","C144394","","","Yes","Yes"
"H1,H2,H3","3","MountingHole","MountingHole:MountingHole_3.2mm_M3","","","","","","",""
"U2","1","USBLC6-2SC6","Package_TO_SOT_SMD:SOT-23-6","STMicroelectronics","USBLC6-2SC6","C7519","511-USBLC6-2SC6","","",""
"""

KICAD_POS = """Ref,Val,Package,PosX,PosY,Rot,Side
"C5","100nF","C_0603_1608Metric",110.5,-112.25,90.000000,top
"C7","100nF","C_0603_1608Metric",111.0,-113.0,0.000000,top
"U2","USBLC6-2SC6","SOT-23-6",120.0,-105.0,180.000000,top
"""

# The Fabrication Toolkit writes a UTF-8 BOM and ", "-separated designators.
JLC_BOM = '﻿Designator,Footprint,Quantity,Value,LCSC Part #\n"C5, C7",0603,2,100nF,C14663\nU2,SOT-23-6,1,USBLC6-2SC6,C7519\n'
JLC_POS = "﻿Designator,Mid X,Mid Y,Rotation,Layer\nC5,110.5,-112.25,90.0,top\nC7,111.0,-113.0,0.0,top\nU2,120.0,-105.0,0.0,top\n"


class AssemblyBom(unittest.TestCase):
    def test_hand_dnp_and_no_mpn_lines_are_left_out(self):
        rows, left_out = assembly_bom(STACKUP_BOM)
        self.assertEqual([r[0] for r in rows[1:]], ["C5,C7", "U2"])
        self.assertEqual(left_out, {"J1", "J3", "J4", "H1", "H2", "H3"})

    def test_amidala_columns(self):
        rows, _ = assembly_bom(STACKUP_BOM)
        self.assertEqual(rows[0], ASSEMBLY_HEADER)
        self.assertEqual(rows[2], ["U2", "1", "USBLC6-2SC6", "Package_TO_SOT_SMD:SOT-23-6", "STMicroelectronics",
                                   "USBLC6-2SC6", "C7519", "511-USBLC6-2SC6", ""])

    def test_dnp_alone_is_left_out(self):
        bom = STACKUP_BOM.splitlines()[0] + '\n"R1","1","10k","R:R_0603","X","Y","C1","","","","Yes"\n'
        rows, left_out = assembly_bom(bom)
        self.assertEqual(rows, [ASSEMBLY_HEADER])
        self.assertEqual(left_out, {"R1"})

    def test_missing_lcsc_fails(self):
        # The regression this export was added for: U2 had an MPN but no LCSC number.
        with self.assertRaisesRegex(ExportError, "U2"):
            assembly_bom(STACKUP_BOM.replace('"C7519"', '""'))


class Readers(unittest.TestCase):
    def test_refs_from_each_format(self):
        self.assertEqual(bom_refs(JLC_BOM, "Designator"), ["C5", "C7", "U2"])
        self.assertEqual(placement_refs(JLC_POS, "Designator"), ["C5", "C7", "U2"])
        self.assertEqual(placement_refs(KICAD_POS, "Ref"), ["C5", "C7", "U2"])

    def test_jlcpcb_missing_lcsc(self):
        self.assertEqual(jlcpcb_missing_lcsc(JLC_BOM), [])
        self.assertEqual(jlcpcb_missing_lcsc(JLC_BOM.replace(",C7519", ",")), ["U2"])


class Drc(unittest.TestCase):
    CLEAN = "** Found 0 DRC violations **\n** Found 0 unconnected pads **\n"

    def test_clean_report(self):
        self.assertEqual(drc_problems(self.CLEAN), [])

    def test_errors_and_unconnected(self):
        report = ("** Found 2 DRC violations **\n[clearance]: Clearance violation\n    Rule: netclass; error\n"
                  "[silk_overlap]: Silkscreen overlap\n    Rule: board setup; warning\n** Found 3 unconnected pads **\n")
        self.assertEqual(drc_problems(report), ["3 unconnected pad(s)", "1 DRC error(s)"])

    def test_unreadable_report(self):
        self.assertEqual(drc_problems(""), ["DRC report has no unconnected-pads count"])


class CrossCheck(unittest.TestCase):
    def files(self, **changes):
        files = {"assembly BOM": ["C5", "C7", "U2"], "placement": ["C5", "C7", "U2"],
                 "JLCPCB BOM": ["C5", "C7", "U2"], "JLCPCB positions": ["C5", "C7", "U2"]}
        files.update(changes)
        return files

    def test_matching_files_pass(self):
        self.assertEqual(cross_check(self.files(), {"J1", "H1"}), [])

    def test_part_missing_from_placement(self):
        self.assertEqual(cross_check(self.files(placement=["C5", "C7"]), set()),
                         ["in assembly BOM but not placement: U2"])

    def test_hand_part_in_jlcpcb_positions_is_caught(self):
        # A footprint lost its exclude-from-position-files flag: J1 reaches the JLCPCB positions.
        problems = cross_check(self.files(**{"JLCPCB positions": ["C5", "C7", "U2", "J1"]}), {"J1"})
        self.assertIn("JLCPCB positions has hand-fitted or unbought parts: J1", problems)
        self.assertIn("in JLCPCB positions but not assembly BOM: J1", problems)

    def test_duplicate_ref(self):
        self.assertIn("placement lists C5 more than once",
                      cross_check(self.files(placement=["C5", "C5", "C7", "U2"]), set()))


if __name__ == "__main__":
    unittest.main()
