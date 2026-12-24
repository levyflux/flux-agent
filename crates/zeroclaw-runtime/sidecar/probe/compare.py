"""Compare probe results: print every field where two runs differ.

    python compare.py <base run> <other run> [<other run> ...]
"""
import json
import sys
from pathlib import Path

OUT = Path(__file__).resolve().parent / "out"


def flatten(value, prefix=""):
    if isinstance(value, dict):
        for key, item in value.items():
            yield from flatten(item, f"{prefix}.{key}" if prefix else key)
    elif isinstance(value, list):
        if all(not isinstance(v, (dict, list)) for v in value):
            yield prefix, value
        else:
            for index, item in enumerate(value):
                yield from flatten(item, f"{prefix}[{index}]")
    else:
        yield prefix, value


def load(name):
    data = json.loads((OUT / f"{name}.json").read_text())
    return dict(flatten(data))


def show(value, limit=110):
    text = json.dumps(value, ensure_ascii=False)
    return text if len(text) <= limit else text[: limit - 3] + "..."


def main():
    base_name, other_names = sys.argv[1], sys.argv[2:]
    base = load(base_name)
    for other_name in other_names:
        other = load(other_name)
        keys = sorted(set(base) | set(other))
        diffs = [k for k in keys if base.get(k, "<absent>") != other.get(k, "<absent>")]
        print(f"\n=== {other_name} vs {base_name}: {len(diffs)} differing fields ===")
        for key in diffs:
            print(f"{key}\n    {base_name:28s} {show(base.get(key, '<absent>'))}\n    {other_name:28s} {show(other.get(key, '<absent>'))}")


if __name__ == "__main__":
    main()
