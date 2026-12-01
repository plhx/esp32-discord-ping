//! Discord との通信。

pub mod gateway_connection;
pub mod reply_client;

/// Discord が指定する形式。利用者やプロジェクトを特定する情報は入れない。
const USER_AGENT: &str = "DiscordBot (https://example.invalid, 0.1)";
