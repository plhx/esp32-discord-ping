//! Discord の Bot のうち、I/O を持たない部分。Mac でテストできる。
//!
//! - [`domain`]: Bot の規則。Gateway のセッション、コマンドへの応答、Identify の回数制限。
//! - [`application`][]: ユースケース。ドメインの規則と、保存や送信のインターフェースをつなぐ。
//! - [`infra`][]: 通信と保存の形式。JSON、WebSocket、HTTP、保存データの変換。

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod application;
pub mod domain;
pub mod infra;
