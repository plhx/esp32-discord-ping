//! SNTP (RFC 4330) の要求の組み立てと応答の検証。I/O は行わない。
//!
//! SNTP の応答は認証されない。`nonce` の照合は経路外からの偽の応答を防ぐが、
//! 通信経路上の攻撃者は防げない。

#![cfg_attr(not(test), no_std)]

/// 要求と応答のパケット長 (拡張フィールドを除く)。
pub const PACKET_LEN: usize = 48;

/// サーバーの UDP ポート。
pub const PORT: u16 = 123;

/// 1900-01-01 から 1970-01-01 までの秒数。
const NTP_TO_UNIX_SECONDS: u64 = 2_208_988_800;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SntpError {
    InvalidTimestamp,
    /// サーバーが要求の抑制を求めている。間隔を空けること。
    KissOfDeath,
    /// 送った要求への応答ではない。
    NonceMismatch,
    NotServerResponse,
    TooShort,
    UnsupportedVersion,
    /// サーバーの時計が同期していない。
    Unsynchronized,
}

/// `nonce` を送信タイムスタンプに入れた要求を作る。サーバーは同じ値を返す。
pub fn request(nonce: [u8; 8]) -> [u8; PACKET_LEN] {
    let mut packet = [0; PACKET_LEN];
    // LI = 0, VN = 4, Mode = 3 (client)
    packet[0] = 0x23;
    packet[40..48].copy_from_slice(&nonce);
    packet
}

/// 応答を検証し、サーバーの送信時刻を Unix エポックからのマイクロ秒で返す。
pub fn parse_response(packet: &[u8], nonce: [u8; 8]) -> Result<u64, SntpError> {
    let packet: &[u8; PACKET_LEN] = packet
        .get(..PACKET_LEN)
        .and_then(|head| head.try_into().ok())
        .ok_or(SntpError::TooShort)?;

    let leap_indicator = packet[0] >> 6;
    let version = (packet[0] >> 3) & 0b111;
    let mode = packet[0] & 0b111;
    let stratum = packet[1];

    if !(3..=4).contains(&version) {
        return Err(SntpError::UnsupportedVersion);
    }
    if mode != 4 {
        return Err(SntpError::NotServerResponse);
    }
    if packet[24..32] != nonce {
        return Err(SntpError::NonceMismatch);
    }
    if stratum == 0 {
        return Err(SntpError::KissOfDeath);
    }
    if leap_indicator == 3 || stratum > 15 {
        return Err(SntpError::Unsynchronized);
    }

    let seconds = u32::from_be_bytes([packet[40], packet[41], packet[42], packet[43]]);
    let fraction = u32::from_be_bytes([packet[44], packet[45], packet[46], packet[47]]);
    if seconds == 0 {
        return Err(SntpError::InvalidTimestamp);
    }

    // 秒は 2036 年に一周する。最上位ビットが 0 なら次の周期とみなす (RFC 4330 3章)。
    let seconds = if seconds & 0x8000_0000 != 0 {
        u64::from(seconds)
    } else {
        u64::from(seconds) + (1 << 32)
    };
    let unix_seconds = seconds
        .checked_sub(NTP_TO_UNIX_SECONDS)
        .ok_or(SntpError::InvalidTimestamp)?;
    let micros = (u64::from(fraction) * 1_000_000) >> 32;

    Ok(unix_seconds * 1_000_000 + micros)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONCE: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];

    fn response(ntp_seconds: u32, fraction: u32) -> [u8; PACKET_LEN] {
        let mut packet = [0; PACKET_LEN];
        packet[0] = 0x24;
        packet[1] = 1;
        packet[24..32].copy_from_slice(&NONCE);
        packet[40..44].copy_from_slice(&ntp_seconds.to_be_bytes());
        packet[44..48].copy_from_slice(&fraction.to_be_bytes());
        packet
    }

    fn with_byte(index: usize, value: u8) -> [u8; PACKET_LEN] {
        let mut packet = response(0xE000_0000, 0);
        packet[index] = value;
        packet
    }

    #[test]
    fn request_001() {
        let packet = request(NONCE);
        assert_eq!(packet[0], 0x23);
        assert_eq!(packet[40..48], NONCE);
        assert!(packet[1..40].iter().all(|&byte| byte == 0));
    }

    #[test]
    fn parse_response_001() {
        let packet = response(2_208_988_800, 0x8000_0000);
        assert_eq!(parse_response(&packet, NONCE), Ok(500_000));
    }

    #[test]
    fn parse_response_002() {
        let packet = response(1, 0);
        assert_eq!(parse_response(&packet, NONCE), Ok(2_085_978_497_000_000));
    }

    #[test]
    fn parse_response_003() {
        let cases = [
            (with_byte(0, 0x23), SntpError::NotServerResponse),
            (with_byte(0, 0x14), SntpError::UnsupportedVersion),
            (with_byte(0, 0xE4), SntpError::Unsynchronized),
            (with_byte(1, 16), SntpError::Unsynchronized),
            (with_byte(1, 0), SntpError::KissOfDeath),
            (with_byte(24, 0xFF), SntpError::NonceMismatch),
            (response(0, 0), SntpError::InvalidTimestamp),
        ];
        for (packet, expected) in cases {
            assert_eq!(parse_response(&packet, NONCE), Err(expected));
        }
    }

    #[test]
    fn parse_response_004() {
        let packet = response(0xE000_0000, 0);
        assert_eq!(
            parse_response(&packet[..PACKET_LEN - 1], NONCE),
            Err(SntpError::TooShort)
        );
    }
}
