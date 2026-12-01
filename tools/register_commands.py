#!/usr/bin/env python3
"""テスト用サーバーに `/ping` を登録する。Python 3.11 以降が必要。

`config.toml` を読み込む。トークン、ID、それらを含む URL は表示しない。
1件ずつ作成する API を使うので、ほかのコマンドは置き換えない。
"""

import json
import sys
import tomllib
import urllib.error
import urllib.request
from pathlib import Path

CONFIG = Path(__file__).resolve().parent.parent / "config.toml"
# Discord が指定する形式。利用者やプロジェクトを特定する情報は入れない。
USER_AGENT = "DiscordBot (https://example.invalid, 0.1)"
COMMAND = {"name": "ping", "type": 1, "description": "pong を返します"}


def fail(message: str) -> None:
    sys.exit(f"error: {message}")


def load_settings() -> tuple[str, str, str]:
    try:
        with CONFIG.open("rb") as file:
            discord = tomllib.load(file)["discord"]
        token = discord["bot_token"]
        application_id = discord["application_id"]
        guild_id = discord["guild_id"]
    except OSError:
        fail("config.toml を読めません")
    except (tomllib.TOMLDecodeError, KeyError, TypeError):
        # 例外の内容には値が含まれることがあるので表示しない。
        fail("config.toml の形式を config.example.toml と比べてください")

    if not (isinstance(token, str) and token.isascii() and token.isprintable() and token):
        fail("discord.bot_token を確認してください")
    for name, value in (("application_id", application_id), ("guild_id", guild_id)):
        if not (isinstance(value, str) and value.isascii() and value.isdigit()):
            fail(f"discord.{name} は数字だけの文字列で指定してください")
    return token, application_id, guild_id


class NoRedirect(urllib.request.HTTPRedirectHandler):
    """転送先にトークンを送らないよう、リダイレクトに従わない。"""

    def redirect_request(self, *args, **kwargs):
        return None


def main() -> None:
    token, application_id, guild_id = load_settings()
    request = urllib.request.Request(
        f"https://discord.com/api/v10/applications/{application_id}/guilds/{guild_id}/commands",
        data=json.dumps(COMMAND).encode(),
        method="POST",
        headers={
            "Authorization": f"Bot {token}",
            "Content-Type": "application/json",
            "User-Agent": USER_AGENT,
        },
    )

    try:
        with urllib.request.build_opener(NoRedirect).open(request, timeout=20) as response:
            status = response.status
    except urllib.error.HTTPError as error:
        try:
            body = json.load(error)
            detail = f"code={int(body['code'])}, message={str(body['message'])[:200]}"
        except (ValueError, KeyError, TypeError):
            detail = "応答の本文を解析できません"
        fail(f"HTTP {error.code}: {detail}")
    except (urllib.error.URLError, TimeoutError) as error:
        fail(f"通信に失敗しました ({type(error).__name__})")

    action = {201: "作成", 200: "更新"}.get(status, "登録")
    print(f"/{COMMAND['name']} を{action}しました (HTTP {status})")


if __name__ == "__main__":
    main()
