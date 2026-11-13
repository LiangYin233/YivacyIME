#!/usr/bin/env python3
"""Build a stratified decoder evaluation set from a local dictionary image.

The generated lexical rows measure recall/ranking on entries sampled from the
same image under test. They are not a general estimate of user typing accuracy.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import struct
from collections import Counter, defaultdict
from pathlib import Path
from typing import Any


SEED = "yivacy-decoder-1000-v1"
FRAME_SIZE_PER_LENGTH = 5000
IMAGE_HEADER_SIZE = 48
IMAGE_SECTION_ENTRY_SIZE = 12
IMAGE_SECTION_COUNT = 14
IMAGE_DATA_START = IMAGE_HEADER_SIZE + IMAGE_SECTION_ENTRY_SIZE * IMAGE_SECTION_COUNT
USER_CASES = [
    {"id": "user-kanyou", "tag": "user-example", "code": "kanyou", "expected": "堪忧"},
    {"id": "user-jianpin", "tag": "user-example", "code": "jianpin", "expected": "简拼"},
    {"id": "user-zmhuishi", "tag": "user-example", "code": "zmhuishi", "expected": "怎么回事"},
    {"id": "user-jianchazhegewt", "tag": "user-example", "code": "jianchazhegewt", "expected": "检查这个问题"},
    {"id": "user-tiaopin", "tag": "user-example", "code": "tiaopin", "expected": "调频"},
]


def read_image(image_path: Path) -> tuple[list[dict[str, Any]], int]:
    """Reads the YDI1 image: fixed header, 14 fixed-order sections, payloads."""
    data = image_path.read_bytes()
    if len(data) < IMAGE_DATA_START or data[:4] != b"YDI1":
        raise ValueError(f"not a supported dictionary image: {image_path}")
    if struct.unpack_from("<H", data, 4)[0] != 1:
        raise ValueError(f"unsupported dictionary image version: {image_path}")
    sections = []
    for index in range(IMAGE_SECTION_COUNT):
        offset, length, count = struct.unpack_from(
            "<III", data, IMAGE_HEADER_SIZE + index * IMAGE_SECTION_ENTRY_SIZE
        )
        if offset < IMAGE_DATA_START or offset + length > len(data):
            raise ValueError("invalid dictionary image section")
        sections.append((data[offset:offset + length], count))
    if (
        struct.unpack_from(
            "<III",
            data,
            IMAGE_HEADER_SIZE + (IMAGE_SECTION_COUNT - 1) * IMAGE_SECTION_ENTRY_SIZE,
        )[0]
        + len(sections[-1][0])
        != len(data)
    ):
        raise ValueError("dictionary image length does not match its sections")

    def values(index: int, kind: str) -> tuple[int, ...]:
        payload, count = sections[index]
        return struct.unpack(f"<{count}{kind}", payload)

    row_offsets = values(0, "I")
    reading_offsets = values(1, "I")
    reading_ids = values(2, "H")
    syllable_offsets = values(3, "I")
    syllable_pool = bytes(sections[4][0])
    text_offsets = values(8, "I")
    text_pool = bytes(sections[9][0])
    weights = values(10, "i")
    syllables = [
        syllable_pool[start:end].decode("ascii")
        for start, end in zip(syllable_offsets, syllable_offsets[1:])
    ]
    entries = []
    reading_count = struct.unpack_from("<I", data, 16)[0]
    for key, (start, end) in enumerate(zip(row_offsets, row_offsets[1:])):
        reading = [syllables[reading_ids[index]] for index in range(
            reading_offsets[key], reading_offsets[key + 1]
        )] if key < reading_count else []
        for row in range(start, end):
            entries.append({
                "text": text_pool[text_offsets[row]:text_offsets[row + 1]].decode("utf-8"),
                "syllables": reading, "weight": weights[row],
            })
    if len(entries) != struct.unpack_from("<I", data, 8)[0]:
        raise ValueError("dictionary image row count does not match its header")
    return entries, len(entries)


def read_source_digest(manifest_path: Path) -> str:
    """Returns the compiler-recorded digest of the sources that built the image."""
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    digest = manifest.get("source_digest")
    if not isinstance(digest, str) or not digest:
        raise ValueError(f"dictionary manifest has no source digest: {manifest_path}")
    return digest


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
                "increase FRAME_SIZE_PER_LENGTH or review source dictionary coverage"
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


def build_cases(
    entries: list[dict[str, Any]], sentences_path: Path,
    current_events_path: Path, sentence_calibration_path: Path,
) -> tuple[list[dict[str, Any]], list[dict[str, Any]], dict[str, Any]]:
    sentences = json.loads(sentences_path.read_text(encoding="utf-8"))
    if len(sentences) != 70:
        raise ValueError(f"expected 70 sentence fixture rows, got {len(sentences)}")
    sentence_calibration = json.loads(sentence_calibration_path.read_text(encoding="utf-8"))
    current_events = json.loads(current_events_path.read_text(encoding="utf-8"))
    topical = {split: current_events[split] for split in ("test", "calibration")}
    for case in sentences + sentence_calibration + topical["test"] + topical["calibration"]:
        if "source" in case:
            source = current_events["sources"][case["source"]]
            reading = case["reading"]
            if len(reading) != len(case["expected"]) or not all(
                syllable.isascii() and syllable.isalpha() and syllable.islower()
                for syllable in reading
            ):
                raise ValueError(f"invalid reviewed reading: {case['id']}")
            if source["kind"] not in case["tag"] or not is_han_text(case["expected"]):
                raise ValueError(f"invalid topical source or text: {case['id']}")

            if "stratum" not in case and case["code"] != "".join(reading):
                raise ValueError(f"sentence code does not match its reading: {case['id']}")

    def topical_words(
        split: str, tag: str, form: str, counts: dict[int, int],
    ) -> tuple[list[dict[str, Any]], dict[int, int]]:
        selected = []
        remaining = dict(counts)
        for case in topical[split]:
            if case["stratum"] != tag:
                continue
            remaining[len(case["expected"])] -= 1
            if remaining[len(case["expected"])] < 0 or case["code"] != pinyin_form(
                {"syllables": case["reading"]}, form
            ):
                raise ValueError(f"invalid topical stratum or code: {case['id']}")
            selected.append({key: value for key, value in case.items() if key != "stratum"})
        return selected, {length: count for length, count in remaining.items() if count}

    special = sentences + USER_CASES
    reserved = special + sentence_calibration + topical["test"] + topical["calibration"]
    test_texts = {case["expected"] for case in reserved}
    test_codes = {case["code"] for case in reserved}
    if len(test_texts) != len(reserved) or len(test_codes) != len(reserved):
        raise ValueError("sentence, user, and topical cases must have disjoint texts and codes")
    test_words: list[dict[str, Any]] = []
    by_length = rows_by_length(entries)
    strata = [
        ("single-character-full", "full", {1: 50}),
        ("full-pinyin-word", "full", {2: 100, 3: 85, 4: 70}),
        ("pure-initials", "initials", {2: 80, 3: 73, 4: 52}),
        ("mixed-head-full", "mixed-head-full", {2: 60, 3: 53, 4: 42}),
        ("mixed-second-full", "mixed-second-full", {2: 60, 3: 53, 4: 42}),
        ("mixed-boundaries-full", "mixed-boundaries-full", {3: 63, 4: 42}),
    ]
    for index, (tag, form, counts) in enumerate(strata):
        selected, remaining = topical_words("test", tag, form, counts)
        test_words.extend(selected)
        append_stratum(
            test_words,
            by_length,
            tag,
            form,
            remaining,
            test_texts,
            test_codes,
            index * 1000,
        )

    test_cases = test_words + sentences + USER_CASES
    if len(test_cases) != 1000:
        raise ValueError(f"expected exactly 1000 test queries, got {len(test_cases)}")
    if len({case["code"] for case in test_cases}) != len(test_cases):
        raise ValueError("test input codes are not unique")

    calibration_words: list[dict[str, Any]] = []
    calibration_texts = set(test_texts)
    calibration_codes = set(test_codes)
    calibration_strata = [
        ("calibration-single-character", "full", {1: 10}),
        ("calibration-full-pinyin", "full", {2: 10, 3: 12, 4: 12}),
        ("calibration-pure-initials", "initials", {2: 5, 3: 6, 4: 6}),
        ("calibration-mixed-head-full", "mixed-head-full", {2: 5, 3: 6, 4: 6}),
        ("calibration-mixed-second-full", "mixed-second-full", {2: 5, 3: 6, 4: 5}),
        ("calibration-mixed-boundaries-full", "mixed-boundaries-full", {3: 4, 4: 2}),
    ]
    for index, (tag, form, counts) in enumerate(calibration_strata):
        selected, remaining = topical_words("calibration", tag, form, counts)
        calibration_words.extend(selected)
        append_stratum(
            calibration_words,
            by_length,
            tag,
            form,
            remaining,
            calibration_texts,
            calibration_codes,
            index * 100,
        )
    if len(calibration_words) != 100:
        raise ValueError(f"expected exactly 100 calibration queries, got {len(calibration_words)}")
    for split, cases in (("test", test_words), ("calibration", calibration_words)):
        if len(topical[split]) != sum("source" in case for case in cases):
            raise ValueError(f"not all topical {split} words were assigned to a stratum")
    return test_cases, calibration_words, {
        "lexical_strata": {tag: sum(counts.values()) for tag, _, counts in strata},
        "sentence_count": len(sentences),
        "user_example_count": len(USER_CASES),
        "calibration_strata": {tag: sum(counts.values()) for tag, _, counts in calibration_strata},
        "weight_frame_size_per_length": FRAME_SIZE_PER_LENGTH,
        "current_events_test_words": len(topical["test"]),
        "current_events_calibration_words": len(topical["calibration"]),
        "lexicon_derived_test_words": len(test_words) - len(topical["test"]),
        "lexicon_derived_calibration_words": len(calibration_words) - len(topical["calibration"]),
    }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dictionary", type=Path, default=Path("build/dictionary.bin"))
    parser.add_argument("--manifest", type=Path, default=Path("build/manifest.json"))
    parser.add_argument("--sentences", type=Path, default=Path("tests/fixtures/decoder-sentences.json"))
    parser.add_argument("--current-events", type=Path, default=Path("tests/fixtures/decoder-current-events.json"))
    parser.add_argument("--sentence-calibration", type=Path, default=Path("tests/fixtures/decoder-sentence-calibration.json"))
    parser.add_argument("--out", type=Path, default=Path("tests/fixtures/decoder-1000.json"))
    parser.add_argument("--calibration-out", type=Path, default=Path("tests/fixtures/decoder-calibration-100.json"))
    parser.add_argument("--metadata", type=Path, default=Path("tests/fixtures/decoder-1000.metadata.json"))
    args = parser.parse_args()

    entries, row_count = read_image(args.dictionary)
    source_digest = read_source_digest(args.manifest)
    test_cases, calibration_cases, counts = build_cases(
        entries, args.sentences, args.current_events, args.sentence_calibration,
    )
    write_json(args.out, test_cases)
    write_json(args.calibration_out, calibration_cases)
    metadata = {
        "dataset": "Yivacy decoder 1000-query evaluation",
        "seed": SEED,
        "source": {
            "kind": "local compiled dictionary image, reviewed current news and hotpost terms, the 70 sentence fixture, and five supplied user examples",
            "dictionary_file": args.dictionary.name,
            "source_digest": source_digest,
            "dictionary_rows": row_count,
            "selection_frame": f"per text length, keep the {FRAME_SIZE_PER_LENGTH} highest-weight unique (text, pronunciation) rows, then sort by SHA-256 of seed and stratum identity",
            "eligibility": "1-4 Han characters, one non-empty authoritative syllable per character, and one distinct expected text and input code per generated query",
        },
        "current_events": {
            "path": args.current_events.as_posix(),
            "sha256": sha256_file(args.current_events),
            "as_of": json.loads(args.current_events.read_text(encoding="utf-8"))["as_of"],
            "case_source": "Each topical case's source key refers to the sources registry in this file; reading lists are manually reviewed syllables.",
        },
        "selection": counts,
        "interpretation": "Lexicon-derived rows measure in-dictionary word recall and ranking; they are not a general user-accuracy estimate. News, hotpost, authored-sentence, and user-example tags must be reported separately. Topical and user targets are retained regardless of dictionary coverage and are never added to the dictionary. This fixture refresh establishes a new baseline; reports using previous fixture hashes are not comparable.",
        "sentences": {
            "path": args.sentences.as_posix(),
            "count": 70,
            "sha256": sha256_file(args.sentences),
        },
        "sentence_calibration": {
            "path": args.sentence_calibration.as_posix(),
            "count": len(json.loads(args.sentence_calibration.read_text(encoding="utf-8"))),
            "sha256": sha256_file(args.sentence_calibration),
            "disjoint_expected_texts_from_test_and_calibration": True,
            "disjoint_input_codes_from_test_and_calibration": True,
        },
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
