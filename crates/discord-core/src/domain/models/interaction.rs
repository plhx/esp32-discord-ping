//! 利用者の操作 (Interaction) と、その返信。

use alloc::borrow::Cow;
use core::fmt;

/// Discord が最初の返信を待つ時間。過ぎると token が使えなくなる。
pub const REPLY_DEADLINE_MS: u64 = 3_000;

/// 受信した Interaction のうち、返信に必要な値。
///
/// 受信バッファを借用するので、次の受信より後まで使う値はコピーすること。
#[derive(Clone)]
pub struct Interaction<'a> {
    pub id: Cow<'a, str>,
    /// 返信に使う秘密の値。ログに出さないこと。
    pub token: Cow<'a, str>,
    pub kind: u8,
    /// 操作の対象の名前。ない種類の操作もある。
    pub name: Option<Cow<'a, str>>,
}

/// Interaction へのメッセージでの返信。
#[derive(Debug)]
pub struct InteractionReply<'a> {
    pub interaction: &'a Interaction<'a>,
    pub content: &'static str,
}

impl Interaction<'_> {
    /// `kind` がスラッシュコマンドなどのアプリケーションコマンドを表す値。
    pub const APPLICATION_COMMAND: u8 = 2;

    /// アプリケーションコマンドなら、その名前。
    pub fn command_name(&self) -> Option<&str> {
        if self.kind != Self::APPLICATION_COMMAND {
            return None;
        }
        self.name.as_deref()
    }
}

// token を伏せるために手で実装する。
impl fmt::Debug for Interaction<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Interaction")
            .field("id", &self.id)
            .field("token", &"<redacted>")
            .field("kind", &self.kind)
            .field("name", &self.name)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn interaction(kind: u8, name: Option<&str>) -> Interaction<'_> {
        Interaction {
            id: "1".into(),
            token: "secret-token".into(),
            kind,
            name: name.map(Cow::Borrowed),
        }
    }

    #[test]
    fn interaction_001() {
        let command = interaction(Interaction::APPLICATION_COMMAND, Some("ping"));
        assert_eq!(command.command_name(), Some("ping"));
        assert_eq!(interaction(3, Some("ping")).command_name(), None);
        assert_eq!(
            interaction(Interaction::APPLICATION_COMMAND, None).command_name(),
            None
        );
    }

    #[test]
    fn interaction_002() {
        let printed = format!("{:?}", interaction(2, Some("ping")));
        assert!(!printed.contains("secret-token"));
        assert!(printed.contains("<redacted>"));
    }
}
