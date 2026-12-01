//! SNTP で合わせる実時刻。

use crate::infra::backoff::Backoff;
use core::cell::Cell;
use critical_section::Mutex;
use embassy_net::dns::DnsQueryType;
use embassy_net::udp::{PacketMetadata, UdpSocket};
use embassy_net::{IpEndpoint, Stack};
use embassy_time::{Duration, Instant, Timer, with_timeout};
use esp_hal::rng::Rng;
use log::{info, warn};

const SERVER: &str = "ntp.nict.jp";
const TIMEOUT: Duration = Duration::from_secs(5);
const RESYNC_INTERVAL: Duration = Duration::from_secs(60 * 60);
const RETRY_INTERVAL_MAX: Duration = Duration::from_secs(15 * 60);

/// 起動時点の Unix 時刻 (マイクロ秒)。同期するまでは `None`。
static BOOT_UNIX_MICROS: Mutex<Cell<Option<u64>>> = Mutex::new(Cell::new(None));

/// 現在の Unix 時刻 (マイクロ秒)。未同期なら `None`。
pub fn unix_micros() -> Option<u64> {
    let boot = critical_section::with(|cs| BOOT_UNIX_MICROS.borrow(cs).get())?;
    boot.checked_add(Instant::now().as_micros())
}

#[derive(Debug)]
enum SyncError {
    Dns,
    Response(#[allow(dead_code, reason = "Debug でログに出す")] sntp::SntpError),
    Socket,
    Timeout,
}

/// ネットワークが使えるようになったら時刻を合わせ、定期的に合わせ直す。
#[embassy_executor::task]
pub async fn sync_task(stack: Stack<'static>) -> ! {
    // NTP サーバーに負荷をかけないよう、失敗時も間隔を空ける。
    let mut backoff = Backoff::new(Duration::from_secs(15), RETRY_INTERVAL_MAX);

    loop {
        stack.wait_config_up().await;
        let delay = match sync_once(stack).await {
            Ok(unix_micros) => {
                info!("sntp: synchronized, unix={}", unix_micros / 1_000_000);
                backoff.reset();
                RESYNC_INTERVAL
            }
            Err(error @ SyncError::Response(sntp::SntpError::KissOfDeath)) => {
                warn!("sntp: server asked to back off: {error:?}");
                RETRY_INTERVAL_MAX
            }
            Err(error) => {
                warn!("sntp: failed: {error:?}");
                backoff.next_delay()
            }
        };
        Timer::after(delay).await;
    }
}

async fn sync_once(stack: Stack<'_>) -> Result<u64, SyncError> {
    let addresses = with_timeout(TIMEOUT, stack.dns_query(SERVER, DnsQueryType::A))
        .await
        .map_err(|_| SyncError::Timeout)?
        .map_err(|_| SyncError::Dns)?;
    let server = IpEndpoint::new(*addresses.first().ok_or(SyncError::Dns)?, sntp::PORT);

    let mut rx_meta = [PacketMetadata::EMPTY; 2];
    let mut tx_meta = [PacketMetadata::EMPTY; 2];
    let mut rx_buffer = [0; 128];
    let mut tx_buffer = [0; 128];
    let mut socket = UdpSocket::new(
        stack,
        &mut rx_meta,
        &mut rx_buffer,
        &mut tx_meta,
        &mut tx_buffer,
    );

    let rng = Rng::new();
    // 動的ポートの範囲 (49152〜65535) から選ぶ。
    let local_port = 0xC000 | (rng.random() as u16 & 0x3FFF);
    socket.bind(local_port).map_err(|_| SyncError::Socket)?;

    let mut nonce = [0; 8];
    rng.read(&mut nonce);

    let sent_at = Instant::now();
    socket
        .send_to(&sntp::request(nonce), server)
        .await
        .map_err(|_| SyncError::Socket)?;

    let mut packet = [0; 128];
    let deadline = sent_at + TIMEOUT;
    let length = loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or(SyncError::Timeout)?;
        let (length, metadata) = with_timeout(remaining, socket.recv_from(&mut packet))
            .await
            .map_err(|_| SyncError::Timeout)?
            .map_err(|_| SyncError::Socket)?;
        // 問い合わせた相手以外からのパケットは無視する。
        if metadata.endpoint == server {
            break length;
        }
    };
    let received_at = Instant::now();

    let server_micros =
        sntp::parse_response(&packet[..length], nonce).map_err(SyncError::Response)?;
    let round_trip = received_at
        .checked_duration_since(sent_at)
        .ok_or(SyncError::Timeout)?;
    // 往復時間の半分を、応答が届くまでの時間とみなす。
    let now_micros = server_micros + round_trip.as_micros() / 2;
    let boot_micros = now_micros
        .checked_sub(received_at.as_micros())
        .ok_or(SyncError::Response(sntp::SntpError::InvalidTimestamp))?;

    critical_section::with(|cs| BOOT_UNIX_MICROS.borrow(cs).set(Some(boot_micros)));
    Ok(now_micros)
}
