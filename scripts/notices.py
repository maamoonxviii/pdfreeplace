"""Write licenses.txt: every library in the browser build with its licence,
and the notices the bundled font and table data ask for.  Run after changing deps:
    python3 scripts/notices.py
"""
import json
import pathlib
import subprocess

root = pathlib.Path(__file__).resolve().parents[1]
deps = set()
for crate in ("worker", "ui"):
    out = subprocess.run(["cargo", "tree", "-q", "-p", crate, "--target", "wasm32-unknown-unknown", "-e", "normal", "--prefix", "none"],
                         cwd=root, capture_output=True, text=True, check=True).stdout
    deps |= {l.split(" (")[0].replace(" v", "@") for l in out.splitlines() if l.strip()}
meta = json.loads(subprocess.run(["cargo", "metadata", "--format-version", "1"], cwd=root, capture_output=True, text=True, check=True).stdout)
rows = sorted((p["name"], p["version"], p.get("license") or "see its repository", p.get("repository") or "")
              for p in meta["packages"] if p["source"] and f'{p["name"]}@{p["version"]}' in deps)
reg = next(pathlib.Path.home().glob(".cargo/registry/src/*/"))
foxit = next(reg.glob("hayro-font-*/assets/LICENSE_FOXIT")).read_text()
lines = ["pdfreeplace — third-party software and data", "",
         "This page runs entirely in your browser. It is built from the libraries below, each used under its licence.", "",
         "Standard-font substitutes (Foxit, from PDFium), bundled through hayro-font:", "", foxit.strip(), "",
         "Encoding, glyph-name and standard-font width tables are copied from hayro-font (MIT OR Apache-2.0),",
         "which derives them from Apache PDFBox (Apache-2.0) and the Adobe Glyph List / AFM files (BSD-3-Clause).", "",
         "Page typefaces, self-hosted: Satoshi and Switzer by the Indian Type Foundry (Fontshare,",
         "ITF Free Font License), JetBrains Mono by JetBrains (SIL Open Font License 1.1).", "",
         "Libraries:", ""]
lines += [f"{n} {v} — {lic}" + (f" — {repo}" if repo else "") for n, v, lic, repo in rows]
(root / "licenses.txt").write_text("\n".join(lines) + "\n")
print(len(rows), "libraries written to licenses.txt")
