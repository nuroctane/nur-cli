use agent_client_protocol::v1::{schema, ConnectionTo};
use agent_client_protocol::Client;
use tokio_util::sync::CancellationToken;

const PAGE_SIZE: usize = 24;

pub async fn choose(
    connection: &ConnectionTo<Client>,
    session_id: &schema::SessionId,
    cancel: &CancellationToken,
    field: &str,
    title: &str,
    options: Vec<schema::EnumOption>,
) -> agent_client_protocol::Result<Option<String>> {
    if options.is_empty() {
        return Err(super::invalid("no choices available"));
    }
    let mut next = "_nur_next_page".to_string();
    let mut previous = "_nur_previous_page".to_string();
    while options.iter().any(|option| option.value == next) {
        next.push('_');
    }
    while options.iter().any(|option| option.value == previous) || previous == next {
        previous.push('_');
    }
    let mut page = 0;
    loop {
        let start = page * PAGE_SIZE;
        let end = (start + PAGE_SIZE).min(options.len());
        let mut choices = options[start..end].to_vec();
        if page > 0 {
            choices.push(schema::EnumOption::new(&previous, "Previous page"));
        }
        if end < options.len() {
            choices.push(schema::EnumOption::new(&next, "More choices"));
        }
        let form = schema::ElicitationSchema::new().property(
            field,
            schema::StringPropertySchema::new()
                .title(title.to_string())
                .one_of(choices),
            true,
        );
        let scope = schema::ElicitationSessionScope::new(session_id.clone());
        let request = schema::CreateElicitationRequest::new(
            schema::ElicitationFormMode::new(scope, form),
            format!(
                "Choose {title} · page {} of {}",
                page + 1,
                options.len().div_ceil(PAGE_SIZE)
            ),
        );
        let answer = tokio::select! {
            _ = cancel.cancelled() => return Ok(None),
            response = connection.send_request(request).block_task() => response?,
        };
        let value = match answer.action {
            schema::ElicitationAction::Accept(answer) => {
                match answer.content.unwrap_or_default().get(field) {
                    Some(schema::ElicitationContentValue::String(value)) => value.clone(),
                    _ => return Err(super::invalid("invalid selection")),
                }
            }
            _ => return Ok(None),
        };
        if value == next && end < options.len() {
            page += 1;
        } else if value == previous && page > 0 {
            page -= 1;
        } else if options[start..end]
            .iter()
            .any(|option| option.value == value)
        {
            return Ok(Some(value));
        } else {
            return Err(super::invalid("invalid selection"));
        }
    }
}
