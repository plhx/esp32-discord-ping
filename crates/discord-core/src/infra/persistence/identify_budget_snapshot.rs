//! Identify の回数の状態を保存する形式。RTC メモリのように、壊れた値や
//! 初期化されていない値が読める保存先を想定して、目印と検査値を付ける。

use crate::domain::models::identify_budget::IdentifyBudget;

/// 保存した状態の語数。
pub const SNAPSHOT_LEN: usize = 5;
/// 保存した状態の目印 (形式を変えたら値も変える)。
const SNAPSHOT_MAGIC: u32 = 0x1DB0_0001;

/// 保存した状態から戻す。壊れていれば `None`。
pub fn decode(snapshot: [u32; SNAPSHOT_LEN]) -> Option<IdentifyBudget> {
    let [magic, available, low, high, stored] = snapshot;
    if magic != SNAPSHOT_MAGIC || stored != checksum(magic, available, low, high) {
        return None;
    }
    IdentifyBudget::from_parts(available, (u64::from(high) << 32) | u64::from(low))
}

pub fn encode(budget: &IdentifyBudget) -> [u32; SNAPSHOT_LEN] {
    let available = budget.available();
    let low = budget.refilled_at() as u32;
    let high = (budget.refilled_at() >> 32) as u32;
    let checksum = checksum(SNAPSHOT_MAGIC, available, low, high);
    [SNAPSHOT_MAGIC, available, low, high, checksum]
}

/// 書き込みの途中で再起動した状態や、初期化されていないメモリを見分ける。
fn checksum(magic: u32, available: u32, low: u32, high: u32) -> u32 {
    [magic, available, low, high]
        .iter()
        .fold(0x811C_9DC5, |hash, &word| {
            (hash ^ word).wrapping_mul(0x0100_0193)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::models::identify_budget::BURST;
    use crate::domain::models::identify_budget::REFILL_MS;

    #[test]
    fn decode_001() {
        const NOW: u64 = 1_795_000_000_000;
        let mut budget = IdentifyBudget::new();
        for _ in 0..BURST {
            assert_eq!(budget.take(NOW), Ok(()));
        }

        let mut restored = decode(encode(&budget)).unwrap();

        assert_eq!(restored.available(), 0);
        assert_eq!(restored.take(NOW + 1_000), Err(REFILL_MS - 1_000));
        assert_eq!(restored.take(NOW + REFILL_MS), Ok(()));
    }

    #[test]
    fn decode_002() {
        let valid = {
            let mut budget = IdentifyBudget::new();
            budget.take(u64::from(u32::MAX) + 10).unwrap();
            encode(&budget)
        };
        assert!(decode(valid).is_some());
        assert!(decode([0; SNAPSHOT_LEN]).is_none());
        assert!(decode([u32::MAX; SNAPSHOT_LEN]).is_none());
        for index in 0..SNAPSHOT_LEN {
            let mut broken = valid;
            broken[index] ^= 1;
            assert!(decode(broken).is_none(), "word {index}");
        }
    }

    #[test]
    fn decode_003() {
        const DAY_MS: u64 = 24 * 60 * 60 * 1_000;
        let mut snapshot = encode(&IdentifyBudget::new());
        let used = (0..DAY_MS)
            .step_by(7_000)
            .filter(|&elapsed| {
                let mut budget = decode(snapshot).unwrap();
                let allowed = budget.take(1_795_000_000_000 + elapsed).is_ok();
                snapshot = encode(&budget);
                allowed
            })
            .count();
        assert!(used < 1_000, "used={used}");
    }
}
