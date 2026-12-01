//! TCP/IP スタック。アドレスは DHCP で取得する。

use embassy_net::{Config, Runner, Stack, StackResources};
use esp_hal::rng::Rng;
use esp_radio::wifi::Interface;
use static_cell::StaticCell;

/// DHCP、DNS、SNTP と、TLS 接続2本を想定した数。
const SOCKETS: usize = 6;

pub fn new(interface: Interface) -> (Stack<'static>, Runner<'static, Interface>) {
    static RESOURCES: StaticCell<StackResources<SOCKETS>> = StaticCell::new();

    let rng = Rng::new();
    let seed = (u64::from(rng.random()) << 32) | u64::from(rng.random());

    embassy_net::new(
        interface,
        Config::dhcpv4(Default::default()),
        RESOURCES.init(StackResources::new()),
        seed,
    )
}

#[embassy_executor::task]
pub async fn run_task(mut runner: Runner<'static, Interface>) -> ! {
    runner.run().await
}
