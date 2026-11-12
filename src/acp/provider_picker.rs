use agent_client_protocol::v1::{schema, ConnectionTo};
use agent_client_protocol::Client;
use tokio_util::sync::CancellationToken;

pub async fn choose(
    connection: &ConnectionTo<Client>,
    session_id: &schema::SessionId,
    cancel: &CancellationToken,
) -> agent_client_protocol::Result<Option<String>> {
    let choices = crate::providers::PROVIDERS
        .iter()
        .map(|provider| {
            schema::EnumOption::new(provider.id, provider.name)
                .description(provider.note.to_string())
        })
        .collect();
    super::choice_picker::choose(
        connection,
        session_id,
        cancel,
        "provider",
        "a provider",
        choices,
    )
    .await
}
