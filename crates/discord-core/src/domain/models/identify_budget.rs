//! Identify の回数の制限。
//!
//! Identify は24時間に1000回までで、超えるとトークンが再発行される。
//! 続けて [`BURST`] 回まで許可し、以後は [`REFILL_MS`] ごとに1回ずつ回復する。
//! 24時間の回数は最大でも `BURST + 24時間 / REFILL_MS` (725回) になる。
//!
//! 再起動を繰り返しても制限できるように、状態は保存して引き継ぐ。そのため、時刻には
//! 再起動で戻らないもの (Unix 時刻) を渡す。

pub const BURST: u32 = 5;
pub const REFILL_MS: u64 = 2 * 60 * 1_000;

#[derive(Debug)]
pub struct IdentifyBudget {
    available: u32,
    /// 回復の起点。
    refilled_at: u64,
}

impl IdentifyBudget {
    /// 保存した値から作る。ありえない値なら `None`。
    pub fn from_parts(available: u32, refilled_at: u64) -> Option<Self> {
        (available <= BURST).then_some(Self {
            available,
            refilled_at,
        })
    }

    pub const fn new() -> Self {
        Self {
            available: BURST,
            refilled_at: 0,
        }
    }

    /// 待たずに使える回数 (最後に [`IdentifyBudget::take`] を呼んだ時点)。
    pub fn available(&self) -> u32 {
        self.available
    }

    /// 回復の起点の時刻。
    pub fn refilled_at(&self) -> u64 {
        self.refilled_at
    }

    /// 1回分を使う。使えなければ、使えるようになるまでの時間を返す。
    pub fn take(&mut self, now: u64) -> Result<(), u64> {
        // 時刻が戻った場合は、そこから回復を数え直す。待ち時間が延び続けないようにする。
        self.refilled_at = self.refilled_at.min(now);
        let refills = now.saturating_sub(self.refilled_at) / REFILL_MS;
        if refills > 0 {
            let added = u32::try_from(refills).unwrap_or(BURST);
            self.available = self.available.saturating_add(added).min(BURST);
            self.refilled_at += refills * REFILL_MS;
        }

        if self.available == 0 {
            return Err(self.refilled_at + REFILL_MS - now);
        }
        // 満杯の状態から使い始めた時刻を、回復の起点にする。
        if self.available == BURST {
            self.refilled_at = now;
        }
        self.available -= 1;
        Ok(())
    }
}

impl Default for IdentifyBudget {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identify_budget_001() {
        let mut budget = IdentifyBudget::new();
        for _ in 0..BURST {
            assert_eq!(budget.take(1_000), Ok(()));
        }

        assert_eq!(budget.take(1_000), Err(REFILL_MS));
        assert_eq!(budget.take(1_000 + REFILL_MS - 1), Err(1));
        assert_eq!(budget.take(1_000 + REFILL_MS), Ok(()));
        assert_eq!(budget.take(1_000 + REFILL_MS), Err(REFILL_MS));
    }

    #[test]
    fn identify_budget_002() {
        let mut budget = IdentifyBudget::new();
        for _ in 0..BURST {
            budget.take(0).unwrap();
        }
        let later = REFILL_MS * 1_000;
        for _ in 0..BURST {
            assert_eq!(budget.take(later), Ok(()));
        }
        assert!(budget.take(later).is_err());
    }

    #[test]
    fn identify_budget_003() {
        const DAY_MS: u64 = 24 * 60 * 60 * 1_000;
        for step in [1_000, 7_919, REFILL_MS - 1] {
            let mut budget = IdentifyBudget::new();
            let used = (0..DAY_MS)
                .step_by(step as usize)
                .filter(|&now| budget.take(now).is_ok())
                .count();
            assert!(used < 1_000, "step={step} used={used}");
        }
    }

    #[test]
    fn identify_budget_004() {
        let mut budget = IdentifyBudget::new();
        for _ in 0..BURST {
            budget.take(1_000_000_000).unwrap();
        }

        assert_eq!(budget.take(5_000), Err(REFILL_MS));
        assert_eq!(budget.take(5_000 + REFILL_MS), Ok(()));
    }

    #[test]
    fn identify_budget_005() {
        assert!(IdentifyBudget::from_parts(BURST, 0).is_some());
        assert!(IdentifyBudget::from_parts(BURST + 1, 0).is_none());
    }
}
