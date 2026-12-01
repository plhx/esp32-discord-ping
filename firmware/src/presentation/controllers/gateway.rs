//! Gateway への接続を保ち、切れたらつなぎ直す。受け取ったイベントはユースケースに渡す。
//!
//! 通信は `infra::discord::gateway_connection`、セッションと回数制限の判断は
//! `discord-core` が行う。ここは順序と再接続の間隔だけを決める。

use crate::infra::backoff::Backoff;
use crate::infra::clock;
use crate::infra::discord::gateway_connection::End;
use crate::infra::discord::gateway_connection::GatewayConnection;
use crate::infra::discord::gateway_connection::GatewayError;
use crate::infra::discord::gateway_connection::IGatewayEventHandler;
use crate::infra::discord::gateway_connection::RECEIVE_BUFFER;
use crate::infra::repositories::identify_budget::RtcIdentifyBudgetRepository;
use crate::infra::repositories::reply_queue::ChannelReplyQueueRepository;
use discord_core::application::services::gateway_identify_command::GatewayIdentifyCommandService;
use discord_core::application::services::interaction_command::InteractionCommandService;
use discord_core::domain::models::gateway::Event;
use discord_core::domain::models::gateway::Gateway;
use discord_core::domain::models::gateway::Target;
use embassy_futures::select::{Either, select};
use embassy_net::Stack;
use embassy_time::{Duration, Instant, Timer};
use esp_hal::rng::Rng;
use log::{error, info, warn};
use mbedtls_rs::{Certificate, TlsReference};

/// スラッシュコマンドの受信に Intent は要らない。
const INTENTS: u32 = 0;
/// これより長く続いた接続の後は、再接続の間隔を最初に戻す。
const CONNECTION_STABLE_AFTER: Duration = Duration::from_secs(60);

struct EventHandler {
    interactions: InteractionCommandService<ChannelReplyQueueRepository>,
}

impl IGatewayEventHandler for EventHandler {
    fn handle(&mut self, event: Event<'_>, received: Instant) {
        match event {
            Event::Ready => info!("gateway: READY"),
            Event::Resumed => info!("gateway: RESUMED"),
            Event::Interaction(interaction) => {
                let command = interaction.command_name();
                info!("gateway: interaction received, command={command:?}");
                if let Err(error) = self
                    .interactions
                    .execute(&interaction, received.as_millis())
                {
                    warn!("gateway: cannot reply: {error:?}");
                }
            }
            Event::Other(name) => info!("gateway: event {name}"),
        }
    }
}

/// Gateway への接続を保ち、切れたらつなぎ直す。
#[embassy_executor::task]
pub async fn connection_task(
    tls_reference: TlsReference<'static>,
    stack: Stack<'static>,
    roots: Certificate<'static>,
) -> ! {
    let mut connection = GatewayConnection::take();
    let mut handler = EventHandler {
        interactions: InteractionCommandService::new(ChannelReplyQueueRepository),
    };
    let mut gateway = Gateway::new(INTENTS);
    let mut identify = GatewayIdentifyCommandService::new(RtcIdentifyBudgetRepository);
    match identify.restored_available() {
        Some(available) => info!("gateway: identify budget restored, available={available}"),
        None => info!("gateway: identify budget starts fresh"),
    }
    let mut backoff = Backoff::new(Duration::from_secs(1), Duration::from_secs(5 * 60));

    loop {
        stack.wait_config_up().await;
        // 証明書の有効期限と Identify の制限に実時刻を使うので、時刻が合うまで接続しない。
        while clock::unix_micros().is_none() {
            Timer::after(Duration::from_millis(500)).await;
        }
        // 新しいセッションは Identify を使うので、回数を制限する。
        if gateway.target() == Target::Initial {
            while let Some(now) = clock::unix_micros() {
                match identify.execute(now / 1_000) {
                    Ok(left) => {
                        info!("gateway: identify budget left={left}");
                        break;
                    }
                    Err(wait) => {
                        warn!("gateway: identify limit, waiting {}s", wait.div_ceil(1000));
                        Timer::after(Duration::from_millis(wait)).await;
                    }
                }
            }
        }

        let started = Instant::now();
        let session = connection.run(tls_reference, stack, &roots, &mut gateway, &mut handler);
        // ネットワークが切れたら ACK の時間切れを待たずに接続を捨てる。
        // 接続ごと捨てるので、通信の途中で中断してもよい。
        let result = match select(session, stack.wait_config_down()).await {
            Either::First(result) => result,
            Either::Second(()) => Err(GatewayError::NetworkDown),
        };

        let close_code = match result {
            Ok(End::ClosedByServer(code)) => {
                warn!("gateway: closed by the server, code={code:?}");
                code
            }
            Ok(End::Reconnect(reason)) => {
                warn!("gateway: reconnecting: {reason:?}");
                None
            }
            Err(error) if error.is_message_too_large() => {
                // 再開すると同じメッセージが届くので、新しいセッションを始める。
                error!("gateway: {error}, receive buffer is {RECEIVE_BUFFER} bytes");
                gateway.forget_session();
                None
            }
            Err(error) => {
                warn!("gateway: connection lost: {error}");
                None
            }
        };
        if let Err(fatal) = gateway.closed(close_code) {
            // 設定の誤りなので、つなぎ直さない。
            error!(
                "gateway: stopped, close code {} needs a configuration fix",
                fatal.close_code
            );
            core::future::pending::<()>().await;
        }

        if started.elapsed() >= CONNECTION_STABLE_AFTER {
            backoff.reset();
        }
        // 多数の端末が同時につなぎ直さないように、最大1秒ずらす。
        let jitter = Duration::from_millis(u64::from(Rng::new().random() % 1_000));
        let delay = backoff.next_delay() + jitter;
        info!("gateway: retrying in {}ms", delay.as_millis());
        Timer::after(delay).await;
    }
}
