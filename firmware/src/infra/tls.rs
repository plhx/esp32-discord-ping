//! TLS (Mbed TLS) の初期化と、サーバー証明書の検証に使う設定。
//!
//! 証明書の検証は常に必須にする。有効期限の検査には実時刻が必要で、
//! 時刻が未同期のあいだはハンドシェイクが失敗する。

use crate::infra::clock;
use core::ffi::CStr;
use embassy_time::Instant;
use esp_hal::rng::Trng;
use mbedtls_rs::sys::hook::timer::{MbedtlsTimer, hook_timer};
use mbedtls_rs::sys::hook::wall_clock::{MbedtlsWallClock, hook_wall_clock};
use mbedtls_rs::sys::{mbedtls_ms_time_t, tm};
use mbedtls_rs::{AuthMode, Certificate, ClientSessionConfig, SessionConfig, Tls, TlsError, X509};

/// Discord の証明書チェーンの起点になるルート (GTS Root R1 と R4)。
/// Discord が認証局を切り替えると接続できなくなるので、そのときは更新する。
const ROOTS_PEM: &str = concat!(include_str!("../../certs/roots.pem"), "\0");

struct Clock;

impl MbedtlsWallClock for Clock {
    fn instant(&self) -> Option<tm> {
        let seconds = i64::try_from(unix_seconds()?).ok()?;
        let datetime = time::OffsetDateTime::from_unix_timestamp(seconds).ok()?;
        Some(tm {
            tm_sec: datetime.second().into(),
            tm_min: datetime.minute().into(),
            tm_hour: datetime.hour().into(),
            tm_mday: datetime.day().into(),
            tm_mon: i32::from(u8::from(datetime.month())) - 1,
            tm_year: datetime.year() - 1900,
            tm_wday: datetime.weekday().number_days_from_sunday().into(),
            tm_yday: i32::from(datetime.ordinal()) - 1,
            tm_isdst: 0,
        })
    }
}

impl MbedtlsTimer for Clock {
    fn now(&self) -> mbedtls_ms_time_t {
        Instant::now().as_millis() as mbedtls_ms_time_t
    }
}

#[cfg(not(feature = "tls-probe"))]
fn unix_seconds() -> Option<u64> {
    clock::unix_micros().map(|micros| micros / 1_000_000)
}

#[cfg(feature = "tls-probe")]
fn unix_seconds() -> Option<u64> {
    match test_clock::get() {
        test_clock::TestClock::Real => clock::unix_micros().map(|micros| micros / 1_000_000),
        test_clock::TestClock::Fixed(seconds) => Some(seconds),
        test_clock::TestClock::Unavailable => None,
    }
}

/// 期限切れなどを再現するために、TLS が参照する時刻だけを差し替える。
#[cfg(feature = "tls-probe")]
pub mod test_clock {
    use core::cell::Cell;
    use critical_section::Mutex;

    #[derive(Debug, Clone, Copy)]
    pub enum TestClock {
        Real,
        Fixed(u64),
        Unavailable,
    }

    static CURRENT: Mutex<Cell<TestClock>> = Mutex::new(Cell::new(TestClock::Real));

    pub fn set(value: TestClock) {
        critical_section::with(|cs| CURRENT.borrow(cs).set(value));
    }

    pub fn get() -> TestClock {
        critical_section::with(|cs| CURRENT.borrow(cs).get())
    }
}

/// Mbed TLS を初期化する。呼び出しは一度だけ。
pub fn init(trng: &'static mut Trng) -> Result<Tls<'static>, TlsError> {
    static CLOCK: Clock = Clock;
    // SAFETY: Mbed TLS を使い始める前に登録し、以後は変更しない。
    unsafe {
        hook_timer(Some(&CLOCK));
        hook_wall_clock(Some(&CLOCK));
    }
    Tls::new(trng)
}

/// 信頼するルート証明書を読み込む。
pub fn roots() -> Certificate<'static> {
    parse_pem(ROOTS_PEM)
}

/// 末尾が NUL の PEM を読み込む。埋め込みの証明書にだけ使う。
pub(crate) fn parse_pem(pem: &'static str) -> Certificate<'static> {
    let pem = CStr::from_bytes_with_nul(pem.as_bytes()).expect("PEM must end with a single NUL");
    Certificate::new(X509::PEM(pem)).expect("invalid embedded certificate")
}

/// 証明書チェーン、有効期限、ホスト名を検証するクライアント設定。
pub fn client_config<'a>(roots: &Certificate<'a>, server_name: &'a CStr) -> SessionConfig<'a> {
    let mut config = ClientSessionConfig::new();
    config.ca_chain = Some(roots.clone());
    config.server_name = Some(server_name);
    config.auth_mode = AuthMode::Required;
    SessionConfig::Client(config)
}
