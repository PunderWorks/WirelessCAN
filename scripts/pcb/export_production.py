#!/usr/bin/env python3
"""Regenerate PCB/production/ for an order, in the layout Amidala and SnipsControllers use.

    python3 scripts/pcb/export_production.py

It runs the kicad-cli commands listed in PCB/README.md ("Regenerating production files"), then
the hand steps they need, and checks the result:

- gerbers/    Gerbers (Protel extensions), PTH/NPTH Excellon drills with maps, the Gerber job,
              the IPC-D-356 netlist, and WirelessCAN-gerbers.zip (Gerbers, drills, job, .d356).
- bom/        WirelessCAN-bom.csv (`stackup bom --locked`, the full purchasing BOM) and
              WirelessCAN-bom-assembly.csv (only the parts the assembler fits).
- placement/  WirelessCAN-pos.csv (mm, DNP and hand-fitted parts excluded).
- jlcpcb/     The JLCPCB upload set from the Fabrication Toolkit plugin, as in SnipsControllers:
              WirelessCAN_1_0.zip, _bom.csv, _positions.csv (JLCPCB rotations), _designators.csv,
              netlist.ipc. Options as in PCB/fabrication-toolkit-options.json.
- misc/       Local only (ignored by git): the STEP model and the DRC report.

The assembly files leave out every part Stackup marks Hand or DNP (hand=#true in board.kdl: the
WAGO, both JST-XH, the termination header and its shunt) and lines with no MPN (the drill-only
mounting holes). The script fails if DRC reports an error or an unconnected pad, or if the
assembly BOM, the placement file and the JLCPCB BOM and positions don't all list the same parts,
an assembled part lacks an LCSC number, or a hand-fitted part gets into any of them.

It reads the board and never writes it, so it is safe with the board open in KiCad (it exports
what is saved). The Fabrication Toolkit runs on a scratch copy.
"""
from __future__ import annotations

import argparse
import csv
import io
import json
import re
import shutil
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
NAME = "WirelessCAN"
BOARD = ROOT / "PCB" / f"{NAME}.kicad_pcb"
KDL = ROOT / "PCB" / "stackup" / "board.kdl"
OUT = ROOT / "PCB" / "production"
TOOLKIT_OPTIONS = ROOT / "PCB" / "fabrication-toolkit-options.json"
KICAD_APP = Path("/Applications/KiCad/KiCad.app/Contents")
KICAD_CLI = KICAD_APP / "MacOS" / "kicad-cli"
KICAD_PYTHON = KICAD_APP / "Frameworks/Python.framework/Versions/Current/bin/python3"
TOOLKIT_DIRS = sorted(Path.home().glob("Documents/KiCad/*/3rdparty/plugins"), reverse=True)
TOOLKIT_PKG = "com_github_bennymeg_JLC-Plugin-for-KiCad"
LOCKED_STACKUP = ROOT / "ci" / "stackup" / "target" / "debug" / "wirelesscan-stackup-check"
LAYERS = "F.Cu,B.Cu,F.Paste,B.Paste,F.SilkS,B.SilkS,F.Mask,B.Mask,Edge.Cuts"
ASSEMBLY_HEADER = ["Designator", "Quantity", "Value", "Footprint", "Manufacturer", "MPN", "LCSC",
                   "Mouser", "DigiKey"]


class ExportError(Exception):
    pass


# --- Plain logic (unit-tested) -----------------------------------------------------------------

def split_refs(refs: str) -> list[str]:
    return [r.strip() for r in refs.split(",") if r.strip()]


def is_yes(value: str | None) -> bool:
    return (value or "").strip().lower() in ("yes", "true", "1")


def read_csv(text: str) -> list[dict]:
    return list(csv.DictReader(io.StringIO(text.lstrip("﻿"))))


def assembly_bom(stackup_bom: str) -> tuple[list[list[str]], set[str]]:
    """Amidala's assembly BOM rows (with header) from a `stackup bom` CSV, and the refs left out.

    Fails on an assembled line without an LCSC number: JLCPCB matches parts on it."""
    rows, left_out, missing = [ASSEMBLY_HEADER], set(), []
    for row in read_csv(stackup_bom):
        refs = split_refs(row["Refs"])
        if is_yes(row.get("Hand")) or is_yes(row.get("DNP")) or not row.get("MPN", "").strip():
            left_out.update(refs)
            continue
        if not row.get("LCSC", "").strip():
            missing.append(row["Refs"])
        rows.append([",".join(refs), row["Quantity"], row["Value"], row["Footprint"], row["MF"],
                     row["MPN"], row["LCSC"], row["Mouser"], row["DigiKey"]])
    if missing:
        raise ExportError(f"no LCSC number for assembled part(s): {'; '.join(missing)}")
    return rows, left_out


def bom_refs(text: str, column: str) -> list[str]:
    """Every designator in a BOM, one entry per part (so duplicates show)."""
    return [r for row in read_csv(text) for r in split_refs(row[column])]


def placement_refs(text: str, column: str) -> list[str]:
    return [row[column].strip() for row in read_csv(text)]


def jlcpcb_missing_lcsc(text: str) -> list[str]:
    return [row["Designator"] for row in read_csv(text) if not row.get("LCSC Part #", "").strip()]


def drc_problems(report: str) -> list[str]:
    """Errors and unconnected pads from a `kicad-cli pcb drc --format report` file."""
    problems = []
    unconnected = re.search(r"Found (\d+) unconnected pads", report)
    if unconnected is None:
        problems.append("DRC report has no unconnected-pads count")
    elif int(unconnected.group(1)):
        problems.append(f"{unconnected.group(1)} unconnected pad(s)")
    if errors := len(re.findall(r";\s*error\b", report)):
        problems.append(f"{errors} DRC error(s)")
    return problems


def cross_check(files: dict[str, list[str]], left_out: set[str]) -> list[str]:
    """Problems that would make the assembly order wrong; empty when every file lists the same parts."""
    problems = []
    for name, refs in files.items():
        if dupes := sorted({r for r in refs if refs.count(r) > 1}):
            problems.append(f"{name} lists {', '.join(dupes)} more than once")
        if leaked := sorted(left_out & set(refs)):
            problems.append(f"{name} has hand-fitted or unbought parts: {', '.join(leaked)}")
    (first, ref_list), *rest = files.items()
    for name, refs in rest:
        if only := sorted(set(ref_list) - set(refs)):
            problems.append(f"in {first} but not {name}: {', '.join(only)}")
        if only := sorted(set(refs) - set(ref_list)):
            problems.append(f"in {name} but not {first}: {', '.join(only)}")
    return problems


# --- Thin wrappers around the tools ------------------------------------------------------------

def run(cmd: list, ok_codes=(0,)) -> subprocess.CompletedProcess:
    proc = subprocess.run([str(c) for c in cmd], capture_output=True, text=True)
    if proc.returncode not in ok_codes:
        raise ExportError(f"{' '.join(map(str, cmd))} exited {proc.returncode}:\n{proc.stderr or proc.stdout}")
    return proc


def stackup_cli() -> str:
    if LOCKED_STACKUP.is_file():
        return str(LOCKED_STACKUP)
    if found := shutil.which("stackup"):
        return found
    raise ExportError("no Stackup CLI: build ci/stackup (cargo build --locked) or put stackup on PATH")


def toolkit_dir() -> Path:
    for d in TOOLKIT_DIRS:
        if (d / TOOLKIT_PKG / "thread.py").is_file():
            return d
    raise ExportError("Fabrication Toolkit plugin not found: install it from KiCad's Plugin and Content Manager")


# The plugin's own cli.py calls pcbnew.GetBoard(), which is None outside the editor; this hands it
# the board it loaded. Options come from PCB/fabrication-toolkit-options.json, the file the plugin
# writes when run from KiCad.
TOOLKIT_RUNNER = r"""
import importlib, json, sys
import pcbnew
plugins, board_path, options_path = sys.argv[1:4]
sys.path.insert(0, plugins)
pkg = "com_github_bennymeg_JLC-Plugin-for-KiCad"
thread = importlib.import_module(pkg + ".thread")
O = importlib.import_module(pkg + ".options")
saved = json.load(open(options_path))
loaded = {}
_load = pcbnew.LoadBoard
def load(path):
    loaded["board"] = _load(path)
    return loaded["board"]
pcbnew.LoadBoard = load
pcbnew.GetBoard = lambda: loaded.get("board")
options = {
    O.ARCHIVE_NAME: saved["ARCHIVE_NAME"], O.EXTRA_LAYERS: saved["EXTRA_LAYERS"],
    O.ALL_ACTIVE_LAYERS_OPT: saved["ALL_ACTIVE_LAYERS"], O.EXTEND_EDGE_CUT_OPT: saved["EXTEND_EDGE_CUT"],
    O.ALTERNATIVE_EDGE_CUT_OPT: saved["ALTERNATIVE_EDGE_CUT"], O.AUTO_TRANSLATE_OPT: saved["AUTO TRANSLATE"],
    O.AUTO_FILL_OPT: saved["AUTO FILL"], O.EXCLUDE_DNP_OPT: saved["EXCLUDE DNP"],
    O.BACKUP_OPT: saved["BACKUP_OPT"],
}
thread.ProcessThread(wx=None, cli=board_path, options=options, openBrowser=False, nonInteractive=True).join()
"""


def run_toolkit(board: Path, dest: Path) -> None:
    """Run the Fabrication Toolkit on a scratch copy of the board and move its files to dest."""
    archive = json.loads(TOOLKIT_OPTIONS.read_text())["ARCHIVE_NAME"]
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        for suffix in (".kicad_pcb", ".kicad_pro", ".kicad_dru"):
            src = board.with_suffix(suffix)
            if src.is_file():
                shutil.copy2(src, tmp / src.name)
        runner = tmp / "run_toolkit.py"
        runner.write_text(TOOLKIT_RUNNER)
        run([KICAD_PYTHON, runner, toolkit_dir(), tmp / board.name, TOOLKIT_OPTIONS])
        made = tmp / "production"
        expected = [f"{archive}.zip", f"{archive}_bom.csv", f"{archive}_positions.csv",
                    f"{archive}_designators.csv", "netlist.ipc"]
        if missing := [f for f in expected if not (made / f).is_file()]:
            raise ExportError(f"Fabrication Toolkit didn't write {', '.join(missing)}")
        if dest.exists():
            shutil.rmtree(dest)
        dest.mkdir(parents=True)
        for f in expected:
            shutil.copy2(made / f, dest / f)


def export(board: Path, out: Path, kicad_cli: Path) -> None:
    dirs = {d: out / d for d in ("bom", "gerbers", "placement", "misc")}
    for d in ("gerbers", "placement"):
        if dirs[d].exists():
            shutil.rmtree(dirs[d])
    for d in dirs.values():
        d.mkdir(parents=True, exist_ok=True)

    drc = dirs["misc"] / f"{NAME}-drc.rpt"
    run([kicad_cli, "pcb", "drc", "--refill-zones", "--severity-all", "--format", "report", "-o", drc, board],
        ok_codes=(0, 5))
    if problems := drc_problems(drc.read_text()):
        raise ExportError(f"DRC ({drc.relative_to(ROOT) if drc.is_relative_to(ROOT) else drc}): " + "; ".join(problems))

    g = f"{dirs['gerbers']}/"
    run([kicad_cli, "pcb", "export", "gerbers", "-l", LAYERS, "--subtract-soldermask", "--check-zones", "-o", g, board])
    run([kicad_cli, "pcb", "export", "drill", "--format", "excellon", "--excellon-units", "mm",
         "--excellon-separate-th", "--generate-map", "--map-format", "gerberx2", "-o", g, board])
    pos = dirs["placement"] / f"{NAME}-pos.csv"
    run([kicad_cli, "pcb", "export", "pos", "--format", "csv", "--units", "mm", "--side", "both",
         "--exclude-dnp", "-o", pos, board])
    run([kicad_cli, "pcb", "export", "ipcd356", "-o", dirs["gerbers"] / f"{NAME}.d356", board])
    run([kicad_cli, "pcb", "export", "step", "--force", "-o", dirs["misc"] / f"{NAME}.step", board])

    # `stackup bom` exits 1 when a line has no MPN (the mounting holes) but still writes the BOM.
    purchasing = run([stackup_cli(), "bom", KDL, "--locked"], ok_codes=(0, 1)).stdout
    (dirs["bom"] / f"{NAME}-bom.csv").write_text(purchasing)
    assembly, left_out = assembly_bom(purchasing)
    assembly_path = dirs["bom"] / f"{NAME}-bom-assembly.csv"
    with assembly_path.open("w", newline="") as f:
        csv.writer(f, quoting=csv.QUOTE_ALL).writerows(assembly)

    jlc = out / "jlcpcb"
    run_toolkit(board, jlc)
    archive = json.loads(TOOLKIT_OPTIONS.read_text())["ARCHIVE_NAME"]
    jlc_bom = (jlc / f"{archive}_bom.csv").read_text()
    if missing := jlcpcb_missing_lcsc(jlc_bom):
        raise ExportError(f"JLCPCB BOM has no LCSC number for {', '.join(missing)}: sync the PCB from Stackup")

    problems = cross_check({
        "the assembly BOM": bom_refs(assembly_path.read_text(), "Designator"),
        "the placement file": placement_refs(pos.read_text(), "Ref"),
        "the JLCPCB BOM": bom_refs(jlc_bom, "Designator"),
        "the JLCPCB positions": placement_refs((jlc / f"{archive}_positions.csv").read_text(), "Designator"),
    }, left_out)
    if problems:
        raise ExportError("assembly files disagree:\n  " + "\n  ".join(problems))

    files = sorted(p for p in dirs["gerbers"].iterdir()
                   if p.suffix in (".drl", ".gbrjob", ".d356") or (p.suffix.startswith(".g") and "drl_map" not in p.name))
    with zipfile.ZipFile(dirs["gerbers"] / f"{NAME}-gerbers.zip", "w", zipfile.ZIP_DEFLATED) as z:
        for p in files:
            z.write(p, p.name)

    print(f"assembled: {len(assembly) - 1} BOM lines, {len(placement_refs(pos.read_text(), 'Ref'))} placements; "
          f"assembly BOM, placement file and JLCPCB files agree")
    print(f"left out (hand-fitted or not bought): {', '.join(sorted(left_out))}")
    print(f"{NAME}-gerbers.zip: {', '.join(p.name for p in files)}")


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--board", type=Path, default=BOARD, help="board to export (default: the repo's)")
    ap.add_argument("-o", "--out", type=Path, default=OUT)
    ap.add_argument("--kicad-cli", type=Path, default=KICAD_CLI)
    args = ap.parse_args()
    try:
        export(args.board.resolve(), args.out.resolve(), args.kicad_cli)
    except ExportError as e:
        print(f"error: {e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
