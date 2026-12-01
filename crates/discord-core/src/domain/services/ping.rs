use crate::domain::models::interaction::Interaction;
use crate::domain::models::interaction::InteractionReply;

/// `/ping` に `pong` と返す。
pub struct PingDomainService;

impl PingDomainService {
    /// `/ping` でなければ `None`。
    pub fn execute<'a>(&self, interaction: &'a Interaction<'a>) -> Option<InteractionReply<'a>> {
        (interaction.command_name() == Some("ping")).then_some(InteractionReply {
            interaction,
            content: "pong",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(kind: u8, name: &str) -> Interaction<'_> {
        Interaction {
            id: "1".into(),
            token: "token".into(),
            kind,
            name: Some(name.into()),
        }
    }

    #[test]
    fn execute_001() {
        let interaction = command(Interaction::APPLICATION_COMMAND, "ping");
        let reply = PingDomainService.execute(&interaction).unwrap();
        assert_eq!(reply.content, "pong");
    }

    #[test]
    fn execute_002() {
        for interaction in [
            command(Interaction::APPLICATION_COMMAND, "other"),
            command(3, "ping"),
        ] {
            assert!(PingDomainService.execute(&interaction).is_none());
        }
    }
}
