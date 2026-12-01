//! Gateway のセッションの状態機械。
//!
//! 受信内容は解析済みの [`GatewayMessage`] で受け取り、送る内容は [`Outbound`] で返す。
//! JSON との変換は `infra::discord::gateway_codec` が行う。
//!
//! 時刻はミリ秒の単調増加する値を呼び出し側が渡す。使い方:
//!
//! 1. [`Gateway::target`] の接続先に接続し、[`Gateway::connected`] を呼ぶ。
//! 2. メッセージを受け取ったら [`Gateway::receive`] に渡す。
//! 3. [`Gateway::deadline`] の時刻になったら [`Gateway::poll`] を呼ぶ。
//! 4. 接続が終わったら、理由を問わず [`Gateway::closed`] を呼んで 1 に戻る。
//!    [`Output::Reconnect`] に従って自分で閉じた場合も呼ぶ。
//!
//! 再接続の間隔の調整は呼び出し側が行う。Identify は24時間あたりの回数に上限があり、
//! 超えるとトークンが再発行されるので、間隔を空けずに繰り返さないこと。

use crate::domain::models::interaction::Interaction;
use alloc::borrow::Cow;
use alloc::string::String;
use core::fmt;

/// 接続してから Hello を待つ時間。
pub const HELLO_TIMEOUT_MS: u64 = 20_000;

/// これより短い Heartbeat の間隔は異常とみなす。
const HEARTBEAT_INTERVAL_MS_MIN: u64 = 1_000;
/// これより長い Heartbeat の間隔は異常とみなす。
const HEARTBEAT_INTERVAL_MS_MAX: u64 = 10 * 60 * 1_000;

/// セッションを再開するつもりで閉じるときのコード。
const CLOSE_TO_RESUME: u16 = 4000;
/// セッションを破棄して閉じるときのコード。
const CLOSE_TO_RESTART: u16 = 1000;

/// 次に接続する先。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target<'a> {
    /// 通常の Gateway に接続し、新しいセッションを始める。
    Initial,
    /// READY で指定されたホストに接続し、セッションを再開する。
    Resume { host: &'a str },
}

/// 受信した Gateway のメッセージ。
#[derive(Debug)]
pub enum GatewayMessage<'a> {
    Hello {
        heartbeat_interval_ms: u64,
    },
    /// `event` が解析できなくても、`seq` は受信したものとして扱う。
    Dispatch {
        seq: Option<u64>,
        event: Result<Dispatch<'a>, ProtocolError>,
    },
    HeartbeatRequest,
    HeartbeatAck,
    Reconnect,
    InvalidSession {
        resumable: bool,
    },
    /// 扱わない種類のメッセージ。
    Ignored,
}

/// ディスパッチされたイベント。
pub enum Dispatch<'a> {
    Ready {
        session_id: Cow<'a, str>,
        resume_gateway_url: Cow<'a, str>,
    },
    Resumed,
    Interaction(Interaction<'a>),
    /// 扱わないイベントの名前。
    Other(Cow<'a, str>),
}

/// 送る内容。
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Outbound<'a> {
    Identify { intents: u32 },
    Resume { session_id: &'a str, seq: u64 },
    Heartbeat { seq: Option<u64> },
}

/// 送るべきメッセージ。内容は [`Gateway::outbound`] で得る。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Identify,
    Resume,
    Heartbeat,
}

/// 接続を閉じて、つなぎ直す必要がある理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReconnectReason {
    /// サーバーが再接続を求めた。
    Requested,
    /// 前の Heartbeat に ACK がなかった。
    HeartbeatTimeout,
    HelloTimeout,
    /// セッションが無効になった。`resumable` が偽なら新しいセッションを始める。
    InvalidSession {
        resumable: bool,
    },
}

impl ReconnectReason {
    /// 接続を閉じるときに使うコード。
    pub fn close_code(self) -> u16 {
        match self {
            Self::InvalidSession { resumable: false } => CLOSE_TO_RESTART,
            _ => CLOSE_TO_RESUME,
        }
    }
}

#[derive(Debug)]
pub enum Event<'a> {
    /// 新しいセッションが始まった。
    Ready,
    /// セッションを再開できた。
    Resumed,
    Interaction(Interaction<'a>),
    /// 扱わないイベント。
    Other(Cow<'a, str>),
}

#[derive(Debug)]
pub enum Output<'a> {
    Nothing,
    Send(Command),
    Reconnect(ReconnectReason),
    Event(Event<'a>),
}

/// 受信内容を扱えない理由。秘密の値が混ざらないよう、受信内容は含めない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtocolError {
    InvalidHeartbeatInterval,
    InvalidResumeUrl,
    /// 形式を解析できない。値は含めず、位置だけを持つ。
    Malformed {
        line: usize,
        column: usize,
    },
    MissingData,
    /// 今の状態では受け取らないはずのメッセージ。
    UnexpectedMessage,
}

/// 再接続しても解決しない Close コードで切断された。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fatal {
    pub close_code: u16,
}

struct Session {
    id: String,
    resume_host: String,
}

#[derive(Debug, Clone, Copy)]
enum Connection {
    Disconnected,
    AwaitingHello {
        deadline: u64,
    },
    Active {
        interval: u64,
        next_heartbeat: u64,
        awaiting_ack: bool,
    },
}

pub struct Gateway {
    intents: u32,
    session: Option<Session>,
    last_seq: Option<u64>,
    connection: Connection,
}

/// `wss://` で始まる Discord のホストだけを受け付け、ホスト名を返す。
/// 再開の接続先にはトークンを送るので、ほかのホストは使わない。
fn resume_host(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("wss://")?;
    let host = rest.split(['/', '?', '#']).next()?;
    let is_valid_host = host
        .bytes()
        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b".-".contains(&byte));
    let name = host.strip_suffix(".discord.gg")?;
    (is_valid_host && !name.is_empty()).then_some(host)
}

impl Gateway {
    pub const fn new(intents: u32) -> Self {
        Self {
            intents,
            session: None,
            last_seq: None,
            connection: Connection::Disconnected,
        }
    }

    /// 接続が終わったら呼ぶ。`close_code` はサーバーから受け取った Close コード。
    /// 通信エラーや、自分で閉じた場合は `None`。
    pub fn closed(&mut self, close_code: Option<u16>) -> Result<(), Fatal> {
        self.connection = Connection::Disconnected;
        match close_code {
            // 認証、シャード、API バージョン、Intents の誤り。
            Some(close_code @ (4004 | 4010..=4014)) => {
                self.forget_session();
                Err(Fatal { close_code })
            }
            // 認証前の送信やセッションの無効化 (4003)、不正な番号 (4007)、時間切れ (4009)。
            Some(4003 | 4007 | 4009) => {
                self.forget_session();
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// WebSocket の接続が確立したら呼ぶ。
    pub fn connected(&mut self, now: u64) {
        self.connection = Connection::AwaitingHello {
            deadline: now.saturating_add(HELLO_TIMEOUT_MS),
        };
    }

    /// 次に [`Gateway::poll`] を呼ぶ時刻。未接続なら `None`。
    pub fn deadline(&self) -> Option<u64> {
        match self.connection {
            Connection::Disconnected => None,
            Connection::AwaitingHello { deadline } => Some(deadline),
            Connection::Active { next_heartbeat, .. } => Some(next_heartbeat),
        }
    }

    fn dispatch<'a>(
        &mut self,
        seq: Option<u64>,
        event: Result<Dispatch<'a>, ProtocolError>,
    ) -> Result<Output<'a>, ProtocolError> {
        if !matches!(self.connection, Connection::Active { .. }) {
            return Err(ProtocolError::UnexpectedMessage);
        }
        // 中身を解析できなくても受信はしているので、先に番号を進める。
        // そうしないと再開のたびに同じイベントが届く。
        if let Some(seq) = seq {
            self.last_seq = Some(seq);
        }

        let event = match event? {
            Dispatch::Ready {
                session_id,
                resume_gateway_url,
            } => {
                let host =
                    resume_host(&resume_gateway_url).ok_or(ProtocolError::InvalidResumeUrl)?;
                // 接続をまたいで使うので、ここはコピーする。
                self.session = Some(Session {
                    id: String::from(&*session_id),
                    resume_host: String::from(host),
                });
                Event::Ready
            }
            Dispatch::Resumed => Event::Resumed,
            Dispatch::Interaction(interaction) => Event::Interaction(interaction),
            Dispatch::Other(name) => Event::Other(name),
        };
        Ok(Output::Event(event))
    }

    /// 再開をやめて、次の接続で新しいセッションを始める。
    ///
    /// 受け取れないメッセージがあるときに使う。再開すると同じメッセージが再送される。
    pub fn forget_session(&mut self) {
        self.session = None;
        self.last_seq = None;
    }

    /// `command` で送る内容。再開できる状態でないのに再開を指定すると `None`。
    pub fn outbound(&self, command: Command) -> Option<Outbound<'_>> {
        match command {
            Command::Identify => Some(Outbound::Identify {
                intents: self.intents,
            }),
            Command::Resume => Some(Outbound::Resume {
                session_id: &self.session.as_ref()?.id,
                seq: self.last_seq?,
            }),
            Command::Heartbeat => Some(Outbound::Heartbeat { seq: self.last_seq }),
        }
    }

    /// 時刻に応じた処理。期限前なら [`Output::Nothing`]。
    pub fn poll(&mut self, now: u64) -> Output<'static> {
        match &mut self.connection {
            Connection::AwaitingHello { deadline } if now >= *deadline => {
                self.connection = Connection::Disconnected;
                Output::Reconnect(ReconnectReason::HelloTimeout)
            }
            Connection::Active {
                interval,
                next_heartbeat,
                awaiting_ack,
            } if now >= *next_heartbeat => {
                if *awaiting_ack {
                    self.connection = Connection::Disconnected;
                    Output::Reconnect(ReconnectReason::HeartbeatTimeout)
                } else {
                    *awaiting_ack = true;
                    // 処理が遅れても、まとめて送らないように現在時刻を起点にする。
                    *next_heartbeat = now.saturating_add(*interval);
                    Output::Send(Command::Heartbeat)
                }
            }
            _ => Output::Nothing,
        }
    }

    /// 受信したメッセージを処理する。
    ///
    /// `random` は一様な乱数。最初の Heartbeat の時刻をずらすのに使う。
    /// エラーの場合は、接続を閉じてつなぎ直すこと。
    pub fn receive<'a>(
        &mut self,
        message: GatewayMessage<'a>,
        now: u64,
        random: u32,
    ) -> Result<Output<'a>, ProtocolError> {
        if matches!(self.connection, Connection::Disconnected) {
            return Err(ProtocolError::UnexpectedMessage);
        }

        match message {
            GatewayMessage::Dispatch { seq, event } => self.dispatch(seq, event),
            GatewayMessage::Hello {
                heartbeat_interval_ms: interval,
            } => {
                if !matches!(self.connection, Connection::AwaitingHello { .. }) {
                    return Err(ProtocolError::UnexpectedMessage);
                }
                if !(HEARTBEAT_INTERVAL_MS_MIN..=HEARTBEAT_INTERVAL_MS_MAX).contains(&interval) {
                    return Err(ProtocolError::InvalidHeartbeatInterval);
                }
                // 最初の Heartbeat は 0 以上、間隔未満の時間だけ待つ。
                let jitter = (interval * u64::from(random)) >> 32;
                self.connection = Connection::Active {
                    interval,
                    next_heartbeat: now.saturating_add(jitter),
                    awaiting_ack: false,
                };
                Ok(Output::Send(
                    if self.session.is_some() && self.last_seq.is_some() {
                        Command::Resume
                    } else {
                        self.forget_session();
                        Command::Identify
                    },
                ))
            }
            // 要求への応答は、定期送信の予定や ACK の確認とは独立に扱う。
            GatewayMessage::HeartbeatRequest => Ok(Output::Send(Command::Heartbeat)),
            GatewayMessage::HeartbeatAck => {
                if let Connection::Active { awaiting_ack, .. } = &mut self.connection {
                    *awaiting_ack = false;
                }
                Ok(Output::Nothing)
            }
            GatewayMessage::Reconnect => Ok(self.reconnect(ReconnectReason::Requested)),
            GatewayMessage::InvalidSession { resumable } => {
                if !resumable {
                    self.forget_session();
                }
                Ok(self.reconnect(ReconnectReason::InvalidSession { resumable }))
            }
            GatewayMessage::Ignored => Ok(Output::Nothing),
        }
    }

    fn reconnect(&mut self, reason: ReconnectReason) -> Output<'static> {
        self.connection = Connection::Disconnected;
        Output::Reconnect(reason)
    }

    pub fn target(&self) -> Target<'_> {
        match &self.session {
            Some(session) => Target::Resume {
                host: &session.resume_host,
            },
            None => Target::Initial,
        }
    }
}

// セッション ID は再開に使える値なので表示しない。
impl fmt::Debug for Gateway {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Gateway")
            .field("intents", &self.intents)
            .field("has_session", &self.session.is_some())
            .field("last_seq", &self.last_seq)
            .field("connection", &self.connection)
            .finish()
    }
}

// セッション ID を伏せるために手で実装する。
impl fmt::Debug for Dispatch<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ready { .. } => f.write_str("Ready"),
            Self::Resumed => f.write_str("Resumed"),
            Self::Interaction(interaction) => interaction.fmt(f),
            Self::Other(name) => f.debug_tuple("Other").field(name).finish(),
        }
    }
}

// セッション ID を伏せるために手で実装する。
impl fmt::Debug for Outbound<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Identify { intents } => f
                .debug_struct("Identify")
                .field("intents", intents)
                .finish(),
            Self::Resume { seq, .. } => f.debug_struct("Resume").field("seq", seq).finish(),
            Self::Heartbeat { seq } => f.debug_struct("Heartbeat").field("seq", seq).finish(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INTERVAL: u64 = 40_000;

    const HOST: &str = "gateway-region.discord.gg";

    const URL: &str = "wss://gateway-region.discord.gg";

    fn hello(heartbeat_interval_ms: u64) -> GatewayMessage<'static> {
        GatewayMessage::Hello {
            heartbeat_interval_ms,
        }
    }

    fn dispatch(seq: u64, event: Dispatch<'static>) -> GatewayMessage<'static> {
        GatewayMessage::Dispatch {
            seq: Some(seq),
            event: Ok(event),
        }
    }

    fn ready(resume_gateway_url: &str) -> GatewayMessage<'static> {
        dispatch(
            1,
            Dispatch::Ready {
                session_id: "session-abc".into(),
                resume_gateway_url: String::from(resume_gateway_url).into(),
            },
        )
    }

    fn other(seq: u64) -> GatewayMessage<'static> {
        dispatch(seq, Dispatch::Other("SOMETHING".into()))
    }

    fn send(output: Output<'_>) -> Command {
        match output {
            Output::Send(command) => command,
            other => panic!("expected a command, got {other:?}"),
        }
    }

    fn reconnect(output: Output<'_>) -> ReconnectReason {
        match output {
            Output::Reconnect(reason) => reason,
            other => panic!("expected a reconnect, got {other:?}"),
        }
    }

    fn nothing(output: Output<'_>) {
        assert!(matches!(output, Output::Nothing), "{output:?}");
    }

    fn after_hello(gateway: &mut Gateway) -> Command {
        gateway.connected(0);
        send(gateway.receive(hello(INTERVAL), 0, 0).unwrap())
    }

    fn ready_gateway() -> Gateway {
        let mut gateway = Gateway::new(0);
        assert_eq!(after_hello(&mut gateway), Command::Identify);
        assert!(matches!(
            gateway.receive(ready(URL), 0, 0).unwrap(),
            Output::Event(Event::Ready)
        ));
        gateway
    }

    fn heartbeat_seq(gateway: &Gateway) -> Option<u64> {
        match gateway.outbound(Command::Heartbeat) {
            Some(Outbound::Heartbeat { seq }) => seq,
            other => panic!("expected a heartbeat, got {other:?}"),
        }
    }

    #[test]
    fn gateway_001() {
        for (random, expected) in [
            (0, 1_000),
            (u32::MAX / 2 + 1, 1_000 + INTERVAL / 2),
            (u32::MAX, 1_000 + INTERVAL - 1),
        ] {
            let mut gateway = Gateway::new(0);
            gateway.connected(0);
            gateway.receive(hello(INTERVAL), 1_000, random).unwrap();
            assert_eq!(gateway.deadline(), Some(expected));
        }
    }

    #[test]
    fn gateway_002() {
        let mut gateway = Gateway::new(0);
        after_hello(&mut gateway);

        for beat in 0..5 {
            let now = beat * INTERVAL;
            assert_eq!(send(gateway.poll(now)), Command::Heartbeat);
            nothing(gateway.poll(now + INTERVAL - 1));
            nothing(
                gateway
                    .receive(GatewayMessage::HeartbeatAck, now + 50, 0)
                    .unwrap(),
            );
        }
    }

    #[test]
    fn gateway_003() {
        let mut gateway = Gateway::new(0);
        after_hello(&mut gateway);
        let late = INTERVAL * 3;

        assert_eq!(send(gateway.poll(late)), Command::Heartbeat);
        assert_eq!(gateway.deadline(), Some(late + INTERVAL));
    }

    #[test]
    fn gateway_004() {
        let mut gateway = ready_gateway();
        assert_eq!(send(gateway.poll(0)), Command::Heartbeat);

        let reason = reconnect(gateway.poll(INTERVAL));

        assert_eq!(reason, ReconnectReason::HeartbeatTimeout);
        assert!(![1000, 1001].contains(&reason.close_code()));
        assert_eq!(gateway.deadline(), None);
        gateway.closed(None).unwrap();
        assert_eq!(gateway.target(), Target::Resume { host: HOST });
    }

    #[test]
    fn gateway_005() {
        let mut gateway = Gateway::new(0);
        after_hello(&mut gateway);
        assert_eq!(send(gateway.poll(0)), Command::Heartbeat);
        nothing(
            gateway
                .receive(GatewayMessage::HeartbeatAck, 10, 0)
                .unwrap(),
        );

        let requested = gateway
            .receive(GatewayMessage::HeartbeatRequest, 20, 0)
            .unwrap();

        assert_eq!(send(requested), Command::Heartbeat);
        assert_eq!(gateway.deadline(), Some(INTERVAL));
        assert_eq!(send(gateway.poll(INTERVAL)), Command::Heartbeat);
    }

    #[test]
    fn gateway_006() {
        let mut gateway = Gateway::new(0);
        gateway.connected(500);
        nothing(gateway.poll(500 + HELLO_TIMEOUT_MS - 1));

        assert_eq!(
            reconnect(gateway.poll(500 + HELLO_TIMEOUT_MS)),
            ReconnectReason::HelloTimeout
        );
    }

    #[test]
    fn gateway_007() {
        let mut gateway = ready_gateway();
        gateway.receive(other(7), 0, 0).unwrap();

        assert_eq!(heartbeat_seq(&gateway), Some(7));
    }

    #[test]
    fn gateway_008() {
        let mut gateway = ready_gateway();
        gateway.receive(other(5), 0, 0).unwrap();
        gateway.closed(None).unwrap();

        assert_eq!(gateway.target(), Target::Resume { host: HOST });
        assert_eq!(after_hello(&mut gateway), Command::Resume);
        assert_eq!(
            gateway.outbound(Command::Resume),
            Some(Outbound::Resume {
                session_id: "session-abc",
                seq: 5
            })
        );
        assert!(matches!(
            gateway
                .receive(dispatch(6, Dispatch::Resumed), 0, 0)
                .unwrap(),
            Output::Event(Event::Resumed)
        ));
    }

    #[test]
    fn gateway_009() {
        let mut gateway = ready_gateway();
        let reason = reconnect(gateway.receive(GatewayMessage::Reconnect, 0, 0).unwrap());

        assert_eq!(reason, ReconnectReason::Requested);
        gateway.closed(None).unwrap();
        assert_eq!(gateway.target(), Target::Resume { host: HOST });
    }

    #[test]
    fn gateway_010() {
        for resumable in [true, false] {
            let mut gateway = ready_gateway();
            let message = GatewayMessage::InvalidSession { resumable };
            let reason = reconnect(gateway.receive(message, 0, 0).unwrap());
            gateway.closed(None).unwrap();

            assert_eq!(reason, ReconnectReason::InvalidSession { resumable });
            if resumable {
                assert_eq!(gateway.target(), Target::Resume { host: HOST });
                assert_eq!(reason.close_code(), 4000);
            } else {
                assert_eq!(gateway.target(), Target::Initial);
                assert_eq!(reason.close_code(), 1000);
                assert_eq!(after_hello(&mut gateway), Command::Identify);
            }
        }
    }

    #[test]
    fn gateway_011() {
        for close_code in [4004, 4010, 4011, 4012, 4013, 4014] {
            let mut gateway = ready_gateway();
            assert_eq!(gateway.closed(Some(close_code)), Err(Fatal { close_code }));
            assert_eq!(gateway.target(), Target::Initial);
        }
    }

    #[test]
    fn gateway_012() {
        for close_code in [4003, 4007, 4009] {
            let mut gateway = ready_gateway();
            gateway.closed(Some(close_code)).unwrap();
            assert_eq!(gateway.target(), Target::Initial, "{close_code}");
            assert_eq!(after_hello(&mut gateway), Command::Identify);
            assert_eq!(heartbeat_seq(&gateway), None);
        }
    }

    #[test]
    fn gateway_013() {
        for close_code in [
            None,
            Some(1000),
            Some(1001),
            Some(1006),
            Some(4000),
            Some(4001),
            Some(4002),
            Some(4005),
            Some(4008),
        ] {
            let mut gateway = ready_gateway();
            gateway.closed(close_code).unwrap();
            assert_eq!(
                gateway.target(),
                Target::Resume { host: HOST },
                "{close_code:?}"
            );
        }
    }

    #[test]
    fn gateway_014() {
        let mut gateway = Gateway::new(0);
        after_hello(&mut gateway);
        gateway.closed(None).unwrap();

        assert_eq!(gateway.target(), Target::Initial);
        assert_eq!(after_hello(&mut gateway), Command::Identify);
    }

    #[test]
    fn gateway_015() {
        let mut gateway = ready_gateway();
        let broken = GatewayMessage::Dispatch {
            seq: Some(9),
            event: Err(ProtocolError::MissingData),
        };

        assert!(gateway.receive(broken, 0, 0).is_err());
        assert_eq!(heartbeat_seq(&gateway), Some(9));
    }

    #[test]
    fn gateway_016() {
        for url in [
            "wss://gateway-region.discord.gg/",
            "wss://gateway-region.discord.gg/?v=10&encoding=json",
        ] {
            let mut gateway = Gateway::new(0);
            after_hello(&mut gateway);
            gateway.receive(ready(url), 0, 0).unwrap();
            assert_eq!(gateway.target(), Target::Resume { host: HOST });
        }

        for url in [
            "ws://gateway-region.discord.gg",
            "wss://example.com",
            "wss://discord.gg.example.com",
            "wss://evildiscord.gg",
            "wss://.discord.gg",
            "wss://user@gateway.discord.gg",
            "wss://example.com:443/.discord.gg",
            "wss://example.com\\\\.discord.gg",
            "wss://gateway.discord.gg:8443",
        ] {
            let mut gateway = Gateway::new(0);
            after_hello(&mut gateway);
            assert_eq!(
                gateway.receive(ready(url), 0, 0).unwrap_err(),
                ProtocolError::InvalidResumeUrl,
                "{url}"
            );
            assert_eq!(gateway.target(), Target::Initial);
        }
    }

    #[test]
    fn gateway_017() {
        for interval in [0, 999, 600_001, u64::MAX] {
            let mut gateway = Gateway::new(0);
            gateway.connected(0);
            assert_eq!(
                gateway.receive(hello(interval), 0, 0).unwrap_err(),
                ProtocolError::InvalidHeartbeatInterval
            );
        }
    }

    #[test]
    fn gateway_018() {
        let mut gateway = Gateway::new(0);
        assert!(
            gateway.receive(hello(INTERVAL), 0, 0).is_err(),
            "not connected"
        );

        gateway.connected(0);
        assert!(gateway.receive(ready(URL), 0, 0).is_err(), "before hello");

        gateway.receive(hello(INTERVAL), 0, 0).unwrap();
        assert!(
            gateway.receive(hello(INTERVAL), 0, 0).is_err(),
            "second hello"
        );
    }

    #[test]
    fn gateway_019() {
        assert!(!format!("{:?}", ready_gateway()).contains("session-abc"));
    }

    #[test]
    fn gateway_020() {
        let mut gateway = ready_gateway();
        gateway.forget_session();
        gateway.closed(None).unwrap();

        assert_eq!(gateway.target(), Target::Initial);
        assert_eq!(after_hello(&mut gateway), Command::Identify);
    }

    #[test]
    fn gateway_021() {
        let output = ready_gateway().receive(GatewayMessage::Ignored, 0, 0);
        assert!(matches!(output, Ok(Output::Nothing)));
    }

    #[test]
    fn gateway_022() {
        let gateway = Gateway::new(513);
        assert_eq!(
            gateway.outbound(Command::Identify),
            Some(Outbound::Identify { intents: 513 })
        );
        assert_eq!(gateway.outbound(Command::Resume), None);
    }

    #[test]
    fn gateway_023() {
        let printed = format!(
            "{:?} {:?}",
            ready(URL),
            ready_gateway().outbound(Command::Resume)
        );
        assert!(!printed.contains("session-abc"));
    }
}
