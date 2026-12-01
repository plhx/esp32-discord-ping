use crate::domain::models::interaction::Interaction;
use crate::domain::repositories::reply_queue::IReplyQueueRepository;
use crate::domain::services::ping::PingDomainService;

/// 受け取った Interaction に対応する返信を依頼する。
pub struct InteractionCommandService<Q> {
    queue: Q,
}

impl<Q: IReplyQueueRepository> InteractionCommandService<Q> {
    pub fn new(queue: Q) -> Self {
        Self { queue }
    }

    /// 対応するコマンドがなければ何もしない。
    pub fn execute(
        &mut self,
        interaction: &Interaction<'_>,
        received_ms: u64,
    ) -> Result<(), Q::Error> {
        match PingDomainService.execute(interaction) {
            Some(reply) => self.queue.send(&reply, received_ms),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::models::interaction::InteractionReply;

    #[derive(Default)]
    struct FakeQueue {
        sent: Vec<(String, &'static str, u64)>,
        full: bool,
    }

    impl IReplyQueueRepository for &mut FakeQueue {
        type Error = ();

        fn send(&mut self, reply: &InteractionReply<'_>, received_ms: u64) -> Result<(), ()> {
            if self.full {
                return Err(());
            }
            let id = reply.interaction.id.to_string();
            self.sent.push((id, reply.content, received_ms));
            Ok(())
        }
    }

    fn command(name: &str) -> Interaction<'_> {
        Interaction {
            id: "7".into(),
            token: "token".into(),
            kind: Interaction::APPLICATION_COMMAND,
            name: Some(name.into()),
        }
    }

    #[test]
    fn execute_001() {
        let mut queue = FakeQueue::default();
        let mut service = InteractionCommandService::new(&mut queue);

        assert_eq!(service.execute(&command("ping"), 42), Ok(()));
        assert_eq!(service.execute(&command("other"), 43), Ok(()));

        assert_eq!(queue.sent, [("7".to_string(), "pong", 42)]);
    }

    #[test]
    fn execute_002() {
        let mut queue = FakeQueue {
            full: true,
            ..FakeQueue::default()
        };
        let mut service = InteractionCommandService::new(&mut queue);

        assert_eq!(service.execute(&command("ping"), 0), Err(()));
    }
}
