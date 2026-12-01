#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "mem::forget is generally not safe to do with esp_hal types, especially those \
    holding buffers for the duration of a data transfer."
)]
#![deny(clippy::large_stack_frames)]

use embassy_executor::Spawner;
#[cfg(any(feature = "tls-probe", feature = "test-panic", feature = "test-hang"))]
use embassy_time::{Duration, Timer};
use esp_backtrace as _;
use esp_hal::clock::CpuClock;
use esp_hal::delay::Delay;
use esp_hal::rng::{Trng, TrngSource};
use esp_hal::timer::timg::TimerGroup;
use esp_radio::wifi::{Interface, WifiController};
use firmware::infra::network::{stack as net, wifi};
use firmware::infra::{board, clock, tls, watchdog};
use firmware::presentation::controllers::monitor;
#[cfg(not(feature = "tls-probe"))]
use firmware::presentation::controllers::{gateway, interaction_reply};
use log::info;
#[cfg(all(feature = "test-hang", not(feature = "test-panic")))]
use log::warn;
use mbedtls_rs::Tls;
use mbedtls_rs::sys::hook::backend::esp::EspAccel;
use static_cell::StaticCell;

extern crate alloc;

// esp-idf のブートローダーが要求するアプリ記述子を、既定の内容で作る。
// 詳細: <https://docs.espressif.com/projects/esp-idf/en/stable/esp32/api-reference/system/app_image_format.html#application-description>
esp_bootloader_esp_idf::esp_app_desc!();

/// パニックの内容が出力された後に呼ばれる。止まったままにせず再起動する。
#[unsafe(no_mangle)]
extern "Rust" fn custom_halt() -> ! {
    // 起動直後のパニックが続いても、再起動の間隔が空くようにする。
    Delay::new().delay_millis(PANIC_RESTART_DELAY_MS);
    esp_hal::system::software_reset()
}

const PANIC_RESTART_DELAY_MS: u32 = 3_000;

#[allow(
    clippy::large_stack_frames,
    reason = "it's not unusual to allocate larger buffers etc. in main"
)]
#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    #[cfg(feature = "tls-probe")]
    firmware::diagnostics::tls_probe::stack::paint();

    esp_println::logger::init_logger_from_env();

    let config = esp_hal::Config::default().with_cpu_clock(CpuClock::max());
    let peripherals = esp_hal::init(config);

    // ブートローダーが使っていた領域と、通常の DRAM の2か所をヒープにする。
    esp_alloc::heap_allocator!(#[esp_hal::ram(reclaimed)] size: 98768);
    // 残りの DRAM はメインスタックになる。増やすときは通常版でスタックの使用量を確認する
    // (tls-probe の版はスタックの領域が大きいので、判断に使わない)。
    esp_alloc::heap_allocator!(size: 80 * 1024);

    // 2つ目のコアは起動しない (CLAUDE.md の「ボードの制約」と infra/board.rs を参照)。
    let timg0 = TimerGroup::new(peripherals.TIMG0);
    esp_rtos::start(timg0.timer0, peripherals.FROM_CPU_INTR0);

    board::report();
    info!("boot: reset reason={:?}", esp_hal::system::reset_reason());
    static TRNG: StaticCell<Trng> = StaticCell::new();
    // TRNG を使う間は保持する必要がある。
    let _trng_source = TrngSource::new(peripherals.RNG, peripherals.ADC1);
    let trng = TRNG.init(Trng::try_new().expect("TRNG source is not enabled"));
    // RSA の演算だけをハードウェアに任せる。Mbed TLS を使う前に登録する。
    let mut accel = EspAccel::new().with_rsa(peripherals.RSA);
    let accel_queue = accel.start();
    // SAFETY: Mbed TLS の初期化より前に登録する。この関数は戻らないので、
    // 登録先は TLS を使うあいだ有効。
    let _accel_hooks = unsafe { accel_queue.hook() };
    static TLS: StaticCell<Tls<'static>> = StaticCell::new();
    let tls = TLS.init(tls::init(trng).expect("Failed to initialize TLS"));
    info!("TLS init: ok");

    let wifi_controller = WifiController::new(peripherals.WIFI, wifi::controller_config())
        .expect("Failed to initialize Wi-Fi controller");
    let (stack, runner) = net::new(Interface::station());

    let watchdog_timer = TimerGroup::new(peripherals.TIMG1).wdt;
    spawner.spawn(watchdog::feed_task(watchdog_timer).expect("watchdog task already running"));
    #[cfg(any(feature = "test-panic", feature = "test-hang"))]
    spawner.spawn(fault_task().expect("fault task already running"));
    spawner.spawn(net::run_task(runner).expect("net task already running"));
    spawner.spawn(wifi::connection_task(wifi_controller).expect("wifi task already running"));
    spawner.spawn(clock::sync_task(stack).expect("clock task already running"));

    #[cfg(feature = "tls-probe")]
    {
        use firmware::diagnostics::tls_probe;

        spawner.spawn(tls_probe::ticker_task().expect("ticker task already running"));
        let probe = async {
            stack.wait_config_up().await;
            while clock::unix_micros().is_none() {
                Timer::after(Duration::from_millis(200)).await;
            }
            tls_probe::run(tls.reference(), stack).await;
            core::future::pending::<()>().await
        };
        embassy_futures::join::join(monitor::run(stack), probe).await;
        unreachable!()
    }

    // tls-probe は接続を自分で作るので、Gateway と同時には動かさない。
    #[cfg(not(feature = "tls-probe"))]
    {
        let roots = tls::roots();
        spawner.spawn(
            interaction_reply::reply_task(tls.reference(), stack, roots.clone())
                .expect("reply task already running"),
        );
        spawner.spawn(
            gateway::connection_task(tls.reference(), stack, roots)
                .expect("gateway task already running"),
        );
        monitor::run(stack).await
    }
}

/// 回復を確認するための障害を起こす。
#[cfg(any(feature = "test-panic", feature = "test-hang"))]
#[embassy_executor::task]
async fn fault_task() {
    Timer::after(Duration::from_secs(25)).await;
    #[cfg(feature = "test-panic")]
    panic!("test-panic: intentional panic");
    #[cfg(all(feature = "test-hang", not(feature = "test-panic")))]
    {
        warn!("test-hang: blocking the executor");
        loop {
            core::hint::spin_loop();
        }
    }
}
