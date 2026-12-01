//! Interaction の JSON、返信先のパス、返信の本文。

use crate::domain::models::interaction::Interaction;
use crate::domain::models::interaction::InteractionReply;
use crate::infra::encode::EncodeError;
use crate::infra::encode::SliceWriter;
use crate::infra::encode::json_to_slice;
use alloc::borrow::Cow;
use core::fmt::Write;
use serde::Deserialize;
use serde::Serialize;

/// 借用できるときは借用する文字列。
///
/// serde は `Option<Cow<str>>` を `#[serde(borrow)]` があっても常に所有型にする。
/// この型で包むと `Option` の中でも借用できる。JSON のエスケープを含む場合は所有型になる。
#[derive(Deserialize)]
pub(crate) struct Text<'a>(#[serde(borrow)] pub Cow<'a, str>);

impl core::ops::Deref for Text<'_> {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

/// INTERACTION_CREATE のうち、返信に必要な値。
#[derive(Deserialize)]
pub(crate) struct InteractionDto<'a> {
    #[serde(borrow)]
    id: Cow<'a, str>,
    #[serde(borrow)]
    token: Cow<'a, str>,
    #[serde(rename = "type")]
    kind: u8,
    #[serde(borrow)]
    data: Option<InteractionDataDto<'a>>,
}

#[derive(Deserialize)]
struct InteractionDataDto<'a> {
    #[serde(borrow)]
    name: Option<Text<'a>>,
}

impl<'a> From<InteractionDto<'a>> for Interaction<'a> {
    // `Cow` を移すだけなので、文字列はコピーしない。
    fn from(dto: InteractionDto<'a>) -> Self {
        Self {
            id: dto.id,
            token: dto.token,
            kind: dto.kind,
            name: dto.data.and_then(|data| data.name).map(|name| name.0),
        }
    }
}

#[derive(Serialize)]
struct Response<'a> {
    #[serde(rename = "type")]
    kind: u8,
    data: Message<'a>,
}

#[derive(Serialize)]
struct Message<'a> {
    content: &'a str,
}

/// Interaction にメッセージで返信するときの本文。
pub fn message_response<'b>(content: &str, buffer: &'b mut [u8]) -> Result<&'b str, EncodeError> {
    /// CHANNEL_MESSAGE_WITH_SOURCE
    const CHANNEL_MESSAGE: u8 = 4;
    json_to_slice(
        &Response {
            kind: CHANNEL_MESSAGE,
            data: Message { content },
        },
        buffer,
    )
}

/// Interaction の返信先のパス。このパスには token が含まれるので、ログに出さないこと。
///
/// 受信した値を HTTP の要求行に入れるので、区切り文字や制御文字を含む値は拒否する。
pub fn callback_path<'b>(
    reply: &InteractionReply<'_>,
    buffer: &'b mut [u8],
) -> Result<&'b str, EncodeError> {
    let id = &*reply.interaction.id;
    let token = &*reply.interaction.token;

    let id_is_valid = !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit());
    let token_is_valid = !token.is_empty()
        && token
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && !b"/\\?#%".contains(&byte));
    if !id_is_valid || !token_is_valid {
        return Err(EncodeError::InvalidValue);
    }

    let mut writer = SliceWriter::new(buffer);
    write!(writer, "/api/v10/interactions/{id}/{token}/callback")
        .map_err(|_| EncodeError::BufferTooSmall)?;
    core::str::from_utf8(writer.into_written()).map_err(|_| EncodeError::InvalidValue)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply<'a>(interaction: &'a Interaction<'a>) -> InteractionReply<'a> {
        InteractionReply {
            interaction,
            content: "pong",
        }
    }

    #[test]
    fn message_response_001() {
        let mut buffer = [0; 128];
        let text = message_response("pong \"!\"\n", &mut buffer).unwrap();
        let value: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(
            value,
            serde_json::json!({"type": 4, "data": {"content": "pong \"!\"\n"}})
        );
    }

    #[test]
    fn callback_path_001() {
        let interaction = Interaction {
            id: "1234567890".into(),
            token: "aW50ZXJhY3Rpb24.dG9rZW4_x-y".into(),
            kind: Interaction::APPLICATION_COMMAND,
            name: None,
        };
        let mut buffer = [0; 128];
        assert_eq!(
            callback_path(&reply(&interaction), &mut buffer),
            Ok("/api/v10/interactions/1234567890/aW50ZXJhY3Rpb24.dG9rZW4_x-y/callback")
        );
        assert_eq!(
            callback_path(&reply(&interaction), &mut [0; 40]),
            Err(EncodeError::BufferTooSmall)
        );
    }

    #[test]
    fn callback_path_002() {
        let cases = [
            ("1", ""),
            ("", "abc"),
            ("1/..", "abc"),
            ("1", "abc/../x"),
            ("1", "abc?x=1"),
            ("1", "abc#x"),
            ("1", "abc%2F"),
            ("1", "abc def"),
            ("1", "abc\r\nHost: example.com"),
            ("1", "日本語"),
        ];
        for (id, token) in cases {
            let interaction = Interaction {
                id: id.into(),
                token: token.into(),
                kind: Interaction::APPLICATION_COMMAND,
                name: None,
            };
            assert_eq!(
                callback_path(&reply(&interaction), &mut [0; 256]),
                Err(EncodeError::InvalidValue),
                "id={id:?} token={token:?}"
            );
        }
    }
}
