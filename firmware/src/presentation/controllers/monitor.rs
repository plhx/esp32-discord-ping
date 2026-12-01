//! 稼働状況の記録。

use crate::infra::clock;
use embassy_net::Stack;
use embassy_net::dns::DnsQueryType;
use embassy_time::{Duration, Instant, Timer, with_timeout};
use log::{info, warn};

/// ネットワークの状態の変化と、定期的な稼働状況を記録する。
#[allow(
    clippy::large_stack_frames,
    reason = "DNS の結果を含む Future は大きいが、メインタスクで一度だけ実行する"
)]
pub async fn run(stack: Stack<'static>) -> ! {
    let mut was_up = false;
    let mut ticks: u32 = 0;

    loop {
        let is_up = stack.is_config_up();
        if is_up != was_up {
            was_up = is_up;
            if is_up {
                info!("net: DHCP configured");
                // Discord に接続する前の確認として、名前解決だけを行う。
                resolve(stack, "gateway.discord.gg").await;
                resolve(stack, "discord.com").await;
            } else {
                warn!("net: down");
            }
        }

        if ticks.is_multiple_of(10) {
            info!(
                "alive: uptime={}s, unix={:?}, net={}, heap used={} peak={} free={}",
                Instant::now().as_secs(),
                clock::unix_micros().map(|micros| micros / 1_000_000),
                is_up,
                esp_alloc::HEAP.used(),
                esp_alloc::HEAP.stats().max_usage,
                esp_alloc::HEAP.free()
            );
        }
        ticks = ticks.wrapping_add(1);
        Timer::after(Duration::from_secs(1)).await;
    }
}

async fn resolve(stack: Stack<'static>, host: &str) {
    let query = stack.dns_query(host, DnsQueryType::A);
    match with_timeout(Duration::from_secs(5), query).await {
        Ok(Ok(addresses)) => info!("dns: {host} -> {} address(es)", addresses.len()),
        Ok(Err(error)) => warn!("dns: {host} failed: {error:?}"),
        Err(_) => warn!("dns: {host} timed out"),
    }
}
