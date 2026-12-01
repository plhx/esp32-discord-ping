//! 通信と保存の形式。バイト列や JSON と、`domain` の型を相互に変換する。I/O は行わない。

pub mod discord;
pub mod encode;
pub mod http;
pub mod persistence;
pub mod websocket;
