//! WebSocket (RFC 6455) のクライアント側のうち、I/O を持たない部分。
//!
//! 受信は [`Receiver`] の固定バッファに追記して [`Receiver::next_message`] で取り出す。
//! 途中まで受信した状態はすべてバッファに残るので、読み取りの Future は
//! いつ破棄してもよい。フレームヘッダーの解析と生成には `edge-ws` を使う。

use crate::infra::encode::SliceWriter;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use core::fmt::Write;
use core::ops::Range;
use edge_ws::{FrameHeader, FrameType};
use sha1::{Digest, Sha1};

const ACCEPT_GUID: &[u8] = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
/// 制御フレームの本文の上限。
const CONTROL_PAYLOAD_LEN_MAX: usize = 125;
/// クライアントが送るフレームのヘッダーの最大長 (マスクを含む)。
pub const HEADER_LEN_MAX: usize = 14;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebSocketError {
    BufferTooSmall,
    /// アップグレードの応答が不正。
    InvalidUpgrade,
    InvalidUtf8,
    /// メッセージが受信バッファに収まらない。値は必要なバイト数の下限。
    MessageTooLarge(u64),
    /// 仕様に反するフレーム。
    Protocol,
    /// バイナリは扱わない (圧縮を要求していないので届かないはず)。
    UnsupportedBinary,
    /// アップグレードの応答が 101 でない。値はステータスコード。
    UpgradeRejected(u16),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Message<'a> {
    Text(&'a str),
    /// 同じ本文の Pong を返すこと。
    Ping(&'a [u8]),
    Pong,
    Close {
        code: Option<u16>,
    },
}

/// `Sec-WebSocket-Key` の値 (16バイトの乱数の Base64)。
pub struct Key([u8; 24]);

impl Key {
    pub fn new(random: [u8; 16]) -> Self {
        let mut encoded = [0; 24];
        let length = STANDARD
            .encode_slice(random, &mut encoded)
            .expect("16 bytes always encode into 24 bytes");
        debug_assert_eq!(length, encoded.len());
        Self(encoded)
    }

    /// サーバーが返すはずの `Sec-WebSocket-Accept`。
    fn accept(&self) -> [u8; 28] {
        let digest = Sha1::new()
            .chain_update(self.0)
            .chain_update(ACCEPT_GUID)
            .finalize();
        let mut encoded = [0; 28];
        STANDARD
            .encode_slice(digest, &mut encoded)
            .expect("20 bytes always encode into 28 bytes");
        encoded
    }

    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.0).expect("Base64 is ASCII")
    }
}

/// WebSocket へのアップグレードを求める HTTP の要求。
pub fn upgrade_request<'b>(
    host: &str,
    path: &str,
    user_agent: &str,
    key: &Key,
    buffer: &'b mut [u8],
) -> Result<&'b [u8], WebSocketError> {
    let mut writer = SliceWriter::new(buffer);
    write!(
        writer,
        "GET {path} HTTP/1.1\r\n\
         Host: {host}\r\n\
         User-Agent: {user_agent}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: {}\r\n\
         Sec-WebSocket-Version: 13\r\n\r\n",
        key.as_str()
    )
    .map_err(|_| WebSocketError::BufferTooSmall)?;
    Ok(writer.into_written())
}

/// クライアントが送るフレームを組み立てる。本文は `mask` でマスクする。
fn frame<'b>(
    frame_type: FrameType,
    payload: &[u8],
    mask: u32,
    buffer: &'b mut [u8],
) -> Result<&'b [u8], WebSocketError> {
    let header = FrameHeader {
        frame_type,
        payload_len: payload.len() as u64,
        mask_key: Some(mask),
    };
    let start = header
        .serialize(buffer)
        .map_err(|_| WebSocketError::BufferTooSmall)?;
    let end = start + payload.len();
    let target = buffer
        .get_mut(start..end)
        .ok_or(WebSocketError::BufferTooSmall)?;
    target.copy_from_slice(payload);
    header.mask(target, 0);
    Ok(&buffer[..end])
}

pub fn text_frame<'b>(
    text: &str,
    mask: u32,
    buffer: &'b mut [u8],
) -> Result<&'b [u8], WebSocketError> {
    frame(FrameType::Text(false), text.as_bytes(), mask, buffer)
}

pub fn pong_frame<'b>(
    payload: &[u8],
    mask: u32,
    buffer: &'b mut [u8],
) -> Result<&'b [u8], WebSocketError> {
    frame(FrameType::Pong, payload, mask, buffer)
}

pub fn close_frame(code: u16, mask: u32, buffer: &mut [u8]) -> Result<&[u8], WebSocketError> {
    frame(FrameType::Close, &code.to_be_bytes(), mask, buffer)
}

/// 受信バッファ。
///
/// 内部の配置は `[結合中のメッセージ | 使用済み | 未解析 | 空き]`。
pub struct Receiver<B> {
    buffer: B,
    /// 分割されたメッセージの、結合済みの長さ。
    assembled: usize,
    /// 分割されたメッセージの途中かどうか。
    fragmented: bool,
    /// 未解析のバイトの範囲。
    pending: Range<usize>,
    /// 結合したメッセージを返した後なので、次の呼び出しで破棄する。
    release_assembled: bool,
}

enum Parsed {
    /// ほかのフレームが必要。
    Continue,
    Incomplete,
    Text(Range<usize>),
    Ping(Range<usize>),
    Pong,
    Close(Option<u16>),
}

impl<B: AsRef<[u8]> + AsMut<[u8]>> Receiver<B> {
    pub fn new(buffer: B) -> Self {
        Self {
            buffer,
            assembled: 0,
            fragmented: false,
            pending: 0..0,
            release_assembled: false,
        }
    }

    /// アップグレードの応答を調べて取り除く。応答がまだ揃っていなければ `false`。
    /// 応答の後ろに続くバイトは、最初のフレームとして残る。
    pub fn accept_upgrade(&mut self, key: &Key) -> Result<bool, WebSocketError> {
        let received = &self.buffer.as_ref()[self.pending.clone()];
        let Some(end) = received.windows(4).position(|bytes| bytes == b"\r\n\r\n") else {
            return if received.len() == self.buffer.as_ref().len() {
                Err(WebSocketError::InvalidUpgrade)
            } else {
                Ok(false)
            };
        };
        check_upgrade(&received[..end], key)?;
        self.pending.start += end + 4;
        Ok(true)
    }

    fn append(&mut self, payload: Range<usize>) {
        let length = payload.len();
        self.buffer.as_mut().copy_within(payload, self.assembled);
        self.assembled += length;
    }

    /// [`Receiver::spare`] の先頭に `length` バイト読み取ったことを記録する。
    pub fn filled(&mut self, length: usize) {
        let capacity = self.buffer.as_ref().len();
        self.pending.end = self.pending.end.saturating_add(length).min(capacity);
    }

    /// 受信済みのバイトから次のメッセージを取り出す。足りなければ `None`。
    /// エラーの後は接続を捨てること。
    pub fn next_message(&mut self) -> Result<Option<Message<'_>>, WebSocketError> {
        self.release();
        let parsed = loop {
            match self.parse_frame()? {
                Parsed::Continue => {}
                parsed => break parsed,
            }
        };

        let bytes = self.buffer.as_ref();
        match parsed {
            Parsed::Continue | Parsed::Incomplete => Ok(None),
            Parsed::Text(range) => core::str::from_utf8(&bytes[range])
                .map(|text| Some(Message::Text(text)))
                .map_err(|_| WebSocketError::InvalidUtf8),
            Parsed::Ping(range) => Ok(Some(Message::Ping(&bytes[range]))),
            Parsed::Pong => Ok(Some(Message::Pong)),
            Parsed::Close(code) => Ok(Some(Message::Close { code })),
        }
    }

    fn parse_frame(&mut self) -> Result<Parsed, WebSocketError> {
        let capacity = self.buffer.as_ref().len();
        let received = &self.buffer.as_ref()[self.pending.clone()];

        let (header, header_len) = match FrameHeader::deserialize(received) {
            Ok(parsed) => parsed,
            Err(edge_ws::Error::Incomplete(more)) => {
                let needed = self.assembled + received.len() + more;
                return if needed > capacity {
                    Err(WebSocketError::MessageTooLarge(needed as u64))
                } else {
                    Ok(Parsed::Incomplete)
                };
            }
            Err(_) => return Err(WebSocketError::Protocol),
        };
        // サーバーからのフレームはマスクされない。
        if header.mask_key.is_some() {
            return Err(WebSocketError::Protocol);
        }

        let is_control = matches!(
            header.frame_type,
            FrameType::Ping | FrameType::Pong | FrameType::Close
        );
        if is_control {
            // 制御フレームは分割できない。FIN ビットは `edge-ws` が捨てるので直接調べる。
            let is_final = received[0] & 0x80 != 0;
            if !is_final || header.payload_len > CONTROL_PAYLOAD_LEN_MAX as u64 {
                return Err(WebSocketError::Protocol);
            }
        }

        // 全体が届く前に、収まらないことを判定する。
        let needed = (self.assembled as u64)
            .saturating_add(header_len as u64)
            .saturating_add(header.payload_len);
        if needed > capacity as u64 {
            return Err(WebSocketError::MessageTooLarge(needed));
        }
        let payload_len = header.payload_len as usize;
        if received.len() < header_len + payload_len {
            return Ok(Parsed::Incomplete);
        }

        let payload =
            self.pending.start + header_len..self.pending.start + header_len + payload_len;
        self.pending.start = payload.end;

        match header.frame_type {
            FrameType::Ping => Ok(Parsed::Ping(payload)),
            FrameType::Pong => Ok(Parsed::Pong),
            FrameType::Close => match &self.buffer.as_ref()[payload] {
                [] => Ok(Parsed::Close(None)),
                [_] => Err(WebSocketError::Protocol),
                [high, low, ..] => Ok(Parsed::Close(Some(u16::from_be_bytes([*high, *low])))),
            },
            FrameType::Binary(_) => Err(WebSocketError::UnsupportedBinary),
            FrameType::Text(more) => {
                if self.fragmented {
                    return Err(WebSocketError::Protocol);
                }
                if more {
                    self.fragmented = true;
                    self.append(payload);
                    Ok(Parsed::Continue)
                } else {
                    // 分割されていなければ、移動せずにそのまま返す。
                    Ok(Parsed::Text(payload))
                }
            }
            FrameType::Continue(is_final) => {
                if !self.fragmented {
                    return Err(WebSocketError::Protocol);
                }
                self.append(payload);
                if is_final {
                    self.fragmented = false;
                    self.release_assembled = true;
                    Ok(Parsed::Text(0..self.assembled))
                } else {
                    Ok(Parsed::Continue)
                }
            }
        }
    }

    fn release(&mut self) {
        if core::mem::take(&mut self.release_assembled) {
            self.assembled = 0;
        }
    }

    /// 次の接続のために空にする。
    pub fn reset(&mut self) {
        self.assembled = 0;
        self.fragmented = false;
        self.pending = 0..0;
        self.release_assembled = false;
    }

    /// 読み取り先の空き領域。読み取ったら [`Receiver::filled`] を呼ぶ。
    ///
    /// [`Receiver::next_message`] が `None` を返した後なら、空ではない。
    pub fn spare(&mut self) -> &mut [u8] {
        self.release();
        if self.pending.start > self.assembled {
            let length = self.pending.len();
            self.buffer
                .as_mut()
                .copy_within(self.pending.clone(), self.assembled);
            self.pending = self.assembled..self.assembled + length;
        }
        &mut self.buffer.as_mut()[self.pending.end..]
    }
}

/// `head` は空行より前の応答。
fn check_upgrade(head: &[u8], key: &Key) -> Result<(), WebSocketError> {
    let head = core::str::from_utf8(head).map_err(|_| WebSocketError::InvalidUpgrade)?;
    let mut lines = head.split("\r\n");

    let status = lines
        .next()
        .and_then(|line| line.strip_prefix("HTTP/1.1 "))
        .and_then(|rest| rest.split(' ').next())
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or(WebSocketError::InvalidUpgrade)?;
    if status != 101 {
        return Err(WebSocketError::UpgradeRejected(status));
    }

    let mut upgrade = false;
    let mut connection = false;
    let mut accept = false;
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(WebSocketError::InvalidUpgrade)?;
        let value = value.trim();
        if name.eq_ignore_ascii_case("upgrade") {
            upgrade = value.eq_ignore_ascii_case("websocket");
        } else if name.eq_ignore_ascii_case("connection") {
            connection = value
                .split(',')
                .any(|token| token.trim().eq_ignore_ascii_case("upgrade"));
        } else if name.eq_ignore_ascii_case("sec-websocket-accept") {
            accept = value.as_bytes() == key.accept();
        }
    }

    if upgrade && connection && accept {
        Ok(())
    } else {
        Err(WebSocketError::InvalidUpgrade)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server_frame(first_byte: u8, payload: &[u8]) -> Vec<u8> {
        let mut frame = vec![first_byte];
        match payload.len() {
            length @ 0..126 => frame.push(length as u8),
            length @ 126..65_536 => {
                frame.push(126);
                frame.extend((length as u16).to_be_bytes());
            }
            length => {
                frame.push(127);
                frame.extend((length as u64).to_be_bytes());
            }
        }
        frame.extend(payload);
        frame
    }

    const TEXT: u8 = 0x81;

    const TEXT_FIRST: u8 = 0x01;

    const CONTINUE: u8 = 0x00;

    const CONTINUE_LAST: u8 = 0x80;

    const BINARY: u8 = 0x82;

    const CLOSE: u8 = 0x88;

    const PING: u8 = 0x89;

    const PONG: u8 = 0x8A;

    #[derive(Debug, PartialEq)]
    enum Owned {
        Text(String),
        Ping(Vec<u8>),
        Pong,
        Close(Option<u16>),
    }

    fn receive(capacity: usize, stream: &[u8], chunk: usize) -> Result<Vec<Owned>, WebSocketError> {
        let mut receiver = Receiver::new(vec![0; capacity]);
        let mut remaining = stream;
        let mut messages = Vec::new();

        loop {
            while let Some(message) = receiver.next_message()? {
                messages.push(match message {
                    Message::Text(text) => Owned::Text(text.into()),
                    Message::Ping(payload) => Owned::Ping(payload.into()),
                    Message::Pong => Owned::Pong,
                    Message::Close { code } => Owned::Close(code),
                });
            }
            if remaining.is_empty() {
                return Ok(messages);
            }
            let spare = receiver.spare();
            assert!(!spare.is_empty(), "the receiver must always make progress");
            let length = chunk.min(spare.len()).min(remaining.len());
            spare[..length].copy_from_slice(&remaining[..length]);
            receiver.filled(length);
            remaining = &remaining[length..];
        }
    }

    fn rfc_key() -> Key {
        Key::new(*b"the sample nonce")
    }

    const RFC_RESPONSE: &str = "HTTP/1.1 101 Switching Protocols\r\n\
        upgrade: WebSocket\r\n\
        Connection: keep-alive, Upgrade\r\n\
        Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n";

    fn upgrade(response: &[u8]) -> (Result<bool, WebSocketError>, Receiver<Vec<u8>>) {
        let mut receiver = Receiver::new(vec![0; 256]);
        receiver.spare()[..response.len()].copy_from_slice(response);
        receiver.filled(response.len());
        (receiver.accept_upgrade(&rfc_key()), receiver)
    }

    #[test]
    fn receiver_001() {
        let long = "あ".repeat(100);
        let stream = [
            server_frame(TEXT, b"first"),
            server_frame(PING, b"beat"),
            server_frame(TEXT, long.as_bytes()),
            server_frame(PONG, b""),
            server_frame(TEXT, b""),
            server_frame(CLOSE, &[0x0F, 0xA4, b'x']),
        ]
        .concat();
        let expected = [
            Owned::Text("first".into()),
            Owned::Ping(b"beat".into()),
            Owned::Text(long.clone()),
            Owned::Pong,
            Owned::Text("".into()),
            Owned::Close(Some(4004)),
        ];

        for chunk in 1..=stream.len() {
            assert_eq!(
                receive(320, &stream, chunk).unwrap(),
                expected,
                "chunk={chunk}"
            );
        }
    }

    #[test]
    fn receiver_002() {
        let bytes = "xあy".as_bytes();
        let stream = [
            server_frame(TEXT_FIRST, &bytes[..2]),
            server_frame(PING, b"p"),
            server_frame(CONTINUE, &bytes[2..3]),
            server_frame(CONTINUE_LAST, &bytes[3..]),
            server_frame(TEXT, b"next"),
            server_frame(TEXT_FIRST, b"ab"),
            server_frame(CONTINUE_LAST, b"cd"),
        ]
        .concat();
        let expected = [
            Owned::Ping(b"p".into()),
            Owned::Text("xあy".into()),
            Owned::Text("next".into()),
            Owned::Text("abcd".into()),
        ];

        for chunk in 1..=stream.len() {
            assert_eq!(
                receive(32, &stream, chunk).unwrap(),
                expected,
                "chunk={chunk}"
            );
        }
    }

    #[test]
    fn receiver_003() {
        let stream = server_frame(TEXT, b"hello");
        let mut receiver = Receiver::new(vec![0; 32]);
        receiver.spare()[..stream.len()].copy_from_slice(&stream);
        let buffer_start = receiver.spare().as_ptr() as usize;
        receiver.filled(stream.len());

        let Some(Message::Text(text)) = receiver.next_message().unwrap() else {
            panic!("expected a text message");
        };
        assert_eq!(text.as_ptr() as usize, buffer_start + 2);
    }

    #[test]
    fn receiver_004() {
        let stream: Vec<u8> = (0..200)
            .flat_map(|index| server_frame(TEXT, format!("message {index}").as_bytes()))
            .collect();

        let messages = receive(24, &stream, 7).unwrap();

        assert_eq!(messages.len(), 200);
        assert_eq!(messages[199], Owned::Text("message 199".into()));
    }

    #[test]
    fn receiver_005() {
        let stream = server_frame(TEXT, &[b'a'; 30]);
        assert_eq!(receive(32, &stream, 5).unwrap().len(), 1);
    }

    #[test]
    fn receiver_006() {
        for stream in [
            server_frame(TEXT, &[b'a'; 31]),
            vec![TEXT, 127, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF],
            [
                server_frame(TEXT_FIRST, &[b'a'; 20]),
                server_frame(CONTINUE_LAST, &[b'a'; 20]),
            ]
            .concat(),
        ] {
            assert!(matches!(
                receive(32, &stream, 4),
                Err(WebSocketError::MessageTooLarge(_))
            ));
        }
    }

    #[test]
    fn receiver_007() {
        let cases: [(Vec<u8>, WebSocketError); 10] = [
            (vec![TEXT, 0x80, 0, 0, 0, 0], WebSocketError::Protocol),
            (vec![0xC1, 0], WebSocketError::Protocol),
            (vec![0x83, 0], WebSocketError::Protocol),
            (vec![0x09, 0], WebSocketError::Protocol),
            (server_frame(PING, &[0; 126]), WebSocketError::Protocol),
            (server_frame(CLOSE, &[1]), WebSocketError::Protocol),
            (server_frame(CONTINUE_LAST, b"x"), WebSocketError::Protocol),
            (
                [server_frame(TEXT_FIRST, b"x"), server_frame(TEXT, b"y")].concat(),
                WebSocketError::Protocol,
            ),
            (
                server_frame(BINARY, b"x"),
                WebSocketError::UnsupportedBinary,
            ),
            (server_frame(TEXT, &[0xFF]), WebSocketError::InvalidUtf8),
        ];
        for (stream, expected) in cases {
            assert_eq!(receive(256, &stream, 256), Err(expected), "{stream:?}");
        }
    }

    #[test]
    fn receiver_008() {
        let stream = server_frame(CLOSE, b"");
        assert_eq!(receive(16, &stream, 16).unwrap(), [Owned::Close(None)]);
    }

    #[test]
    fn frame_001() {
        let mut buffer = [0; 64];
        assert_eq!(
            text_frame("Hello", 0x37FA213D, &mut buffer).unwrap(),
            [
                0x81, 0x85, 0x37, 0xfa, 0x21, 0x3d, 0x7f, 0x9f, 0x4d, 0x51, 0x58
            ]
        );
        assert_eq!(
            pong_frame(b"Hello", 0x37FA213D, &mut buffer).unwrap()[..2],
            [0x8A, 0x85]
        );
        assert_eq!(
            close_frame(4000, 0, &mut buffer).unwrap(),
            [0x88, 0x82, 0, 0, 0, 0, 0x0F, 0xA0]
        );
        assert_eq!(
            text_frame("too long", 0, &mut [0; 8]),
            Err(WebSocketError::BufferTooSmall)
        );
    }

    #[test]
    fn upgrade_request_001() {
        assert_eq!(rfc_key().as_str(), "dGhlIHNhbXBsZSBub25jZQ==");
        let mut buffer = [0; 512];
        let request =
            upgrade_request("host.example", "/?v=10", "agent/1", &rfc_key(), &mut buffer).unwrap();
        let request = std::str::from_utf8(request).unwrap();

        assert!(request.starts_with("GET /?v=10 HTTP/1.1\r\nHost: host.example\r\n"));
        assert!(request.contains("Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n"));
        assert!(request.ends_with("\r\n\r\n"));
    }

    #[test]
    fn receiver_accept_upgrade_001() {
        let mut response = RFC_RESPONSE.as_bytes().to_vec();
        response.extend(server_frame(TEXT, b"hello"));

        let (result, mut receiver) = upgrade(&response);

        assert_eq!(result, Ok(true));
        assert_eq!(receiver.next_message(), Ok(Some(Message::Text("hello"))));
    }

    #[test]
    fn receiver_accept_upgrade_002() {
        let (result, _) = upgrade(&RFC_RESPONSE.as_bytes()[..RFC_RESPONSE.len() - 1]);
        assert_eq!(result, Ok(false));
    }

    #[test]
    fn receiver_accept_upgrade_003() {
        let cases = [
            (
                "HTTP/1.1 429 Too Many Requests\r\n\r\n".to_string(),
                WebSocketError::UpgradeRejected(429),
            ),
            (
                "garbage\r\n\r\n".to_string(),
                WebSocketError::InvalidUpgrade,
            ),
            (
                RFC_RESPONSE.replace("s3pPLMBiTxaQ9kYGzzhZRbK+xOo=", "wrong"),
                WebSocketError::InvalidUpgrade,
            ),
            (
                RFC_RESPONSE.replace("upgrade: WebSocket\r\n", ""),
                WebSocketError::InvalidUpgrade,
            ),
        ];
        for (response, expected) in cases {
            assert_eq!(upgrade(response.as_bytes()).0, Err(expected), "{response}");
        }
    }
}
