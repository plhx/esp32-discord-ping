use crate::domain::models::identify_budget::IdentifyBudget;
use crate::domain::repositories::identify_budget::IIdentifyBudgetRepository;

/// Identify を送ってよいかを判断し、残りの回数を保存する。
pub struct GatewayIdentifyCommandService<R> {
    repository: R,
    budget: IdentifyBudget,
    restored: bool,
}

impl<R: IIdentifyBudgetRepository> GatewayIdentifyCommandService<R> {
    /// 保存した状態があれば引き継ぐ。
    pub fn new(repository: R) -> Self {
        let saved = repository.load();
        Self {
            repository,
            restored: saved.is_some(),
            budget: saved.unwrap_or_default(),
        }
    }

    /// 1回分を使い、残りの回数を返す。使えなければ、待つ時間を返す。
    /// `unix_ms` には再起動で戻らない時刻を渡す。
    pub fn execute(&mut self, unix_ms: u64) -> Result<u32, u64> {
        let taken = self.budget.take(unix_ms);
        // 接続の途中で再起動しても回数が残るように、すぐに保存する。
        self.repository.save(&self.budget);
        taken.map(|()| self.budget.available())
    }

    /// 保存した状態を引き継いだなら、その時点の残りの回数。
    pub fn restored_available(&self) -> Option<u32> {
        self.restored.then(|| self.budget.available())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::models::identify_budget::BURST;
    use crate::domain::models::identify_budget::REFILL_MS;
    use std::cell::Cell;

    struct FakeRepository<'a>(&'a Cell<Option<(u32, u64)>>);

    impl IIdentifyBudgetRepository for FakeRepository<'_> {
        fn load(&self) -> Option<IdentifyBudget> {
            let (available, refilled_at) = self.0.get()?;
            IdentifyBudget::from_parts(available, refilled_at)
        }

        fn save(&mut self, budget: &IdentifyBudget) {
            self.0.set(Some((budget.available(), budget.refilled_at())));
        }
    }

    #[test]
    fn execute_001() {
        let saved = Cell::new(None);
        let mut service = GatewayIdentifyCommandService::new(FakeRepository(&saved));

        assert_eq!(service.restored_available(), None);
        assert_eq!(service.execute(1_000), Ok(BURST - 1));
        assert_eq!(saved.get(), Some((BURST - 1, 1_000)));
    }

    #[test]
    fn execute_002() {
        let saved = Cell::new(Some((0, 1_000)));
        let mut service = GatewayIdentifyCommandService::new(FakeRepository(&saved));

        assert_eq!(service.restored_available(), Some(0));
        assert_eq!(service.execute(1_000), Err(REFILL_MS));
    }
}
