#!/usr/bin/env python3
"""Freeze disjoint calibration/test cases from a local Chinese Wikipedia XML shard.

Requires mwparserfromhell, opencc-python-reimplemented, and pypinyin. The project's
TextData environment already pins these packages. Generated corpus text belongs
in build/; every sampled clause retains its source page attribution.
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.metadata
import json
import re
import xml.etree.ElementTree as ET
from pathlib import Path

import mwparserfromhell
from opencc import OpenCC
from pypinyin import Style, lazy_pinyin


def clean_wikitext(text: str) -> str:
    code = mwparserfromhell.parse(text)
    for node in list(code.ifilter_tags(recursive=False)):
        if str(node.tag).casefold() in {
            "ref", "references", "math", "gallery", "code", "nowiki", "source",
            "syntaxhighlight", "timeline", "score", "chem", "mapframe",
        }:
            code.remove(node)
    for node in list(code.ifilter_wikilinks(recursive=False)):
        if str(node.title).split(":", 1)[0].casefold() in {
            "file", "image", "category", "文件", "檔案", "分类", "分類",
        }:
            code.remove(node)
    return code.strip_code(normalize=False, collapse=False)


def pinyin_code(text: str) -> str | None:
    syllables = lazy_pinyin(text, style=Style.NORMAL, strict=False, v_to_u=False)
    if not all(re.fullmatch("[a-z]{1,6}", syllable) for syllable in syllables):
        return None
    code = "".join(syllables)
    return code if len(code) <= 64 else None


def write_json(path: Path, value: object) -> None:
    path.write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--xml", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--test-count", type=int, default=1000)
    parser.add_argument("--calibration-count", type=int, default=250)
    args = parser.parse_args()
    if args.test_count < 1 or args.calibration_count < 1:
        parser.error("case counts must be positive")
    converter = OpenCC("t2s")
    cases = {"test": [], "calibration": []}
    limits = {"test": args.test_count, "calibration": args.calibration_count}
    seen: set[str] = set()
    pages = 0
    stream = ET.iterparse(args.xml, events=("start", "end"))
    _, root = next(stream)
    for event, page in stream:
        if event != "end" or page.tag.rsplit("}", 1)[-1] != "page":
            continue
        fields = {node.tag.rsplit("}", 1)[-1]: node.text or "" for node in page}
        pages += 1
        if fields.get("ns") != "0" or "redirect" in fields:
            root.clear()
            continue
        page_id = fields.get("id", "0")
        split = "calibration" if int(page_id) % 5 == 0 else "test"
        if len(cases[split]) >= limits[split]:
            root.clear()
            continue
        text = next((node.text or "" for node in page.iter() if node.tag.rsplit("}", 1)[-1] == "text"), "")
        if len(text) > 300_000:
            root.clear()
            continue
        plain = converter.convert(clean_wikitext(text))
        accepted = 0
        for clause in re.split(r"[^\u4e00-\u9fff]+", plain):
            if not 6 <= len(clause) <= 18 or clause in seen:
                continue
            code = pinyin_code(clause)
            if code is None:
                continue
            seen.add(clause)
            identity = hashlib.sha256(clause.encode()).hexdigest()[:12]
            cases[split].append({
                "id": f"wiki-{page_id}-{identity}", "tag": "wiki-clause",
                "code": code, "expected": clause,
                "source": {"page_id": page_id, "title": fields.get("title", ""),
                           "url": f"https://zh.wikipedia.org/?curid={page_id}"},
            })
            accepted += 1
            if accepted >= 2 or len(cases[split]) >= limits[split]:
                break
        root.clear()
        if all(len(cases[key]) >= limits[key] for key in cases):
            break
    if any(len(cases[key]) < limits[key] for key in cases):
        raise SystemExit(f"not enough usable clauses: { {key: len(value) for key, value in cases.items()} }")
    args.out.mkdir(parents=True, exist_ok=True)
    for split, rows in cases.items():
        write_json(args.out / f"{split}.json", rows)
    metadata = {
        "source": args.xml.name,
        "source_bytes": args.xml.stat().st_size,
        "source_license": "Wikimedia page text: CC BY-SA / GFDL; per-case page attribution retained",
        "pages_examined": pages,
        "split": "page_id modulo 5; calibration=0, test=1..4; globally unique simplified clauses",
        "selection": "first two distinct all-Han clauses per page, 6..18 characters, pinyin <=64 letters",
        "label": "source text; readings generated with pypinyin, not manually checked pronunciations",
        "grammar_training_overlap": "unknown for a supplied pre-trained grammar; split concerns parameter calibration",
        "versions": {name: importlib.metadata.version(name) for name in ["pypinyin", "mwparserfromhell", "opencc-python-reimplemented"]},
        "cases": {},
    }
    for split in cases:
        path = args.out / f"{split}.json"
        metadata["cases"][split] = {"count": len(cases[split]), "sha256": hashlib.sha256(path.read_bytes()).hexdigest()}
    write_json(args.out / "metadata.json", metadata)
    print(json.dumps({key: len(value) for key, value in cases.items()}))


if __name__ == "__main__":
    main()
