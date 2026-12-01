//! ESP32 向けのファームウェア。Bot の規則とユースケースは `discord-core` にある。
//!
//! - [`infra`][]: 通信、保存、ハードウェア。
//! - [`presentation`][]: タスク。受け取った出来事をユースケースに渡し、流れを制御する。
//!
//! 層の組み立ては `src/bin/main.rs` で行う。

#![no_std]

extern crate alloc;

#[cfg(feature = "tls-probe")]
pub mod diagnostics;
pub mod infra;
pub mod presentation;
