#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Copies MONO2K's sounds and wavetables out of a firmware checkout.

  python3 tools/mono2k/extract.py /path/to/mono2k

Writes tools/mono2k/data/sounds.json (the factory sound library, each
machine's INIT and blank kit, and the B and C takes of docs/init-sounds.md)
and waves32.json / waves64.json (the DIGI-WAV banks), so generate.py runs
without a checkout. Source: https://github.com/InigoHernandez/mono2k
(GPL-3.0-only, by Sequencist). firmware_ref.c is built against the
firmware's unity build to read the kits exactly as the firmware fills them.
"""
import json, re, subprocess, sys, tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
DATA = HERE / "data"

P = {"P_ATK": 8, "P_HOLD": 9, "P_DEC": 10, "P_REL": 11, "P_DIST": 12, "P_VOL": 13, "P_PAN": 14, "P_PORT": 15,
     "P_BASE": 16, "P_WDTH": 17, "P_HPQ": 18, "P_LPQ": 19, "P_FATK": 20, "P_FDEC": 21, "P_BOF": 22, "P_WOF": 23,
     "P_EQF": 24, "P_EQG": 25, "P_SRR": 26, "P_DTIM": 27, "P_DSND": 28, "P_DFB": 29, "P_DBAS": 30, "P_DWID": 31,
     "P_BITS": 32, "P_FOLD": 33, "P_XOR": 34, "P_SPU": 35, "P_PTCH": 36, "P_LEVL": 37, "P_GATE": 41,
     "P_MODT": 66, "P_MODR": 67, "P_MODD": 68, "P_MODM": 69, "P_WBNK": 70, "P_SUS": 71, "P_FSUS": 72, "P_FREL": 73}
P.update({"S" + c: i for i, c in enumerate("ABCDEFGH")})


def c_array(text, name):
    body = re.search(name + r"\[[^\]]*\] = \{(.*?)\};", text, re.S).group(1)
    return [int(v) for v in re.findall(r"-?\d+", body)]


def main():
    src = Path(sys.argv[1]).resolve()
    with tempfile.TemporaryDirectory() as tmp:
        exe = Path(tmp) / "ref"
        subprocess.run(["cc", "-O2", "-w", f"-I{src}/firmware/src", f"-I{src}/firmware/gen", "-o", exe,
                        HERE / "firmware_ref.c"], check=True)
        sounds = json.loads(subprocess.run([exe, "--dump"], check=True, capture_output=True, text=True).stdout)
    # the INIT sheet's B and C takes: (param, value) pairs over the blank kit
    takes, machine = [], None
    for line in (src / "docs/init-sounds.md").read_text().splitlines():
        head = re.match(r"### \d+ \S+ \(machine (\d+)\)", line)
        if head:
            machine = int(head.group(1))
        take = re.match(r"- \*\*([ABC])\*\* \(([^)]*)\)", line)
        if take:
            letter, notes = take.group(1), take.group(2)
        pairs = re.match(r"  `(.*)`$", line)
        if pairs and machine is not None and letter in "BC":
            kit = list(sounds["blank"][machine]["kit"])
            tokens = [t.strip() for t in pairs.group(1).split(",")]
            for key, value in zip(tokens[::2], tokens[1::2]):
                if key in P:                      # (the LFOs' are not ported)
                    kit[P[key]] = int(value)
            low = "A2" in notes or "C2" in notes
            takes.append({"machine": machine, "take": letter, "root": 36 if "C2" in notes else 48 if low else 60,
                          "kit": kit})
    sounds["takes"] = takes
    DATA.mkdir(exist_ok=True)
    (DATA / "sounds.json").write_text(json.dumps(sounds, separators=(",", ":")) + "\n")
    tables = (src / "firmware/gen/m2k_tables.h").read_text()
    w32 = c_array(tables, "T_WAVES")
    (DATA / "waves32.json").write_text(json.dumps(
        {"shape": [256, 32], "data": [round(v / 32768, 6) for v in w32]}, separators=(",", ":")) + "\n")
    w64h = (src / "firmware/gen/m2k_waves64.h").read_text()
    w64, dc, g = c_array(w64h, "T_WAVES64"), c_array(w64h, "T_WAVES64_DC"), c_array(w64h, "T_WAVES64_G")
    # the firmware plays this bank without each wave's mean and at its own gain (m2k_dsp.c, M_WAV)
    data = [round((w64[k * 256 + i] - dc[k]) * g[k] / 16384 / 32768, 6) for k in range(64) for i in range(256)]
    (DATA / "waves64.json").write_text(json.dumps({"shape": [256, 64], "data": data}, separators=(",", ":")) + "\n")
    names = re.search(r"T_WAVE_NAME\[32\] = \{(.*?)\};", tables).group(1)
    (DATA / "wave_names.json").write_text(json.dumps(re.findall(r'"(\w+)"', names)) + "\n")
    print("wrote", DATA)


if __name__ == "__main__":
    main()
