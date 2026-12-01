//! Interaction への返信を送る HTTPS の接続。
//!
//! 返信先のパスには token が含まれる。パス、要求、応答の本文はログに出さない。
//! 返信は認証ヘッダーなしで送る (Bot のトークンは送らない)。

use crate::infra::discord::USER_AGENT;
use crate::infra::repositories::reply_queue::QueuedReply;
use crate::infra::tls;
use discord_core::infra::discord::interaction_codec;
use discord_core::infra::encode::EncodeError;
use discord_core::infra::http::{self, Response};
use embassy_net::dns::DnsQueryType;
use embassy_net::tcp::TcpSocket;
use embassy_net::{IpEndpoint, Stack};
use embassy_time::{Duration, with_timeout};
use embedded_io_async::{Read, Write};
use mbedtls_rs::{Certificate, Session, SessionError, TlsReference};
use static_cell::StaticCell;

const HOST: &str = "discord.com";
const SERVER_NAME: &core::ffi::CStr = c"discord.com";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);

const BODY_BUFFER: usize = 128;
const REQUEST_BUFFER: usize = 1024;
/// 応答はヘッダーがほとんどを占める。
const RESPONSE_BUFFER: usize = 4096;
const TCP_RX: usize = 4096;
const TCP_TX: usize = 2048;

pub struct TcpBuffers {
    rx: [u8; TCP_RX],
    tx: [u8; TCP_TX],
}

pub struct HttpBuffers {
    request: [u8; REQUEST_BUFFER],
    response: [u8; RESPONSE_BUFFER],
}

#[derive(Debug)]
#[allow(dead_code, reason = "値は Debug でログに出す")]
pub enum ReplyError {
    Closed,
    Dns,
    Encode(EncodeError),
    Http(http::HttpError),
    ResponseTooLarge,
    Tcp,
    Timeout,
    Tls(SessionError),
}

impl From<SessionError> for ReplyError {
    fn from(error: SessionError) -> Self {
        Self::Tls(error)
    }
}

impl From<http::HttpError> for ReplyError {
    fn from(error: http::HttpError) -> Self {
        Self::Http(error)
    }
}

/// 静的なバッファを確保する。呼び出しは一度だけ。
pub fn take_buffers() -> (&'static mut TcpBuffers, &'static mut HttpBuffers) {
    static TCP: StaticCell<TcpBuffers> = StaticCell::new();
    static HTTP: StaticCell<HttpBuffers> = StaticCell::new();
    (
        TCP.init_with(|| TcpBuffers {
            rx: [0; TCP_RX],
            tx: [0; TCP_TX],
        }),
        HTTP.init_with(|| HttpBuffers {
            request: [0; REQUEST_BUFFER],
            response: [0; RESPONSE_BUFFER],
        }),
    )
}

pub async fn connect<'a>(
    tls_reference: TlsReference<'a>,
    stack: Stack<'a>,
    roots: &Certificate<'a>,
    buffers: &'a mut TcpBuffers,
) -> Result<Session<'a, TcpSocket<'a>>, ReplyError> {
    let operation = async {
        let addresses = stack
            .dns_query(HOST, DnsQueryType::A)
            .await
            .map_err(|_| ReplyError::Dns)?;
        let address = *addresses.first().ok_or(ReplyError::Dns)?;

        let mut socket = TcpSocket::new(stack, &mut buffers.rx, &mut buffers.tx);
        socket
            .connect(IpEndpoint::new(address, 443))
            .await
            .map_err(|_| ReplyError::Tcp)?;

        let config = tls::client_config(roots, SERVER_NAME);
        let mut session = Session::new(tls_reference, socket, &config)?;
        session.connect().await?;
        Ok(session)
    };
    with_timeout(CONNECT_TIMEOUT, operation)
        .await
        .map_err(|_| ReplyError::Timeout)?
}

/// 返信を送って応答を読む。失敗したら、この接続は捨てること。
pub async fn post(
    session: &mut Session<'_, TcpSocket<'_>>,
    reply: &QueuedReply,
    buffers: &mut HttpBuffers,
    limit: Duration,
) -> Result<Response, ReplyError> {
    let mut body = [0; BODY_BUFFER];
    let body = interaction_codec::message_response(reply.content, &mut body)
        .map_err(ReplyError::Encode)?;
    let request = http::post_json(HOST, &reply.path, USER_AGENT, body, &mut buffers.request)?;
    let response = &mut buffers.response;

    let operation = async {
        session.write_all(request).await?;
        session.flush().await?;

        let mut length = 0;
        loop {
            if let Some(parsed) = http::parse_response(&response[..length])? {
                return Ok(parsed);
            }
            if length == response.len() {
                return Err(ReplyError::ResponseTooLarge);
            }
            let read = Read::read(session, &mut response[length..]).await?;
            if read == 0 {
                return Err(ReplyError::Closed);
            }
            length += read;
        }
    };
    // 時間切れで中断した接続は再利用しない。
    with_timeout(limit, operation)
        .await
        .map_err(|_| ReplyError::Timeout)?
}
