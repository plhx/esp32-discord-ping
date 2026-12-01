//! Wi-Fi の接続維持。SSID と BSSID はログに出さない。

use crate::infra::backoff::Backoff;
use crate::infra::config::{WIFI_PASSWORD, WIFI_SSID};
use embassy_time::{Duration, Timer, with_timeout};
use esp_radio::wifi::AuthenticationMethodConfig;
use esp_radio::wifi::Config;
use esp_radio::wifi::ConnectionError;
use esp_radio::wifi::ControllerConfig;
use esp_radio::wifi::WifiController;
use esp_radio::wifi::scan::ScanConfig;
use esp_radio::wifi::sta::StationConfig;
use log::{info, warn};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const DISCONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const SCAN_TIMEOUT: Duration = Duration::from_secs(10);

/// `config.toml` の値を使う Wi-Fi ドライバーの設定を作る。
pub fn controller_config() -> ControllerConfig {
    // 変換エラーの中身は表示しない (設定値が含まれないようにするため)。
    let Ok(ssid) = WIFI_SSID.try_into() else {
        panic!("invalid wifi.ssid");
    };
    let authentication = if WIFI_PASSWORD.is_empty() {
        AuthenticationMethodConfig::Open
    } else {
        let Ok(password) = WIFI_PASSWORD.try_into() else {
            panic!("invalid wifi.password");
        };
        AuthenticationMethodConfig::Wpa2Personal(password)
    };

    let station = StationConfig::default()
        .with_ssid(ssid)
        .with_authentication(authentication);

    ControllerConfig::default()
        .with_country_info(*b"JP")
        .with_initial_config(Config::Station(station))
}

/// 接続し、切断されたら再接続する。
#[embassy_executor::task]
pub async fn connection_task(mut controller: WifiController<'static>) -> ! {
    let mut backoff = Backoff::new(Duration::from_secs(1), Duration::from_secs(60));
    // 原因調査のスキャンは、接続に成功するまでに一度だけ行う。
    let mut diagnosed = false;
    #[cfg(feature = "test-reconnect")]
    let mut test_disconnect_pending = true;

    loop {
        info!("wifi: connecting");
        match with_timeout(CONNECT_TIMEOUT, controller.connect_async()).await {
            Ok(Ok(connected)) => {
                info!("wifi: connected, channel={}", connected.channel);
                backoff.reset();
                diagnosed = false;

                #[cfg(feature = "test-reconnect")]
                if core::mem::take(&mut test_disconnect_pending) {
                    Timer::after(Duration::from_secs(30)).await;
                    warn!("wifi: disconnecting for the reconnect test");
                    if let Err(error) = controller.disconnect_async().await {
                        warn!("wifi: test disconnect failed: {error:?}");
                    }
                }

                // すでに切断されていれば、すぐに `Err` が返る。
                match controller.wait_for_disconnect_async().await {
                    Ok(lost) => warn!(
                        "wifi: disconnected, reason={:?}, rssi={}",
                        lost.reason, lost.rssi
                    ),
                    Err(error) => warn!("wifi: not connected: {error:?}"),
                }
            }
            Ok(Err(ConnectionError::Failed(failed))) => {
                warn!(
                    "wifi: connection failed, reason={:?}, rssi={}",
                    failed.reason, failed.rssi
                );
                if !diagnosed {
                    diagnosed = true;
                    diagnose(&mut controller).await;
                }
            }
            Ok(Err(error)) => warn!("wifi: connection error: {error:?}"),
            Err(_) => {
                warn!("wifi: connection timed out");
                // 進行中の接続試行を取り消す。未接続ならエラーになるだけ。
                let _ = with_timeout(DISCONNECT_TIMEOUT, controller.disconnect_async()).await;
            }
        }

        let delay = backoff.next_delay();
        info!("wifi: retrying in {}s", delay.as_secs());
        Timer::after(delay).await;
    }
}

/// 設定した SSID のアクセスポイントがどう見えているかを記録する。
/// SSID、BSSID、ほかのアクセスポイントの情報は出力しない。
async fn diagnose(controller: &mut WifiController<'_>) {
    let Ok(ssid) = WIFI_SSID.try_into() else {
        return;
    };
    let config = ScanConfig::default().with_ssid(ssid);

    match with_timeout(SCAN_TIMEOUT, controller.scan_async(&config)).await {
        Ok(Ok(access_points)) => {
            info!(
                "wifi: scan found {} access point(s) with the configured SSID",
                access_points.len()
            );
            for access_point in access_points.iter().take(8) {
                info!(
                    "wifi:   auth={:?}, channel={}, rssi={}",
                    access_point.auth_method, access_point.channel, access_point.signal_strength
                );
            }
        }
        Ok(Err(error)) => warn!("wifi: scan failed: {error:?}"),
        Err(_) => warn!("wifi: scan timed out"),
    }
}
