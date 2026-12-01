//! 依頼された返信を期限内に送る。
//!
//! 接続は必要になったときに作り、[`IDLE_LIMIT`] のあいだ再利用する。
//! 使わない接続は閉じてメモリを空ける。

use crate::infra::discord::reply_client;
use crate::infra::repositories::reply_queue::ChannelReplyQueueRepository;
use crate::infra::repositories::reply_queue::QueuedReply;
use discord_core::domain::models::interaction::REPLY_DEADLINE_MS;
use discord_core::infra::http::Response;
use embassy_net::Stack;
use embassy_time::{Duration, with_timeout};
use log::{info, warn};
use mbedtls_rs::{Certificate, TlsReference};

const REPLY_DEADLINE: Duration = Duration::from_millis(REPLY_DEADLINE_MS);
/// 新しい接続で応答を待つ時間。
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(5);
/// 再利用する接続は切れていることがあるので、早めに見切って作り直す。
const RESPONSE_TIMEOUT_REUSED: Duration = Duration::from_secs(1);
const IDLE_LIMIT: Duration = Duration::from_secs(60);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);

fn is_expired(reply: &QueuedReply) -> bool {
    let expired = reply.received.elapsed() >= REPLY_DEADLINE;
    if expired {
        warn!(
            "reply: dropped, {}ms passed since the interaction",
            reply.received.elapsed().as_millis()
        );
    }
    expired
}

fn log_response(response: Response, reply: &QueuedReply, reused: bool) {
    let elapsed = reply.received.elapsed().as_millis();
    let connection = if reused { "reused" } else { "new" };
    if response.status == 204 {
        info!("reply: sent, {elapsed}ms after receipt, {connection} connection");
    } else {
        warn!(
            "reply: rejected, status={} code={:?}, {elapsed}ms after receipt, {connection} connection",
            response.status, response.error_code
        );
    }
    info!(
        "reply: heap used={} peak={}",
        esp_alloc::HEAP.used(),
        esp_alloc::HEAP.stats().max_usage
    );
}

/// 依頼された返信を送る。
#[embassy_executor::task]
pub async fn reply_task(
    tls_reference: TlsReference<'static>,
    stack: Stack<'static>,
    roots: Certificate<'static>,
) -> ! {
    let (tcp, buffers) = reply_client::take_buffers();
    // 再利用した接続で失敗し、新しい接続でやり直す返信。
    let mut retry = None;

    loop {
        let mut reply = match retry.take() {
            Some(reply) => reply,
            None => ChannelReplyQueueRepository::receive().await,
        };
        if is_expired(&reply) {
            continue;
        }

        let mut session = match reply_client::connect(tls_reference, stack, &roots, &mut *tcp).await
        {
            Ok(session) => session,
            Err(error) => {
                warn!("reply: connection failed: {error:?}");
                continue;
            }
        };
        let mut reused = false;

        loop {
            if is_expired(&reply) {
                break;
            }
            let limit = if reused {
                RESPONSE_TIMEOUT_REUSED
            } else {
                RESPONSE_TIMEOUT
            };
            match reply_client::post(&mut session, &reply, buffers, limit).await {
                Ok(response) => {
                    log_response(response, &reply, reused);
                    if !response.reusable {
                        break;
                    }
                }
                Err(error) => {
                    warn!("reply: request failed: {error:?}, reused={reused}");
                    // 届いていた場合の二重の返信は、Discord が拒否する。
                    if reused {
                        retry = Some(reply);
                    }
                    break;
                }
            }

            reply = match with_timeout(IDLE_LIMIT, ChannelReplyQueueRepository::receive()).await {
                Ok(next) => next,
                Err(_) => {
                    info!("reply: closing the idle connection");
                    break;
                }
            };
            reused = true;
        }

        let _ = with_timeout(CLOSE_TIMEOUT, session.close()).await;
    }
}
