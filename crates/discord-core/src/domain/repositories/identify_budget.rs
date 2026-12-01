use crate::domain::models::identify_budget::IdentifyBudget;

/// 再起動をまたいで Identify の回数の状態を保存する。
pub trait IIdentifyBudgetRepository {
    /// 保存がないか壊れていれば `None`。
    fn load(&self) -> Option<IdentifyBudget>;

    fn save(&mut self, budget: &IdentifyBudget);
}
