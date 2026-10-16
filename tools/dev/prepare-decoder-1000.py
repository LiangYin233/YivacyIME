#!/usr/bin/env python3
"""Build a stratified decoder evaluation set from a local YVP dictionary pack.

The generated lexical rows measure recall/ranking on entries sampled from the
same pack under test. They are not a general estimate of user typing accuracy.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import struct
import zlib
from collections import Counter, defaultdict
from pathlib import Path
from typing import Any


SEED = "yivacy-decoder-1000-v1"
FRAME_SIZE_PER_LENGTH = 5000
USER_CASES = [
    {"id": "user-kanyou", "tag": "user-example", "code": "kanyou", "expected": "堪忧"},
    {"id": "user-jianpin", "tag": "user-example", "code": "jianpin", "expected": "简拼"},
    {"id": "user-zmhuishi", "tag": "user-example", "code": "zmhuishi", "expected": "怎么回事"},
    {"id": "user-jianchazhegewt", "tag": "user-example", "code": "jianchazhegewt", "expected": "检查这个问题"},
    {"id": "user-tiaopin", "tag": "user-example", "code": "tiaopin", "expected": "调频"},
]


def read_pack(path: Path) -> tuple[list[dict[str, Any]], str, int]:
    data = path.read_bytes()
    if len(data) < 98 or data[:4] != b"YVP\0":
        raise ValueError(f"not a supported YVP file: {path}")
    version, header_size = struct.unpack_from("<HH", data, 4)
    if version != 1 or header_size != 64:
        raise ValueError(f"unsupported YVP version/header: {version}/{header_size}")
    section_count = struct.unpack_from("<H", data, 52)[0]
    entries = None
    expected_rows = None
    for section_index in range(section_count):
        offset = 64 + section_index * 34
        kind, payload_offset, payload_size, item_count, crc, _flags = struct.unpack_from(
            "<HQQQII", data, offset
        )
        if kind == 3:
            payload = data[payload_offset : payload_offset + payload_size]
            if len(payload) != payload_size or zlib.crc32(payload) != crc:
                raise ValueError("YVP entry section failed length or CRC validation")
            entries = [json.loads(line) for line in payload.decode("utf-8").splitlines() if line]
            expected_rows = item_count
            break
    if entries is None or expected_rows != len(entries):
        raise ValueError("YVP pack has no complete entries section")
    return entries, hashlib.sha256(data).hexdigest(), len(entries)


def is_han_text(text: str) -> bool:
    return bool(text) and all("\u4e00" <= char <= "\u9fff" for char in text)


def stable_key(tag: str, length: int, row: dict[str, Any]) -> str:
    syllables = row["syllables"]
    identity = f"{tag}|{length}|{row['text']}|{' '.join(syllables)}"
    return hashlib.sha256(f"{SEED}|{identity}".encode("utf-8")).hexdigest()


def rows_by_length(entries: list[dict[str, Any]]) -> dict[int, list[dict[str, Any]]]:
    groups: dict[int, dict[tuple[str, tuple[str, ...]], dict[str, Any]]] = defaultdict(dict)
    for row in entries:
        text = row.get("text")
        syllables = row.get("syllables")
        weight = row.get("weight")
        if (
            not isinstance(text, str)
            or not is_han_text(text)
            or not isinstance(syllables, list)
            or not isinstance(weight, int)
            or len(text) != len(syllables)
            or not 1 <= len(text) <= 4
            or any(not isinstance(syllable, str) or not syllable for syllable in syllables)
        ):
            continue
        identity = (text, tuple(syllables))
        old = groups[len(text)].get(identity)
        if old is None or weight > old["weight"]:
            groups[len(text)][identity] = row
    return {length: list(unique.values()) for length, unique in groups.items()}


def pinyin_form(row: dict[str, Any], form: str) -> str | None:
    syllables = row["syllables"]
    initials = [syllable[0] for syllable in syllables]
    if form == "full":
        code = "".join(syllables)
    elif form == "initials":
        code = "".join(initials)
    elif form == "mixed-head-full":
        code = syllables[0] + "".join(initials[1:])
    elif form == "mixed-second-full":
        code = initials[0] + syllables[1] + "".join(initials[2:])
    elif form == "mixed-boundaries-full":
        if len(syllables) < 3:
            return None
        code = syllables[0] + "".join(initials[1:-1]) + syllables[-1]
    else:
        raise ValueError(f"unknown form: {form}")
    if form == "full":
        return code
    return code if code != "".join(syllables) else None


def candidate_frame(
    candidates: list[dict[str, Any]], length: int, tag: str
) -> list[dict[str, Any]]:
    ranked = sorted(
        candidates,
        key=lambda row: (-row["weight"], stable_key(tag, length, row)),
    )
    return ranked[:FRAME_SIZE_PER_LENGTH]


def append_stratum(
    output: list[dict[str, str]],
    available: dict[int, list[dict[str, Any]]],
    tag: str,
    form: str,
    counts: dict[int, int],
    used_texts: set[str],
    used_codes: set[str],
    start_id: int,
) -> None:
    number = start_id
    for length, needed in counts.items():
        ordered = candidate_frame(available.get(length, []), length, tag)
        ordered.sort(key=lambda row: stable_key(tag, length, row))
        selected = 0
        for row in ordered:
            code = pinyin_form(row, form)
            text = row["text"]
            if code is None or text in used_texts or code in used_codes:
                continue
            number += 1
            output.append({
                "id": f"{tag}-{number:03d}",
                "tag": tag,
                "code": code,
                "expected": text,
            })
            used_texts.add(text)
            used_codes.add(code)
            selected += 1
            if selected == needed:
                break
        if selected != needed:
            raise ValueError(
                f"could not fill {tag} length {length}: got {selected}, wanted {needed}; "
                "increase FRAME_SIZE_PER_LENGTH or review source pack coverage"
            )


def sha256_file(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def write_json(path: Path, value: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        json.dumps(value, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
        newline="\n",
    )


def build_cases(entries: list[dict[str, Any]], sentences_path: Path) -> tuple[list[dict[str, str]], list[dict[str, str]], dict[str, Any]]:
    sentences = json.loads(sentences_path.read_text(encoding="utf-8"))
    if len(sentences) != 50:
        raise ValueError(f"expected the existing 50 sentence fixture rows, got {len(sentences)}")
    for case in sentences:
        case["tag"] = "authored-sentence"

    special = sentences + USER_CASES
    test_texts = {case["expected"] for case in special}
    test_codes = {case["code"] for case in special}
    test_words: list[dict[str, str]] = []
    by_length = rows_by_length(entries)
    strata = [
        ("single-character-full", "full", {1: 100}),
        ("full-pinyin-word", "full", {2: 100, 3: 80, 4: 65}),
        ("pure-initials", "initials", {2: 80, 3: 70, 4: 50}),
        ("mixed-head-full", "mixed-head-full", {2: 60, 3: 50, 4: 40}),
        ("mixed-second-full", "mixed-second-full", {2: 60, 3: 50, 4: 40}),
        ("mixed-boundaries-full", "mixed-boundaries-full", {3: 60, 4: 40}),
    ]
    for index, (tag, form, counts) in enumerate(strata):
        append_stratum(
            test_words,
            by_length,
            tag,
            form,
            counts,
            test_texts,
            test_codes,
            index * 1000,
        )

    test_cases = test_words + sentences + USER_CASES
    if len(test_cases) != 1000:
        raise ValueError(f"expected exactly 1000 test queries, got {len(test_cases)}")
    if len({case["code"] for case in test_cases}) != len(test_cases):
        raise ValueError("test input codes are not unique")

    calibration_words: list[dict[str, str]] = []
    calibration_texts = set(test_texts)
    calibration_codes = set(test_codes)
    calibration_strata = [
        ("calibration-single-character", "full", {1: 20}),
        ("calibration-full-pinyin", "full", {2: 10, 3: 10, 4: 10}),
        ("calibration-pure-initials", "initials", {2: 5, 3: 5, 4: 5}),
        ("calibration-mixed-head-full", "mixed-head-full", {2: 5, 3: 5, 4: 5}),
        ("calibration-mixed-second-full", "mixed-second-full", {2: 5, 3: 5, 4: 5}),
        ("calibration-mixed-boundaries-full", "mixed-boundaries-full", {3: 3, 4: 2}),
    ]
    for index, (tag, form, counts) in enumerate(calibration_strata):
        append_stratum(
            calibration_words,
            by_length,
            tag,
            form,
            counts,
            calibration_texts,
            calibration_codes,
            index * 100,
        )
    if len(calibration_words) != 100:
        raise ValueError(f"expected exactly 100 calibration queries, got {len(calibration_words)}")
    return test_cases, calibration_words, {
        "lexical_strata": {tag: sum(counts.values()) for tag, _, counts in strata},
        "sentence_count": len(sentences),
        "user_example_count": len(USER_CASES),
        "calibration_strata": {tag: sum(counts.values()) for tag, _, counts in calibration_strata},
        "weight_frame_size_per_length": FRAME_SIZE_PER_LENGTH,
    }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pack", type=Path, default=Path("artifacts/yivacyime.yvp"))
    parser.add_argument("--sentences", type=Path, default=Path("tests/fixtures/decoder-sentences.json"))
    parser.add_argument("--out", type=Path, default=Path("tests/fixtures/decoder-1000.json"))
    parser.add_argument("--calibration-out", type=Path, default=Path("tests/fixtures/decoder-calibration-100.json"))
    parser.add_argument("--metadata", type=Path, default=Path("tests/fixtures/decoder-1000.metadata.json"))
    args = parser.parse_args()

    entries, pack_hash, row_count = read_pack(args.pack)
    test_cases, calibration_cases, counts = build_cases(entries, args.sentences)
    write_json(args.out, test_cases)
    write_json(args.calibration_out, calibration_cases)
    metadata = {
        "dataset": "Yivacy decoder 1000-query evaluation",
        "seed": SEED,
        "source": {
            "kind": "local packaged YVP lexicon plus the repository-authored 50 sentence fixture and five supplied user examples",
            "pack_file": args.pack.name,
            "pack_sha256": pack_hash,
            "dictionary_rows": row_count,
            "selection_frame": f"per text length, keep the {FRAME_SIZE_PER_LENGTH} highest-weight unique (text, pronunciation) rows, then sort by SHA-256 of seed and stratum identity",
            "eligibility": "1-4 Han characters, one non-empty authoritative syllable per character, and one distinct expected text and input code per generated query",
        },
        "selection": counts,
        "interpretation": "Lexicon-derived rows measure in-pack word recall and ranking; they are not a general user-accuracy estimate. The authored sentence and user-example strata must be reported separately. User targets are expected values only and are never added to the dictionary or filtered from evaluation.",
        "test": {
            "path": args.out.as_posix(),
            "count": len(test_cases),
            "sha256": sha256_file(args.out),
            "tag_counts": dict(sorted(Counter(case["tag"] for case in test_cases).items())),
        },
        "calibration": {
            "path": args.calibration_out.as_posix(),
            "count": len(calibration_cases),
            "sha256": sha256_file(args.calibration_out),
            "disjoint_expected_texts_from_test": True,
            "disjoint_input_codes_from_test": True,
            "tag_counts": dict(sorted(Counter(case["tag"] for case in calibration_cases).items())),
        },
    }
    write_json(args.metadata, metadata)
    print(json.dumps({"test": len(test_cases), "calibration": len(calibration_cases), "metadata": str(args.metadata)}, ensure_ascii=False))


if __name__ == "__main__":
    main()
