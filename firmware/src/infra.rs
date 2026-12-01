//! 通信、保存、ハードウェアの実装。Bot の規則は持たない。

pub(crate) mod backoff;
pub mod board;
pub mod clock;
pub mod config;
pub mod discord;
pub mod network;
pub mod repositories;
pub mod tls;
pub mod watchdog;
