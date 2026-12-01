//! ウォッチドッグ。非同期の実行全体が止まったら再起動する。
//!
//! 検出できるのはエグゼキューターが回らない状態だけで、個々のタスクが待ち続ける状態は
//! 検出できない。タスク側の通信の待ちには時間切れを設ける。

use embassy_time::{Duration, Timer};
use esp_hal::peripherals::TIMG1;
use esp_hal::time::Duration as HalDuration;
use esp_hal::timer::timg::MwdtStage;
use esp_hal::timer::timg::Wdt;

/// TLS のハンドシェイクが実行を止める時間 (約1秒) より十分に長くする。
const TIMEOUT_SECS: u64 = 30;
const FEED_INTERVAL: Duration = Duration::from_secs(5);

#[embassy_executor::task]
pub async fn feed_task(mut watchdog: Wdt<TIMG1<'static>>) -> ! {
    watchdog.set_timeout(MwdtStage::Stage0, HalDuration::from_secs(TIMEOUT_SECS));
    watchdog.enable();
    loop {
        watchdog.feed();
        Timer::after(FEED_INTERVAL).await;
    }
}
