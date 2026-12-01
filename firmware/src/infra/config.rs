//! `build.rs` が `config.toml` から生成した定数。値をログに出さないこと。

include!(concat!(env!("OUT_DIR"), "/config.rs"));
