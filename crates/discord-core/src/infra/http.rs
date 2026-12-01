//! REST の返信に使う HTTP/1.1 のうち、I/O を持たない部分。

use crate::infra::encode::SliceWriter;
use core::fmt::Write;
use serde::Deserialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpError {
    BufferTooSmall,
    /// 応答を HTTP/1.1 として解析できない。
    InvalidResponse,
}

/// JSON を送る POST の要求。`path` は検証済みの値を渡すこと
/// ([`crate::infra::discord::interaction_codec::callback_path`])。
pub fn post_json<'b>(
    host: &str,
    path: &str,
    user_agent: &str,
    body: &str,
    buffer: &'b mut [u8],
) -> Result<&'b [u8], HttpError> {
    let mut writer = SliceWriter::new(buffer);
    write!(
        writer,
        "POST {path} HTTP/1.1\r\n\
         Host: {host}\r\n\
         User-Agent: {user_agent}\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {}\r\n\r\n\
         {body}",
        body.len()
    )
    .map_err(|_| HttpError::BufferTooSmall)?;
    Ok(writer.into_written())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    /// 応答を読み切っていて、同じ接続で次の要求を送ってよい。
    /// 判断できない場合は偽にする。
    pub reusable: bool,
    /// Discord のエラー応答の `code`。
    pub error_code: Option<u32>,
}

#[derive(Deserialize)]
struct ErrorBody {
    code: u32,
}

/// 受信済みのバイトを解析する。応答がまだ揃っていなければ `None`。
///
/// 本文の長さが分からない応答は、ヘッダーが揃った時点で返し、再利用しない。
pub fn parse_response(received: &[u8]) -> Result<Option<Response>, HttpError> {
    let Some(head_end) = received.windows(4).position(|bytes| bytes == b"\r\n\r\n") else {
        return Ok(None);
    };
    let head =
        core::str::from_utf8(&received[..head_end]).map_err(|_| HttpError::InvalidResponse)?;
    let body = &received[head_end + 4..];

    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.strip_prefix("HTTP/1.1 "))
        .and_then(|rest| rest.split(' ').next())
        .and_then(|code| code.parse::<u16>().ok())
        .filter(|status| (200..=599).contains(status))
        .ok_or(HttpError::InvalidResponse)?;

    let mut close = false;
    let mut content_length = None;
    let mut chunked = false;
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(HttpError::InvalidResponse)?;
        let value = value.trim();
        if name.eq_ignore_ascii_case("connection") {
            close |= value
                .split(',')
                .any(|token| token.trim().eq_ignore_ascii_case("close"));
        } else if name.eq_ignore_ascii_case("content-length") {
            content_length = Some(
                value
                    .parse::<usize>()
                    .map_err(|_| HttpError::InvalidResponse)?,
            );
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            chunked = true;
        }
    }

    // 204 には本文がない。
    let length = if status == 204 {
        Some(0)
    } else if chunked {
        None
    } else {
        content_length
    };

    let Some(length) = length else {
        return Ok(Some(Response {
            status,
            reusable: false,
            error_code: None,
        }));
    };
    let Some(content) = body.get(..length) else {
        return Ok(None);
    };
    let error_code = if status >= 400 {
        serde_json::from_slice::<ErrorBody>(content)
            .ok()
            .map(|body| body.code)
    } else {
        None
    };

    Ok(Some(Response {
        status,
        // 余分なバイトがあれば、次の応答と混ざるので再利用しない。
        reusable: !close && body.len() == length,
        error_code,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(status: u16, reusable: bool, error_code: Option<u32>) -> Option<Response> {
        Some(Response {
            status,
            reusable,
            error_code,
        })
    }

    fn parse(text: &str) -> Option<Response> {
        parse_response(text.as_bytes()).unwrap()
    }

    #[test]
    fn post_json_001() {
        let mut buffer = [0; 512];
        let request = post_json(
            "api.example",
            "/path",
            "agent/1",
            "{\"a\":\"あ\"}",
            &mut buffer,
        )
        .unwrap();

        assert_eq!(
            std::str::from_utf8(request).unwrap(),
            "POST /path HTTP/1.1\r\n\
             Host: api.example\r\n\
             User-Agent: agent/1\r\n\
             Content-Type: application/json\r\n\
             Content-Length: 11\r\n\r\n\
             {\"a\":\"あ\"}"
        );
        assert_eq!(
            post_json("h", "/p", "a", "{}", &mut [0; 32]),
            Err(HttpError::BufferTooSmall)
        );
    }

    #[test]
    fn parse_response_001() {
        let text = "HTTP/1.1 204 No Content\r\nDate: x\r\nConnection: keep-alive\r\n\r\n";
        assert_eq!(parse(text), response(204, true, None));
    }

    #[test]
    fn parse_response_002() {
        let text = "HTTP/1.1 404 Not Found\r\nContent-Length: 45\r\n\r\n\
                    {\"message\": \"Unknown interaction\", \"code\": 1}";
        let full = text.replace("\"code\": 1}", "\"code\": 10062}");
        let full = full.replace("Content-Length: 45", "Content-Length: 49");
        for end in 0..full.len() {
            assert_eq!(parse_response(&full.as_bytes()[..end]), Ok(None), "{end}");
        }
        assert_eq!(parse(&full), response(404, true, Some(10062)));
    }

    #[test]
    fn parse_response_003() {
        let text = "HTTP/1.1 204 No Content\r\nconnection: Close\r\n\r\n";
        assert_eq!(parse(text), response(204, false, None));
    }

    #[test]
    fn parse_response_004() {
        let extra = "HTTP/1.1 204 No Content\r\n\r\nHTTP/1.1";
        assert_eq!(parse(extra), response(204, false, None));

        for headers in ["Transfer-Encoding: chunked\r\n", ""] {
            let text = format!("HTTP/1.1 400 Bad Request\r\n{headers}\r\n");
            assert_eq!(parse(&text), response(400, false, None));
        }
    }

    #[test]
    fn parse_response_005() {
        for text in [
            "HTTP/2 200\r\n\r\n",
            "HTTP/1.1 abc\r\n\r\n",
            "HTTP/1.1 100 Continue\r\n\r\n",
            "HTTP/1.1 200 OK\r\nbroken\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: -1\r\n\r\n",
        ] {
            assert_eq!(
                parse_response(text.as_bytes()),
                Err(HttpError::InvalidResponse),
                "{text}"
            );
        }
    }
}
