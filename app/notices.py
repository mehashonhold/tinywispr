"""Writes THIRD-PARTY.txt: every library inside tinywispr.exe and tinywispr-cli.exe with its licence text. Run after changing dependencies."""
import collections, json, pathlib, re, subprocess

app = pathlib.Path(__file__).parent
repo = app.parent
TARGET = "x86_64-pc-windows-msvc"
run = lambda *a: subprocess.run(["cargo", *a], cwd=repo, check=True, capture_output=True, encoding="utf8").stdout

linked = set(re.findall(r"^(\S+) v(\S+)", run("tree", "-p", "tinywispr", "-p", "tinywispr-cli", "-e", "normal", "--target", TARGET, "--prefix", "none"), re.M))
packages = [p for p in json.loads(run("metadata", "--format-version", "1", "--filter-platform", TARGET))["packages"]
            if (p["name"], p["version"]) in linked and not p["name"].startswith("tinywispr")]

texts = collections.defaultdict(list)  # licence text -> crates that ship it
without = []
for p in sorted(packages, key=lambda p: p["name"]):
    label = f"{p['name']} {p['version']}"
    folder = pathlib.Path(p["manifest_path"]).parent
    files = [f for f in sorted(folder.iterdir()) if f.is_file() and re.match(r"(?i)(licen[sc]e|copying|notice|copyright|unlicense)", f.name)]
    # Offered under several licences: the MIT text is enough.
    if "MIT" in (p["license"] or "") and " AND " not in (p["license"] or ""):
        files = [f for f in files if "mit" in f.name.lower()] or files
    for f in files:
        texts[re.sub(r"[ \t]+$", "", f.read_text("utf8", errors="replace").replace("\r\n", "\n"), flags=re.M).strip()].append(label)
    if not files:
        without.append(f"{label}: {p['license']}, {', '.join(p['authors']) or 'authors on crates.io'}")

rule = "\n\n" + "=" * 100 + "\n"
out = ["TinyWispr is GPL-3.0-only (LICENSE.txt). It contains the work of others:\n\n"
       "Speech recognition and speech models: TinyASR by Telegram, https://github.com/dkaraush/tinyasr (Apache-2.0),\n"
       "  trained primarily on YODAS v3 (ESPnet, CC BY 3.0).\n"
       "Voice activity detection: Silero VAD, https://github.com/snakers4/silero-vad (MIT), Copyright (c) 2020-present Silero Team.\n"
       "Interface font: Lexend Deca, https://github.com/googlefonts/lexend (SIL Open Font License 1.1, text below).\n"
       "Libraries from https://crates.io, where the source of each can be had:\n\n  "
       + "\n  ".join(f"{p['name']} {p['version']} ({p['license'] or 'see its licence'})" for p in sorted(packages, key=lambda p: p["name"]))]
if without:
    out.append("Published without a licence file, so named here:\n\n  " + "\n  ".join(without))
out.append("Lexend Deca\n\n" + (repo / "glass/assets/OFL.txt").read_text("utf8").replace("\r\n", "\n").strip())
out += [", ".join(sorted(set(names))) + "\n\n" + text for text, names in texts.items()]
(app / "THIRD-PARTY.txt").write_text(rule.join(out) + "\n", "utf8", newline="\n")
print(len(packages), "libraries,", len(texts), "texts,", len(without), "without a file")
