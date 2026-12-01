use crate::domain::models::interaction::InteractionReply;
use core::fmt::Debug;

/// Interaction への返信を、送信を待たずに依頼する。
pub trait IReplyQueueRepository {
    type Error: Debug;

    /// `reply` は受信バッファを借用しているので、後で使う値は実装がコピーする。
    /// `received_ms` は Interaction を受け取った時刻 (単調増加するミリ秒)。
    fn send(&mut self, reply: &InteractionReply<'_>, received_ms: u64) -> Result<(), Self::Error>;
}
