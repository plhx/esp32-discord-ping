//! フェーズ2の検証。接続時間とメモリを計測し、不正な証明書を拒否することを確かめる。
//! 認証が不要なエンドポイントだけを使い、トークンは送らない。

use crate::infra::tls::{self, test_clock, test_clock::TestClock};
use alloc::boxed::Box;
use core::ffi::CStr;
use core::sync::atomic::{AtomicU32, Ordering};
use embassy_net::dns::DnsQueryType;
use embassy_net::tcp::TcpSocket;
use embassy_net::{IpEndpoint, Stack};
use embassy_time::{Duration, Instant, Timer, with_timeout};
use embedded_io_async::{Read, Write};
use log::{error, info, warn};
use mbedtls_rs::{Certificate, Session, TlsReference};

const TIMEOUT: Duration = Duration::from_secs(30);
const TCP_RX: usize = 4096;
const TCP_TX: usize = 2048;
const ROUNDS: u32 = 10;
const ROOT_PEM_UNRELATED: &str = concat!(include_str!("../../certs/test-unrelated-root.pem"), "\0");

const GATEWAY: (&str, &CStr) = ("gateway.discord.gg", c"gateway.discord.gg");
const API: (&str, &CStr) = ("discord.com", c"discord.com");
/// 知らない SNI にも自分の証明書を返し、信頼するルートで検証できる接続先。
/// ホスト名の検証だけを失敗させる試験に使う (Discord 側は知らない SNI を拒否する)。
const HOSTNAME_TEST_HOST: &str = "dns.google";

// 公開エンドポイントへの要求。利用者やプロジェクトを特定する情報は入れない。
const UPGRADE_REQUEST: &[u8] = b"GET /?v=10&encoding=json HTTP/1.1\r\n\
Host: gateway.discord.gg\r\n\
Upgrade: websocket\r\n\
Connection: Upgrade\r\n\
Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
Sec-WebSocket-Version: 13\r\n\r\n";

const API_REQUEST: &[u8] = b"GET /api/v10/gateway HTTP/1.1\r\n\
Host: discord.com\r\n\
User-Agent: esp32-client/0.1\r\n\
Connection: close\r\n\r\n";

static LATENESS_MS_MAX: AtomicU32 = AtomicU32::new(0);

/// Heartbeat の代わりの定期処理。予定時刻からの遅れの最大値を記録する。
#[embassy_executor::task]
pub async fn ticker_task() -> ! {
    const PERIOD: Duration = Duration::from_millis(100);
    loop {
        let expected = Instant::now() + PERIOD;
        Timer::at(expected).await;
        let lateness = Instant::now().saturating_duration_since(expected);
        LATENESS_MS_MAX.fetch_max(lateness.as_millis() as u32, Ordering::Relaxed);
    }
}

fn log_heap(label: &str) {
    let stats = esp_alloc::HEAP.stats();
    info!(
        "probe: heap {label}: used={} peak={} free={}",
        stats.current_usage,
        stats.max_usage,
        esp_alloc::HEAP.free()
    );
}

struct Buffers {
    rx: [u8; TCP_RX],
    tx: [u8; TCP_TX],
}

impl Buffers {
    fn new() -> Box<Self> {
        Box::new(Self {
            rx: [0; TCP_RX],
            tx: [0; TCP_TX],
        })
    }
}

enum Outcome<'a> {
    Connected(Session<'a, TcpSocket<'a>>),
    /// TLS のハンドシェイクが失敗した。値は証明書の検証結果のフラグ。
    Rejected {
        flags: u32,
    },
    /// TLS を始める前、または時間切れ。証明書の判定はできていない。
    Inconclusive,
}

async fn connect<'a>(
    tls: TlsReference<'a>,
    stack: Stack<'a>,
    buffers: &'a mut Buffers,
    roots: &Certificate<'a>,
    host: &str,
    server_name: &'a CStr,
) -> Outcome<'a> {
    let started = Instant::now();
    let address = match with_timeout(TIMEOUT, stack.dns_query(host, DnsQueryType::A)).await {
        Ok(Ok(addresses)) if !addresses.is_empty() => addresses[0],
        _ => {
            warn!("probe: dns failed: {host}");
            return Outcome::Inconclusive;
        }
    };
    let resolved = Instant::now();

    let mut socket = TcpSocket::new(stack, &mut buffers.rx, &mut buffers.tx);
    socket.set_timeout(Some(TIMEOUT));
    if !matches!(
        with_timeout(TIMEOUT, socket.connect(IpEndpoint::new(address, 443))).await,
        Ok(Ok(()))
    ) {
        warn!("probe: tcp connect failed: {host}");
        return Outcome::Inconclusive;
    }
    let connected = Instant::now();

    let mut session = match Session::new(tls, socket, &tls::client_config(roots, server_name)) {
        Ok(session) => session,
        Err(error) => {
            warn!("probe: session setup failed: {error}");
            return Outcome::Inconclusive;
        }
    };

    LATENESS_MS_MAX.store(0, Ordering::Relaxed);
    let result = with_timeout(TIMEOUT, session.connect()).await;
    let finished = Instant::now();
    // 遅れた定期処理が記録される機会を作る。
    Timer::after(Duration::from_millis(150)).await;

    info!(
        "probe: {host}: dns={}ms tcp={}ms tls={}ms, max tick lateness={}ms",
        (resolved - started).as_millis(),
        (connected - resolved).as_millis(),
        (finished - connected).as_millis(),
        LATENESS_MS_MAX.load(Ordering::Relaxed)
    );

    match result {
        Ok(Ok(())) => {
            info!("probe: handshake ok, version={:?}", session.tls_version());
            Outcome::Connected(session)
        }
        Ok(Err(error)) => {
            let flags = session.tls_verification_details();
            info!("probe: handshake failed: {error}, verify flags={flags:#x}");
            Outcome::Rejected { flags }
        }
        Err(_) => {
            warn!("probe: handshake timed out");
            Outcome::Inconclusive
        }
    }
}

/// 要求を送り、応答の状態行だけを記録する。
async fn exchange(session: &mut Session<'_, TcpSocket<'_>>, request: &[u8]) -> bool {
    let started = Instant::now();
    let operation = async {
        session.write_all(request).await?;
        session.flush().await?;

        let mut response = [0; 256];
        let mut length = 0;
        while length < response.len() && !response[..length].contains(&b'\n') {
            let read = Read::read(session, &mut response[length..]).await?;
            if read == 0 {
                break;
            }
            length += read;
        }
        let line = response[..length].split(|&byte| byte == b'\r').next();
        info!(
            "probe: response: {} ({}ms)",
            line.and_then(|line| core::str::from_utf8(line).ok())
                .unwrap_or("<invalid>"),
            started.elapsed().as_millis()
        );
        Ok::<_, mbedtls_rs::SessionError>(length > 0)
    };

    match with_timeout(TIMEOUT, operation).await {
        Ok(Ok(received)) => received,
        Ok(Err(error)) => {
            warn!("probe: request failed: {error}");
            false
        }
        Err(_) => {
            warn!("probe: request timed out");
            false
        }
    }
}

/// Gateway への接続を保ったまま、REST への接続を繰り返す。
async fn concurrent(tls: TlsReference<'_>, stack: Stack<'_>, roots: &Certificate<'_>) {
    info!("probe: === concurrent connections ===");
    log_heap("before");

    let mut gateway_buffers = Buffers::new();
    let Outcome::Connected(mut gateway) = connect(
        tls,
        stack,
        &mut gateway_buffers,
        roots,
        GATEWAY.0,
        GATEWAY.1,
    )
    .await
    else {
        error!("probe: FAIL gateway connection");
        return;
    };
    log_heap("with 1 session");
    if !exchange(&mut gateway, UPGRADE_REQUEST).await {
        error!("probe: FAIL gateway upgrade");
    }

    for round in 1..=ROUNDS {
        let started = Instant::now();
        let mut api_buffers = Buffers::new();
        match connect(tls, stack, &mut api_buffers, roots, API.0, API.1).await {
            Outcome::Connected(mut api) => {
                log_heap("with 2 sessions");
                if exchange(&mut api, API_REQUEST).await {
                    info!(
                        "probe: PASS round {round}: connect and request took {}ms",
                        started.elapsed().as_millis()
                    );
                } else {
                    error!("probe: FAIL round {round}: request");
                }
                close(api).await;
            }
            _ => error!("probe: FAIL round {round}: second connection"),
        }
        log_heap("between rounds");
    }
    close(gateway).await;
}

/// 終了を通知してから接続を破棄する。失敗は検証の結果に影響しない。
async fn close(mut session: Session<'_, TcpSocket<'_>>) {
    let _ = with_timeout(Duration::from_secs(2), session.close()).await;
}

/// 接続が拒否され、検証結果に期待するフラグが立つことを確かめる。
async fn expect_rejection(
    tls: TlsReference<'_>,
    stack: Stack<'_>,
    roots: &Certificate<'_>,
    host: &str,
    server_name: &CStr,
    label: &str,
    expected_flag: u32,
) {
    info!("probe: === reject: {label} ===");
    let mut buffers = Buffers::new();
    match connect(tls, stack, &mut buffers, roots, host, server_name).await {
        Outcome::Connected(_) => error!("probe: FAIL accepted: {label}"),
        Outcome::Rejected { flags } if flags & expected_flag != 0 => {
            info!("probe: PASS rejected: {label}")
        }
        Outcome::Rejected { flags } => warn!(
            "probe: UNCLEAR rejected without the expected flag {expected_flag:#x}: {label}, flags={flags:#x}"
        ),
        Outcome::Inconclusive => warn!("probe: UNCLEAR not tested: {label}"),
    }
}

pub async fn run(tls: TlsReference<'_>, stack: Stack<'_>) {
    // Mbed TLS の検証結果フラグ (x509.h の MBEDTLS_X509_BADCERT_*)。
    const EXPIRED: u32 = 0x01;
    const CN_MISMATCH: u32 = 0x04;
    const NOT_TRUSTED: u32 = 0x08;
    const FUTURE: u32 = 0x0200;
    const YEAR_2000: u64 = 946_684_800;
    const YEAR_2040: u64 = 2_208_988_800;

    log_heap("before certificates");
    let roots = tls::roots();
    log_heap("after certificates");

    concurrent(tls, stack, &roots).await;
    log_heap("after concurrent");

    let unrelated = tls::parse_pem(ROOT_PEM_UNRELATED);
    expect_rejection(
        tls,
        stack,
        &unrelated,
        API.0,
        API.1,
        "untrusted root",
        NOT_TRUSTED,
    )
    .await;
    expect_rejection(
        tls,
        stack,
        &roots,
        HOSTNAME_TEST_HOST,
        c"wrong.example.com",
        "hostname mismatch",
        CN_MISMATCH,
    )
    .await;

    test_clock::set(TestClock::Fixed(YEAR_2040));
    expect_rejection(tls, stack, &roots, API.0, API.1, "expired", EXPIRED).await;
    test_clock::set(TestClock::Fixed(YEAR_2000));
    expect_rejection(tls, stack, &roots, API.0, API.1, "not yet valid", FUTURE).await;
    test_clock::set(TestClock::Unavailable);
    expect_rejection(
        tls,
        stack,
        &roots,
        API.0,
        API.1,
        "clock unavailable",
        u32::MAX,
    )
    .await;
    test_clock::set(TestClock::Real);

    // 上の拒否がネットワークの不調ではないことを確かめる。
    info!("probe: === control: valid connection after rejections ===");
    let mut buffers = Buffers::new();
    match connect(tls, stack, &mut buffers, &roots, API.0, API.1).await {
        Outcome::Connected(session) => {
            info!("probe: PASS control connection");
            close(session).await;
        }
        _ => error!("probe: FAIL control connection"),
    }
    stack::log_usage();
    info!("probe: done");
}

/// メインスタックの使用量の計測。未使用の領域に目印を書き、書き換えられた範囲を調べる。
pub mod stack {
    use core::ptr::{addr_of, read_volatile, write_volatile};
    use log::info;

    const PATTERN: u32 = 0xA5A5_5A5A;
    /// 末尾にあるスタックガードと、現在使っている範囲には触れない。
    const MARGIN: usize = 1024;

    unsafe extern "C" {
        static _stack_end_cpu0: u32;
        static _stack_start_cpu0: u32;
    }

    fn bounds() -> (usize, usize) {
        (
            addr_of!(_stack_end_cpu0) as usize,
            addr_of!(_stack_start_cpu0) as usize,
        )
    }

    /// メインスタック上で、起動直後に一度だけ呼ぶ。
    #[inline(never)]
    pub fn paint() {
        let marker = 0u32;
        let limit = addr_of!(marker) as usize - MARGIN;
        let mut address = bounds().0 + MARGIN;
        while address < limit {
            // SAFETY: スタックガードより上で、現在のフレームより十分に下の未使用領域。
            unsafe { write_volatile(address as *mut u32, PATTERN) };
            address += 4;
        }
    }

    pub fn log_usage() {
        let (end, start) = bounds();
        let mut address = end + MARGIN;
        // SAFETY: スタック領域内を読むだけ。
        while address < start && unsafe { read_volatile(address as *const u32) } == PATTERN {
            address += 4;
        }
        info!(
            "probe: main stack: size={} max used={}",
            start - end,
            start - address
        );
    }
}
