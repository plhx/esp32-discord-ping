//! Identify の回数の状態を RTC メモリに保存する。
//!
//! パニックやウォッチドッグによる再起動では値が残る。電源を切ると失われる。

use core::sync::atomic::Ordering;
use discord_core::domain::models::identify_budget::IdentifyBudget;
use discord_core::domain::repositories::identify_budget::IIdentifyBudgetRepository;
use discord_core::infra::persistence::identify_budget_snapshot;
use discord_core::infra::persistence::identify_budget_snapshot::SNAPSHOT_LEN;
use portable_atomic::AtomicU32;

#[esp_hal::ram(unstable(rtc_fast, persistent))]
static SNAPSHOT: [AtomicU32; SNAPSHOT_LEN] = [const { AtomicU32::new(0) }; SNAPSHOT_LEN];

pub struct RtcIdentifyBudgetRepository;

impl IIdentifyBudgetRepository for RtcIdentifyBudgetRepository {
    fn load(&self) -> Option<IdentifyBudget> {
        identify_budget_snapshot::decode(core::array::from_fn(|index| {
            SNAPSHOT[index].load(Ordering::Relaxed)
        }))
    }

    fn save(&mut self, budget: &IdentifyBudget) {
        let snapshot = identify_budget_snapshot::encode(budget);
        for (word, value) in SNAPSHOT.iter().zip(snapshot) {
            word.store(value, Ordering::Relaxed);
        }
    }
}
