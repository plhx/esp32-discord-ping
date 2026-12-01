#!/usr/bin/env python3
"""層の依存の向きを調べる。違反があれば一覧を出して失敗する。

使い方: python3 -I tools/check_layers.py
"""

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CORE = ROOT / "crates/discord-core/src"
FIRMWARE = ROOT / "firmware/src"

# (対象, 参照してはいけないパスの正規表現)
RULES = [
    # domain は自分の層と core / alloc だけを使う。
    (CORE / "domain", r"crate::(application|infra)\b|\b(serde|serde_json|serde_json_core|edge_ws|sha1|base64)::"),
    # application は domain だけに依存する。
    (CORE / "application", r"crate::infra\b|\b(serde|serde_json|serde_json_core|edge_ws|sha1|base64)::"),
    # infra はユースケースを呼ばない。
    (CORE / "infra", r"crate::application\b"),
    (FIRMWARE / "infra", r"crate::(presentation|diagnostics)\b|discord_core::application\b"),
    (FIRMWARE / "presentation", r"crate::diagnostics\b"),
]


def sources(directory: Path):
    yield from sorted(directory.rglob("*.rs"))
    module = directory.with_suffix(".rs")
    if module.exists():
        yield module


def main() -> None:
    violations = []
    for directory, forbidden in RULES:
        if not directory.is_dir():
            sys.exit(f"error: {directory.relative_to(ROOT)} がありません")
        for path in sources(directory):
            # テストは規約上、ほかの層の定数などを使わないので、全体を調べる。
            for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
                if line.lstrip().startswith("//"):
                    continue
                if re.search(forbidden, line):
                    violations.append(f"{path.relative_to(ROOT)}:{number}: {line.strip()}")
    for path in sorted(ROOT.glob("crates/*/src/**/mod.rs")) + sorted(FIRMWARE.rglob("mod.rs")):
        violations.append(f"{path.relative_to(ROOT)}: mod.rs は使わない")

    if violations:
        print("\n".join(violations))
        sys.exit(1)
    print("層の依存に違反はありません")


if __name__ == "__main__":
    main()
