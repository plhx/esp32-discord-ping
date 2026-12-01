//! 返信を送るタスクへのキュー。

use alloc::string::String;
use discord_core::domain::models::interaction::InteractionReply;
use discord_core::domain::repositories::reply_queue::IReplyQueueRepository;
use discord_core::infra::discord::interaction_codec;
use discord_core::infra::encode::EncodeError;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_time::Instant;

const PATH_BUFFER: usize = 512;

/// 送る返信。受信バッファは次の受信で上書きされるので、必要な値はコピーして持つ。
pub struct QueuedReply {
    /// token を含むので、ログに出さないこと。
    pub path: String,
    pub content: &'static str,
    /// Interaction を受け取った時刻。返信の期限はここから数える。
    pub received: Instant,
}

static QUEUE: Channel<CriticalSectionRawMutex, QueuedReply, 2> = Channel::new();

#[derive(Debug, Clone, Copy)]
pub enum ReplyQueueError {
    Encode(#[allow(dead_code, reason = "Debug でログに出す")] EncodeError),
    /// 返信が滞っている。
    QueueFull,
}

pub struct ChannelReplyQueueRepository;

impl ChannelReplyQueueRepository {
    /// 次の返信を待つ。
    pub async fn receive() -> QueuedReply {
        QUEUE.receive().await
    }
}

impl IReplyQueueRepository for ChannelReplyQueueRepository {
    type Error = ReplyQueueError;

    fn send(&mut self, reply: &InteractionReply<'_>, received_ms: u64) -> Result<(), Self::Error> {
        let mut buffer = [0; PATH_BUFFER];
        let path = interaction_codec::callback_path(reply, &mut buffer)
            .map_err(ReplyQueueError::Encode)?;
        QUEUE
            .try_send(QueuedReply {
                path: String::from(path),
                content: reply.content,
                received: Instant::from_millis(received_ms),
            })
            .map_err(|_| ReplyQueueError::QueueFull)
    }
}
