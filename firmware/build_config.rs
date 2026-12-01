//! `../config.toml` を読み込み、ファームウェアに埋め込む定数を生成する。
//!
//! 秘密情報を扱うので、エラーメッセージに値やファイルの内容を含めないこと。
//! `toml` のエラー表示は該当行をそのまま含むため、使わない。

use serde::Deserialize;
use std::{env, fs, path::PathBuf};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    wifi: Wifi,
    discord: Discord,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Wifi {
    ssid: String,
    password: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Discord {
    bot_token: String,
    application_id: String,
    // `/ping` を登録する Mac 側の作業で使う。ファームウェアには埋め込まない。
    guild_id: String,
}

pub fn generate() {
    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let path = manifest_dir.join("../config.toml");
    println!("cargo:rerun-if-changed={}", path.display());

    let text = fs::read_to_string(&path).unwrap_or_else(|_| {
        panic!("config.toml を読めません。config.example.toml をコピーして作成してください")
    });

    let config: Config = toml::from_str(&text).unwrap_or_else(|error| {
        let line = error
            .span()
            .map(|span| text[..span.start].matches('\n').count() + 1);
        match line {
            Some(line) => panic!(
                "config.toml の {line} 行目付近を解析できません。config.example.toml と形式を比べてください"
            ),
            None => panic!(
                "config.toml を解析できません。config.example.toml と形式を比べてください"
            ),
        }
    });

    require_length("wifi.ssid", &config.wifi.ssid, 1, 32);
    // 空文字はパスワードのないアクセスポイントを表す。
    require_length("wifi.password", &config.wifi.password, 0, 64);
    require_length("discord.bot_token", &config.discord.bot_token, 1, 256);
    require_id("discord.application_id", &config.discord.application_id);
    if !config.discord.guild_id.is_empty() {
        require_id("discord.guild_id", &config.discord.guild_id);
    }

    // `{:?}` は文字列をエスケープ済みの Rust リテラルとして出力する。
    let source = format!(
        "pub const WIFI_SSID: &str = {:?};\n\
         pub const WIFI_PASSWORD: &str = {:?};\n\
         pub const DISCORD_BOT_TOKEN: &str = {:?};\n\
         pub const DISCORD_APPLICATION_ID: &str = {:?};\n",
        config.wifi.ssid,
        config.wifi.password,
        config.discord.bot_token,
        config.discord.application_id,
    );

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    fs::write(out_dir.join("config.rs"), source).expect("config.rs を書き込めません");
}

fn require_length(name: &str, value: &str, min: usize, max: usize) {
    assert!(
        (min..=max).contains(&value.len()),
        "config.toml の {name} は {min}〜{max} バイトで指定してください"
    );
}

fn require_id(name: &str, value: &str) {
    assert!(!value.is_empty(), "config.toml の {name} が未入力です");
    assert!(
        value.bytes().all(|byte| byte.is_ascii_digit()),
        "config.toml の {name} に数字以外の文字 (空白を含む) があります"
    );
}
