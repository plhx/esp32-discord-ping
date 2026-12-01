//! 固定バッファへの書き込み。

use core::fmt::{self, Write};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncodeError {
    BufferTooSmall,
    /// 返信先に使えない文字を含む、または必要な値が空。
    InvalidValue,
}

/// 固定バッファに書き込む。収まらなければエラーになる。
pub(crate) struct SliceWriter<'b> {
    buffer: &'b mut [u8],
    length: usize,
}

impl<'b> SliceWriter<'b> {
    pub(crate) fn new(buffer: &'b mut [u8]) -> Self {
        Self { buffer, length: 0 }
    }

    pub(crate) fn into_written(self) -> &'b mut [u8] {
        &mut self.buffer[..self.length]
    }
}

impl Write for SliceWriter<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let end = self.length.checked_add(text.len()).ok_or(fmt::Error)?;
        self.buffer
            .get_mut(self.length..end)
            .ok_or(fmt::Error)?
            .copy_from_slice(text.as_bytes());
        self.length = end;
        Ok(())
    }
}

/// `value` を JSON にして `buffer` に書き込む。
pub(crate) fn json_to_slice<'b>(
    value: &impl serde::Serialize,
    buffer: &'b mut [u8],
) -> Result<&'b str, EncodeError> {
    let length =
        serde_json_core::to_slice(value, buffer).map_err(|_| EncodeError::BufferTooSmall)?;
    core::str::from_utf8(&buffer[..length]).map_err(|_| EncodeError::InvalidValue)
}
