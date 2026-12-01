//! Gateway の JSON と [`domain::models::gateway`](crate::domain::models::gateway) の型の変換。
//!
//! エラーには受信内容を含めない。

use crate::domain::models::gateway::Dispatch;
use crate::domain::models::gateway::GatewayMessage;
use crate::domain::models::gateway::Outbound;
use crate::domain::models::gateway::ProtocolError;
use crate::infra::discord::interaction_codec::InteractionDto;
use crate::infra::discord::interaction_codec::Text;
use crate::infra::encode::EncodeError;
use crate::infra::encode::json_to_slice;
use alloc::borrow::Cow;
use serde::Deserialize;
use serde::Serialize;
use serde_json::value::RawValue;

/// Gateway が受け付ける送信データの最大長。超えると切断される。
pub const GATEWAY_PAYLOAD_LEN_MAX: usize = 4096;

mod opcode {
    pub const DISPATCH: u8 = 0;
    pub const HEARTBEAT: u8 = 1;
    pub const IDENTIFY: u8 = 2;
    pub const RESUME: u8 = 6;
    pub const RECONNECT: u8 = 7;
    pub const INVALID_SESSION: u8 = 9;
    pub const HELLO: u8 = 10;
    pub const HEARTBEAT_ACK: u8 = 11;
}

/// すべての Gateway メッセージの外枠。`d` は `op` と `t` を確認してから解析する。
#[derive(Deserialize)]
struct Envelope<'a> {
    op: u8,
    s: Option<u64>,
    #[serde(borrow)]
    t: Option<Text<'a>>,
    #[serde(borrow)]
    d: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Hello {
    heartbeat_interval: u64,
}

/// READY のうち、再開に必要な値だけ。ほかのフィールドは確保せずに読み飛ばす。
#[derive(Deserialize)]
struct Ready<'a> {
    #[serde(borrow)]
    session_id: Cow<'a, str>,
    #[serde(borrow)]
    resume_gateway_url: Cow<'a, str>,
}

#[derive(Serialize)]
struct Payload<D> {
    op: u8,
    d: D,
}

#[derive(Serialize)]
struct Identify<'a> {
    token: &'a str,
    intents: u32,
    properties: Properties,
}

#[derive(Serialize)]
struct Properties {
    os: &'static str,
    browser: &'static str,
    device: &'static str,
}

#[derive(Serialize)]
struct Resume<'a> {
    token: &'a str,
    session_id: &'a str,
    seq: u64,
}

// `serde_json::Error` の表示は受信した値を含むことがあるので、位置だけを残す。
fn malformed(error: serde_json::Error) -> ProtocolError {
    ProtocolError::Malformed {
        line: error.line(),
        column: error.column(),
    }
}

fn data<'a, T: Deserialize<'a>>(raw: Option<&'a RawValue>) -> Result<T, ProtocolError> {
    let raw = raw.ok_or(ProtocolError::MissingData)?;
    serde_json::from_str(raw.get()).map_err(malformed)
}

fn dispatch<'a>(
    name: Option<Text<'a>>,
    raw: Option<&'a RawValue>,
) -> Result<Dispatch<'a>, ProtocolError> {
    let name = name.ok_or(ProtocolError::MissingData)?;
    Ok(match &*name {
        "READY" => {
            let ready: Ready<'a> = data(raw)?;
            Dispatch::Ready {
                session_id: ready.session_id,
                resume_gateway_url: ready.resume_gateway_url,
            }
        }
        "RESUMED" => Dispatch::Resumed,
        "INTERACTION_CREATE" => Dispatch::Interaction(data::<InteractionDto<'a>>(raw)?.into()),
        _ => Dispatch::Other(name.0),
    })
}

/// 受信したテキストメッセージを解析する。
///
/// ディスパッチの中身だけが解析できない場合は、番号を失わないように
/// [`GatewayMessage::Dispatch`] の中のエラーとして返す。
pub fn decode(text: &str) -> Result<GatewayMessage<'_>, ProtocolError> {
    let envelope: Envelope<'_> = serde_json::from_str(text).map_err(malformed)?;
    Ok(match envelope.op {
        opcode::DISPATCH => GatewayMessage::Dispatch {
            seq: envelope.s,
            event: dispatch(envelope.t, envelope.d),
        },
        opcode::HEARTBEAT => GatewayMessage::HeartbeatRequest,
        opcode::RECONNECT => GatewayMessage::Reconnect,
        opcode::INVALID_SESSION => GatewayMessage::InvalidSession {
            resumable: data(envelope.d)?,
        },
        opcode::HELLO => GatewayMessage::Hello {
            heartbeat_interval_ms: data::<Hello>(envelope.d)?.heartbeat_interval,
        },
        opcode::HEARTBEAT_ACK => GatewayMessage::HeartbeatAck,
        _ => GatewayMessage::Ignored,
    })
}

/// 送る内容を JSON にする。`token` は Bot のトークン。
pub fn encode<'b>(
    outbound: Outbound<'_>,
    token: &str,
    buffer: &'b mut [u8],
) -> Result<&'b str, EncodeError> {
    match outbound {
        Outbound::Identify { intents } => json_to_slice(
            &Payload {
                op: opcode::IDENTIFY,
                d: Identify {
                    token,
                    intents,
                    properties: Properties {
                        os: "esp32",
                        browser: "esp32-client",
                        device: "esp32-client",
                    },
                },
            },
            buffer,
        ),
        Outbound::Resume { session_id, seq } => json_to_slice(
            &Payload {
                op: opcode::RESUME,
                d: Resume {
                    token,
                    session_id,
                    seq,
                },
            },
            buffer,
        ),
        // `seq` が `None` なら `d` は `null` になる (省略しない)。
        Outbound::Heartbeat { seq } => json_to_slice(
            &Payload {
                op: opcode::HEARTBEAT,
                d: seq,
            },
            buffer,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::models::interaction::Interaction;

    fn interaction(text: &str) -> Interaction<'_> {
        match decode(text).unwrap() {
            GatewayMessage::Dispatch {
                event: Ok(Dispatch::Interaction(interaction)),
                ..
            } => interaction,
            other => panic!("unexpected message: {other:?}"),
        }
    }

    #[allow(clippy::ptr_arg, reason = "Borrowed か Owned かを確かめる")]
    fn assert_borrowed_from(source: &str, value: &Cow<'_, str>) {
        let Cow::Borrowed(borrowed) = value else {
            panic!("expected a borrowed string, got an owned one: {value:?}");
        };
        assert!(
            source
                .as_bytes()
                .as_ptr_range()
                .contains(&borrowed.as_ptr())
        );
    }

    const PING: &str = r#"{"t":"INTERACTION_CREATE","s":2,"op":0,"d":{
        "version":1,"type":2,"token":"aW50ZXJhY3Rpb24.dG9rZW4_x-y","id":"1234567890",
        "application_id":"42","entitlements":[],"member":{"user":{"id":"7","username":"someone"}},
        "data":{"type":1,"name":"ping","id":"99"}}}"#;

    #[test]
    fn decode_001() {
        let interaction = interaction(PING);

        assert_borrowed_from(PING, &interaction.id);
        assert_borrowed_from(PING, &interaction.token);
        assert_borrowed_from(PING, interaction.name.as_ref().unwrap());
        assert_eq!(interaction.command_name(), Some("ping"));
    }

    #[test]
    fn decode_002() {
        let text = r#"{"op":0,"s":2,"t":"INTERACTION_CREATE","d":{
            "id":"1","token":"abc","type":2,"data":{"name":"\u3074ng"}}}"#;
        assert!(text.contains(r"\u3074"), "the input must be escaped");
        let interaction = interaction(text);

        let name = interaction.name.as_ref().unwrap();
        assert!(matches!(name, Cow::Owned(_)));
        assert_eq!(name, "ぴng");
        assert_borrowed_from(text, &interaction.token);
    }

    #[test]
    fn decode_003() {
        let text = r#"{"d":{"id":"1","token":"abc","type":2,"data":{"name":"ping"}},
            "t":"INTERACTION_CREATE","op":0,"s":2}"#;
        assert_eq!(interaction(text).command_name(), Some("ping"));
    }

    #[test]
    fn decode_004() {
        let text = r#"{"op":0,"s":2,"t":"INTERACTION_CREATE","d":{
            "id":"1","token":"abc","type":3,"data":{"custom_id":"x"}}}"#;
        assert_eq!(interaction(text).command_name(), None);
    }

    #[test]
    fn decode_005() {
        let text = r#"{"op":0,"s":3,"t":"TYPING_START","d":{}}"#;
        match decode(text).unwrap() {
            GatewayMessage::Dispatch {
                seq: Some(3),
                event: Ok(Dispatch::Other(name)),
            } => assert_borrowed_from(text, &name),
            other => panic!("unexpected message: {other:?}"),
        }
    }

    #[test]
    fn decode_006() {
        let text = r#"{"op":0,"s":2,"t":"INTERACTION_CREATE","d":{
            "id":"1","token":"SECRET-TOKEN","type":"SECRET-TYPE"}}"#;
        let GatewayMessage::Dispatch {
            seq: Some(2),
            event: Err(error),
        } = decode(text).unwrap()
        else {
            panic!("expected a dispatch with an error");
        };

        assert!(matches!(error, ProtocolError::Malformed { .. }));
        assert!(!format!("{error:?}").contains("SECRET"));
    }

    #[test]
    fn decode_007() {
        for text in [
            "",
            "{",
            "[]",
            r#"{"d":{}}"#,
            r#"{"op":10,"d":{}}"#,
            r#"{"op":9}"#,
        ] {
            assert!(decode(text).is_err(), "{text}");
        }
        for text in [
            r#"{"op":0,"s":1,"d":{}}"#,
            r#"{"op":0,"s":1,"t":"INTERACTION_CREATE","d":null}"#,
            r#"{"op":0,"s":9,"t":"INTERACTION_CREATE","d":{}}"#,
            r#"{"op":0,"s":1,"t":"READY","d":{}}"#,
        ] {
            assert!(
                matches!(
                    decode(text),
                    Ok(GatewayMessage::Dispatch {
                        seq: Some(_),
                        event: Err(_)
                    })
                ),
                "{text}"
            );
        }
    }

    #[test]
    fn decode_008() {
        assert!(matches!(
            decode(r#"{"op":10,"d":{"heartbeat_interval":40000}}"#),
            Ok(GatewayMessage::Hello {
                heartbeat_interval_ms: 40_000
            })
        ));
        assert!(matches!(
            decode(r#"{"op":1,"d":null}"#),
            Ok(GatewayMessage::HeartbeatRequest)
        ));
        assert!(matches!(
            decode(r#"{"op":11}"#),
            Ok(GatewayMessage::HeartbeatAck)
        ));
        assert!(matches!(
            decode(r#"{"op":7,"d":null}"#),
            Ok(GatewayMessage::Reconnect)
        ));
        for expected in [true, false] {
            let text = format!(r#"{{"op":9,"d":{expected}}}"#);
            assert!(matches!(
                decode(&text),
                Ok(GatewayMessage::InvalidSession { resumable }) if resumable == expected
            ));
        }
        assert!(matches!(
            decode(r#"{"op":99,"d":{}}"#),
            Ok(GatewayMessage::Ignored)
        ));
    }

    #[test]
    fn decode_009() {
        let text = r#"{"op":0,"s":1,"t":"READY","d":{"v":10,"user":{"id":"1"},"guilds":[],
            "session_id":"session-abc","resume_gateway_url":"wss://gateway-region.discord.gg",
            "application":{"id":"42","flags":0}}}"#;
        let Ok(GatewayMessage::Dispatch {
            seq: Some(1),
            event:
                Ok(Dispatch::Ready {
                    session_id,
                    resume_gateway_url,
                }),
        }) = decode(text)
        else {
            panic!("expected READY");
        };
        assert_eq!(session_id, "session-abc");
        assert_eq!(resume_gateway_url, "wss://gateway-region.discord.gg");
        assert!(matches!(
            decode(r#"{"op":0,"s":6,"t":"RESUMED","d":{}}"#),
            Ok(GatewayMessage::Dispatch {
                seq: Some(6),
                event: Ok(Dispatch::Resumed)
            })
        ));
    }

    #[test]
    fn encode_001() {
        let token = "quote\" backslash\\ newline\n 日本語";
        let mut buffer = [0; 512];
        let text = encode(Outbound::Identify { intents: 513 }, token, &mut buffer).unwrap();

        let value: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "op": 2,
                "d": {
                    "token": token,
                    "intents": 513,
                    "properties": {
                        "os": "esp32",
                        "browser": "esp32-client",
                        "device": "esp32-client"
                    }
                }
            })
        );
    }

    #[test]
    fn encode_002() {
        let mut buffer = [0; 64];
        let text = encode(Outbound::Heartbeat { seq: None }, "unused", &mut buffer).unwrap();
        assert_eq!(text, r#"{"op":1,"d":null}"#);
        let text = encode(Outbound::Heartbeat { seq: Some(7) }, "unused", &mut buffer).unwrap();
        assert_eq!(text, r#"{"op":1,"d":7}"#);
    }

    #[test]
    fn encode_003() {
        let mut buffer = [0; 16];
        assert_eq!(
            encode(Outbound::Identify { intents: 0 }, "token", &mut buffer),
            Err(EncodeError::BufferTooSmall)
        );
    }

    #[test]
    fn encode_004() {
        let mut buffer = [0; 256];
        let resume = Outbound::Resume {
            session_id: "session-abc",
            seq: 5,
        };
        let text = encode(resume, "bot-token", &mut buffer).unwrap();
        let value: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(
            value,
            serde_json::json!({"op": 6, "d": {
                "token": "bot-token", "session_id": "session-abc", "seq": 5
            }})
        );
    }
}
