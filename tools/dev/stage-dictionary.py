#!/usr/bin/env python3
"""Stage Rime dictionaries and apply source-backed single-character reading priors.

The source dictionaries use normalized rank weights, so a reading frequency ratio
becomes a log2 prior in rank-weight units. Words and custom mappings are unchanged.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import shutil
from collections import defaultdict
from pathlib import Path


def table_lines(path: Path):
    in_table = False
    for line in path.read_text(encoding="utf-8-sig").splitlines(keepends=True):
        if line.strip() == "...":
            in_table = True
            continue
        if in_table and line.strip() and not line.lstrip().startswith("#"):
            yield line


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--character-priors", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--prior-scale", type=float, default=256.0)
    args = parser.parse_args()
    if args.out.resolve() == args.source.resolve():
        parser.error("staging directory must differ from source")
    priors: dict[str, dict[str, int]] = defaultdict(dict)
    for line in table_lines(args.character_priors):
        fields = line.strip().split("\t")
        if len(fields) < 3 or len(fields[0]) != 1:
            continue
        try:
            count = max(0, int(fields[2]))
        except ValueError:
            continue
        reading = fields[1].strip().replace("ü", "v")
        priors[fields[0]][reading] = max(count, priors[fields[0]].get(reading, 0))
    args.out.mkdir(parents=True, exist_ok=True)
    changed = 0
    provenance = []
    for source in sorted(args.source.glob("*.dict.yaml")):
        lines = []
        in_table = False
        for line in source.read_text(encoding="utf-8-sig").splitlines(keepends=True):
            if line.strip() == "...":
                if source.name.endswith(".poem.dict.yaml"):
                    lines.append("yivacy_code_kind: literal\n")
                in_table = True
            elif in_table and line.strip() and not line.lstrip().startswith("#"):
                fields = line.rstrip("\r\n").split("\t")
                if len(fields) >= 3 and len(fields[0]) == 1 and fields[0] in priors:
                    readings = priors[fields[0]]
                    highest = max(readings.values(), default=0)
                    if highest > 0:
                        ratio = (readings.get(fields[1].strip(), 0) + 1.0) / (highest + 1.0)
                        weight = int(fields[2])
                        adjusted = max(0, round(weight + args.prior_scale * math.log2(ratio)))
                        if adjusted != weight:
                            fields[2] = str(adjusted)
                            line = "\t".join(fields) + "\n"
                            changed += 1
            lines.append(line)
        target = args.out / source.name
        target.write_text("".join(lines), encoding="utf-8", newline="\n")
        provenance.append({"file": source.name, "source_sha256": sha256(source), "staged_sha256": sha256(target)})
    if not provenance:
        raise SystemExit("no source dictionaries found")
    if (args.source / "LICENSES").is_file():
        shutil.copyfile(args.source / "LICENSES", args.out / "LICENSES")
    metadata = {"reading_prior": "weight + scale * log2((reading_count+1)/(maximum_reading_count+1)); minimum zero",
                "literal_code_sources": [item["file"] for item in provenance if item["file"].endswith(".poem.dict.yaml")],
                "prior_scale": args.prior_scale, "changed_reading_rows": changed,
                "prior_source": args.character_priors.name, "prior_source_sha256": sha256(args.character_priors),
                "source_files": provenance}
    (args.out / "provenance.json").write_text(json.dumps(metadata, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps({"files": len(provenance), "changed_reading_rows": changed}))


if __name__ == "__main__":
    main()
