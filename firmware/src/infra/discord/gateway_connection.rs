//! Discord の Gateway への WebSocket 接続1本分の通信。
//!
//! セッションの判断は [`Gateway`] が行い、受け取ったイベントは [`IGatewayEventHandler`] に渡す。
//! ここは I/O だけを担当する。ログに受信内容、トークン、ID を出さないこと。
//!
//! 読み取りは Heartbeat の期限と `select` で待つ。TLS の読み取り側は Future を
//! 破棄しても安全だが、書き込みは安全でないので `select` の中で行わない。

use crate::infra::config::DISCORD_BOT_TOKEN;
use crate::infra::discord::USER_AGENT;
use crate::infra::tls;
use alloc::ffi::CString;
use alloc::string::String;
use core::fmt;
use discord_core::domain::models::gateway::Command;
use discord_core::domain::models::gateway::Event;
use discord_core::domain::models::gateway::Gateway;
use discord_core::domain::models::gateway::Output;
use discord_core::domain::models::gateway::ProtocolError;
use discord_core::domain::models::gateway::ReconnectReason;
use discord_core::domain::models::gateway::Target;
use discord_core::infra::discord::gateway_codec;
use discord_core::infra::encode::EncodeError;
use discord_core::infra::websocket::{self as ws, HEADER_LEN_MAX, Key, Message, Receiver};
use embassy_futures::select::{Either, select};
use embassy_net::dns::DnsQueryType;
use embassy_net::tcp::{self, TcpReader, TcpSocket, TcpWriter};
use embassy_net::{IpEndpoint, Stack};
use embassy_time::{Duration, Instant, Timer, with_timeout};
use embedded_io_async::{ErrorType, Read, Write};
use esp_hal::rng::Rng;
use log::info;
use mbedtls_rs::{Certificate, Session, SessionError, Split, TlsReference};
use static_cell::StaticCell;

const HOST: &str = "gateway.discord.gg";
const PATH: &str = "/?v=10&encoding=json";

/// 受信する1メッセージ (フレームのヘッダーを含む) の上限。
pub const RECEIVE_BUFFER: usize = 8 * 1024;
/// 送る JSON の上限。Identify が最も長い。
const JSON_BUFFER: usize = 1024;
const FRAME_BUFFER: usize = JSON_BUFFER + HEADER_LEN_MAX;
const TCP_RX: usize = 4096;
const TCP_TX: usize = 2048;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
type ReceiveBuffer = &'static mut [u8; RECEIVE_BUFFER];

struct Transport<'a>(TcpSocket<'a>);

impl ErrorType for Transport<'_> {
    type Error = tcp::Error;
}

impl Read for Transport<'_> {
    async fn read(&mut self, buffer: &mut [u8]) -> Result<usize, Self::Error> {
        self.0.read(buffer).await
    }
}

impl Write for Transport<'_> {
    async fn write(&mut self, data: &[u8]) -> Result<usize, Self::Error> {
        self.0.write(data).await
    }

    async fn flush(&mut self) -> Result<(), Self::Error> {
        self.0.flush().await
    }
}

impl<'a> Split for Transport<'a> {
    type Read<'b>
        = TcpReader<'b>
    where
        Self: 'b;
    type Write<'b>
        = TcpWriter<'b>
    where
        Self: 'b;

    fn split(&mut self) -> (Self::Read<'_>, Self::Write<'_>) {
        self.0.split()
    }
}

#[derive(Debug)]
#[allow(dead_code, reason = "値は Debug でログに出す")]
pub enum GatewayError {
    /// TCP または TLS が閉じられた。
    Closed,
    Dns,
    Encode(EncodeError),
    /// 呼び出し側がネットワークの切断を検出して、接続を捨てた。
    NetworkDown,
    Protocol(ProtocolError),
    Tcp,
    Timeout(&'static str),
    Tls(SessionError),
    WebSocket(ws::WebSocketError),
}

impl GatewayError {
    /// 受信バッファに収まらないメッセージがあった。
    pub fn is_message_too_large(&self) -> bool {
        matches!(
            self,
            Self::WebSocket(ws::WebSocketError::MessageTooLarge(_))
        )
    }
}

impl fmt::Display for GatewayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tls(error) => write!(f, "tls: {error}"),
            other => write!(f, "{other:?}"),
        }
    }
}

impl From<SessionError> for GatewayError {
    fn from(error: SessionError) -> Self {
        Self::Tls(error)
    }
}

impl From<ws::WebSocketError> for GatewayError {
    fn from(error: ws::WebSocketError) -> Self {
        Self::WebSocket(error)
    }
}

impl From<ProtocolError> for GatewayError {
    fn from(error: ProtocolError) -> Self {
        Self::Protocol(error)
    }
}

impl From<EncodeError> for GatewayError {
    fn from(error: EncodeError) -> Self {
        Self::Encode(error)
    }
}

/// 正常な手順で終わった接続。
pub enum End {
    /// サーバーが Close フレームを送った。
    ClosedByServer(Option<u16>),
    /// こちらから閉じてつなぎ直す。
    Reconnect(ReconnectReason),
}

struct SendBuffers {
    json: [u8; JSON_BUFFER],
    frame: [u8; FRAME_BUFFER],
}

struct Buffers {
    tcp_rx: [u8; TCP_RX],
    tcp_tx: [u8; TCP_TX],
    send: SendBuffers,
}

/// 接続で起きた出来事の受け取り先。
pub trait IGatewayEventHandler {
    /// `event` は受信バッファを借用している。`received` はそのメッセージを受け取った時刻。
    /// 受信と Heartbeat を止めないように、待たずに戻ること。
    fn handle(&mut self, event: Event<'_>, received: Instant);
}

fn now_ms() -> u64 {
    Instant::now().as_millis()
}

/// フレームを最後まで送る。途中で中断しないこと (時間切れの後は接続を捨てる)。
async fn send_frame<W>(writer: &mut W, frame: &[u8]) -> Result<(), GatewayError>
where
    W: Write<Error = SessionError>,
{
    let operation = async {
        writer.write_all(frame).await?;
        writer.flush().await
    };
    with_timeout(WRITE_TIMEOUT, operation)
        .await
        .map_err(|_| GatewayError::Timeout("write"))??;
    Ok(())
}

async fn send_command<W>(
    writer: &mut W,
    gateway: &Gateway,
    command: Command,
    buffers: &mut SendBuffers,
) -> Result<(), GatewayError>
where
    W: Write<Error = SessionError>,
{
    let outbound = gateway.outbound(command).ok_or(EncodeError::InvalidValue)?;
    let json = gateway_codec::encode(outbound, DISCORD_BOT_TOKEN, &mut buffers.json)?;
    let frame = ws::text_frame(json, Rng::new().random(), &mut buffers.frame)?;
    send_frame(writer, frame).await?;
    info!("gateway: sent {command:?}");
    Ok(())
}

/// 接続に使うバッファ。接続をまたいで使い回す。
pub struct GatewayConnection {
    receiver: Receiver<ReceiveBuffer>,
    buffers: &'static mut Buffers,
}

impl GatewayConnection {
    /// 静的なバッファを確保する。呼び出しは一度だけ。
    pub fn take() -> Self {
        static RECEIVE: StaticCell<[u8; RECEIVE_BUFFER]> = StaticCell::new();
        static BUFFERS: StaticCell<Buffers> = StaticCell::new();

        Self {
            receiver: Receiver::new(RECEIVE.init_with(|| [0; RECEIVE_BUFFER])),
            buffers: BUFFERS.init_with(|| Buffers {
                tcp_rx: [0; TCP_RX],
                tcp_tx: [0; TCP_TX],
                send: SendBuffers {
                    json: [0; JSON_BUFFER],
                    frame: [0; FRAME_BUFFER],
                },
            }),
        }
    }

    /// `gateway` が指定する接続先につなぎ、接続が終わるまで通信する。
    ///
    /// 接続ごと捨てる場合は、この Future をいつ破棄してもよい。
    pub async fn run<H: IGatewayEventHandler>(
        &mut self,
        tls_reference: TlsReference<'_>,
        stack: Stack<'_>,
        roots: &Certificate<'_>,
        gateway: &mut Gateway,
        handler: &mut H,
    ) -> Result<End, GatewayError> {
        run_connection(
            tls_reference,
            stack,
            roots,
            gateway,
            &mut self.receiver,
            self.buffers,
            handler,
        )
        .await
    }
}

/// 受信とタイマーを処理し続ける。接続が終わるまで戻らない。
async fn converse<R, W, H>(
    reader: &mut R,
    writer: &mut W,
    gateway: &mut Gateway,
    receiver: &mut Receiver<ReceiveBuffer>,
    buffers: &mut SendBuffers,
    handler: &mut H,
) -> Result<End, GatewayError>
where
    R: Read<Error = SessionError>,
    W: Write<Error = SessionError>,
    H: IGatewayEventHandler,
{
    loop {
        // 受信済みのメッセージをすべて処理する。
        while let Some(message) = receiver.next_message()? {
            match message {
                Message::Text(text) => {
                    // 返信の期限は、受け取った時点から数える。
                    let received = Instant::now();
                    info!("gateway: received {} bytes", text.len());
                    let message = gateway_codec::decode(text)?;
                    match gateway.receive(message, now_ms(), Rng::new().random())? {
                        Output::Nothing => {}
                        Output::Send(command) => {
                            send_command(writer, gateway, command, buffers).await?;
                        }
                        Output::Reconnect(reason) => return Ok(End::Reconnect(reason)),
                        Output::Event(event) => handler.handle(event, received),
                    }
                }
                Message::Ping(payload) => {
                    let frame = ws::pong_frame(payload, Rng::new().random(), &mut buffers.frame)?;
                    send_frame(writer, frame).await?;
                }
                Message::Pong => {}
                Message::Close { code } => return Ok(End::ClosedByServer(code)),
            }
        }

        match gateway.poll(now_ms()) {
            Output::Send(command) => {
                send_command(writer, gateway, command, buffers).await?;
            }
            Output::Reconnect(reason) => return Ok(End::Reconnect(reason)),
            Output::Nothing | Output::Event(_) => {}
        }
        // 接続中は必ず期限がある。
        let Some(deadline) = gateway.deadline() else {
            return Err(GatewayError::Closed);
        };

        // 破棄されうるのは読み取りだけ。受信途中の状態は TLS とバッファに残る。
        let read = reader.read(receiver.spare());
        match select(read, Timer::at(Instant::from_millis(deadline))).await {
            Either::First(Ok(0)) => return Err(GatewayError::Closed),
            Either::First(Ok(length)) => receiver.filled(length),
            Either::First(Err(error)) => return Err(error.into()),
            Either::Second(()) => {}
        }
    }
}

/// 接続してアップグレードし、接続が終わるまで通信する。
async fn run_connection<H: IGatewayEventHandler>(
    tls_reference: TlsReference<'_>,
    stack: Stack<'_>,
    roots: &Certificate<'_>,
    gateway: &mut Gateway,
    receiver: &mut Receiver<ReceiveBuffer>,
    buffers: &mut Buffers,
    handler: &mut H,
) -> Result<End, GatewayError> {
    let host = match gateway.target() {
        Target::Initial => {
            info!("gateway: connecting for a new session");
            String::from(HOST)
        }
        Target::Resume { host } => {
            info!("gateway: connecting to resume the session");
            String::from(host)
        }
    };
    let server_name = CString::new(host.as_str()).map_err(|_| GatewayError::Dns)?;
    receiver.reset();

    let addresses = with_timeout(CONNECT_TIMEOUT, stack.dns_query(&host, DnsQueryType::A))
        .await
        .map_err(|_| GatewayError::Timeout("dns"))?
        .map_err(|_| GatewayError::Dns)?;
    let address = *addresses.first().ok_or(GatewayError::Dns)?;

    let mut socket = TcpSocket::new(stack, &mut buffers.tcp_rx, &mut buffers.tcp_tx);
    with_timeout(
        CONNECT_TIMEOUT,
        socket.connect(IpEndpoint::new(address, 443)),
    )
    .await
    .map_err(|_| GatewayError::Timeout("tcp"))?
    .map_err(|_| GatewayError::Tcp)?;

    let config = tls::client_config(roots, &server_name);
    let mut session = Session::new(tls_reference, Transport(socket), &config)?;
    with_timeout(CONNECT_TIMEOUT, session.connect())
        .await
        .map_err(|_| GatewayError::Timeout("tls"))??;

    let mut random = [0; 16];
    Rng::new().read(&mut random);
    let key = Key::new(random);
    let upgrade = async {
        let request = ws::upgrade_request(&host, PATH, USER_AGENT, &key, &mut buffers.send.frame)?;
        session.write_all(request).await?;
        session.flush().await?;
        while !receiver.accept_upgrade(&key)? {
            let length = Read::read(&mut session, receiver.spare()).await?;
            if length == 0 {
                return Err(GatewayError::Closed);
            }
            receiver.filled(length);
        }
        Ok(())
    };
    with_timeout(CONNECT_TIMEOUT, upgrade)
        .await
        .map_err(|_| GatewayError::Timeout("upgrade"))??;
    info!("gateway: websocket established");

    gateway.connected(now_ms());
    let end = {
        let (mut reader, mut writer) = session.split().await?;
        let end = converse(
            &mut reader,
            &mut writer,
            gateway,
            receiver,
            &mut buffers.send,
            handler,
        )
        .await;

        if let Ok(End::Reconnect(reason)) = &end {
            // 閉じる理由を伝える。失敗しても、つなぎ直すだけなので続ける。
            if let Ok(frame) = ws::close_frame(
                reason.close_code(),
                Rng::new().random(),
                &mut buffers.send.frame,
            ) {
                let _ = send_frame(&mut writer, frame).await;
            }
        }
        end
    };
    if end.is_ok() {
        let _ = with_timeout(CLOSE_TIMEOUT, session.close()).await;
        session.stream().0.close();
        let _ = with_timeout(CLOSE_TIMEOUT, session.stream().0.flush()).await;
    }
    end
}
