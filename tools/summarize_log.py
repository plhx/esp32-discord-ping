#!/usr/bin/env python3
"""`espflash monitor` のログから、長時間試験の結果を集計する。

使い方: python3 -I tools/summarize_log.py <ログファイル>
"""

import collections
import re
import sys

ANSI = re.compile(r"\x1b\[[0-9;]*m")
ALIVE = re.compile(
    r"alive: uptime=(\d+)s, unix=(?:Some\((\d+)\)|None).*peak=(\d+) free=(\d+)"
)
# ファームウェアは10秒ごとに記録する。これより空いたら、記録か実行が途切れている。
GAP_SECONDS_MAX = 25


def main() -> None:
    if len(sys.argv) != 2:
        sys.exit(__doc__)

    counts = collections.Counter()
    warnings = collections.Counter()
    resets = []
    replies = []
    gaps = []
    first_unix = last_unix = None
    free_min = peak_max = None
    uptime_max = 0

    patterns = {
        "READY": "gateway: READY",
        "RESUMED": "gateway: RESUMED",
        "Heartbeat 送信": "gateway: sent Heartbeat",
        # ACK は内容をログに出さないので、受信サイズ (36 バイト) で数える。
        "Heartbeat ACK (推定)": "gateway: received 36 bytes",
        "Wi-Fi 接続": "wifi: connected",
        "パニック": "==== PANIC ====",
    }

    with open(sys.argv[1], encoding="utf-8", errors="replace") as file:
        for raw in file:
            line = ANSI.sub("", raw).rstrip()
            for name, text in patterns.items():
                if text in line:
                    counts[name] += 1
            if match := re.search(r"boot: reset reason=(.+)", line):
                resets.append(match.group(1))
            if match := re.search(r"reply: sent, (\d+)ms", line):
                replies.append(int(match.group(1)))
            if match := re.search(r"(?:WARN|ERROR) - (.+)", line):
                # 数値だけが違う行はまとめる。
                warnings[re.sub(r"\d+", "N", match.group(1))] += 1
            if match := ALIVE.search(line):
                uptime = int(match.group(1))
                uptime_max = max(uptime_max, uptime)
                peak, free = int(match.group(3)), int(match.group(4))
                peak_max = peak if peak_max is None else max(peak_max, peak)
                free_min = free if free_min is None else min(free_min, free)
                if match.group(2):
                    unix = int(match.group(2))
                    if last_unix is not None and unix - last_unix > GAP_SECONDS_MAX:
                        gaps.append(unix - last_unix)
                    first_unix = first_unix or unix
                    last_unix = unix

    if first_unix is None:
        sys.exit("時刻を含む稼働記録がありません")

    print(f"記録の期間: {(last_unix - first_unix) / 3600:.2f} 時間")
    print(f"再起動なしの稼働時間 (最長): {uptime_max / 3600:.2f} 時間")
    print(f"起動: {len(resets)} 回 {dict(collections.Counter(resets))}")
    for name in patterns:
        print(f"{name}: {counts[name]}")
    print(f"ヒープ: 空きの最小 {free_min}, 使用量の最大 {peak_max}")
    if replies:
        print(f"返信: {len(replies)} 回, {min(replies)}〜{max(replies)}ms")
    print(f"{GAP_SECONDS_MAX} 秒を超える記録の空き: {len(gaps)} 回 {gaps[:10]}")
    print("警告とエラー:")
    for text, count in warnings.most_common():
        print(f"  {count:5} {text}")


if __name__ == "__main__":
    main()
