use std::collections::HashSet;
use std::sync::atomic::Ordering;

use crate::context::Context;
use crate::conversation::{Role, Utterance};
use crate::error::{Error, Result};
use crate::provider::{ChatMessage, Completion, CompletionRequest};
use crate::tool::{ToolCall, ToolCtx};

pub(crate) async fn complete(ctx: &Context) -> Result<Completion> {
    for _ in 0..ctx.max_iterations {
        if ctx.cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }

        let conversation = ctx.store.get(&ctx.conversation_id).await?;
        let pending = pending_tool_calls(&conversation.utterances);
        if !pending.is_empty() {
            execute_tools(ctx, pending).await?;
            continue;
        }

        let completion = ctx
            .provider
            .complete(CompletionRequest {
                system: ctx.system.clone(),
                messages: to_messages(&conversation.utterances),
                tools: ctx.tools.definitions(),
            })
            .await?;

        if completion.tool_calls.is_empty() {
            ctx.store
                .append(
                    &ctx.conversation_id,
                    Utterance::agent(completion.text.clone()),
                )
                .await?;
            return Ok(completion);
        }

        let calls = completion.tool_calls.clone();
        ctx.store
            .append(
                &ctx.conversation_id,
                Utterance::agent_tool_calls(completion.text.clone(), calls.clone()),
            )
            .await?;
        execute_tools(ctx, calls).await?;
    }
    Err(Error::MaxIterations)
}

/// Tool calls da última fala do agente que ainda não têm resultado.
pub(crate) fn pending_tool_calls(utterances: &[Utterance]) -> Vec<ToolCall> {
    let Some(index) = utterances
        .iter()
        .rposition(|utterance| utterance.role == Role::Agent && !utterance.tool_calls.is_empty())
    else {
        return Vec::new();
    };
    if utterances[index + 1..]
        .iter()
        .any(|utterance| utterance.role == Role::Agent)
    {
        return Vec::new();
    }
    let answered: HashSet<&str> = utterances[index + 1..]
        .iter()
        .filter_map(|utterance| utterance.tool_call_id.as_deref())
        .collect();
    utterances[index]
        .tool_calls
        .iter()
        .filter(|call| !answered.contains(call.id.as_str()))
        .cloned()
        .collect()
}

fn to_messages(utterances: &[Utterance]) -> Vec<ChatMessage> {
    utterances
        .iter()
        .map(|utterance| ChatMessage {
            role: utterance.role,
            text: utterance.text.clone(),
            tool_calls: utterance.tool_calls.clone(),
            tool_call_id: utterance.tool_call_id.clone(),
            tool_name: utterance.tool_name.clone(),
        })
        .collect()
}

async fn execute_tools(ctx: &Context, calls: Vec<ToolCall>) -> Result<()> {
    for call in calls {
        if ctx.cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let tool_ctx = ToolCtx::new(ctx.conversation_id.clone(), ctx.cancel.clone());
        let text = match ctx
            .tools
            .invoke(&call.name, tool_ctx, call.arguments.clone())
            .await
        {
            Ok(text) => text,
            Err(error) => format!("error: {error}"),
        };
        ctx.store
            .append(
                &ctx.conversation_id,
                Utterance::tool_result(call.id, call.name, text),
            )
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pending_is_empty_once_every_call_has_a_result() {
        let utterances = vec![
            Utterance::user("oi"),
            Utterance::agent_tool_calls(
                "",
                vec![ToolCall {
                    id: "1".into(),
                    name: "echo".into(),
                    arguments: json!({}),
                }],
            ),
            Utterance::tool_result("1", "echo", "ok"),
        ];
        assert!(pending_tool_calls(&utterances).is_empty());
    }

    #[test]
    fn pending_keeps_the_call_that_has_no_result() {
        let utterances = vec![
            Utterance::agent_tool_calls(
                "",
                vec![
                    ToolCall {
                        id: "1".into(),
                        name: "echo".into(),
                        arguments: json!({}),
                    },
                    ToolCall {
                        id: "2".into(),
                        name: "other".into(),
                        arguments: json!({}),
                    },
                ],
            ),
            Utterance::tool_result("1", "echo", "ok"),
        ];
        let pending = pending_tool_calls(&utterances);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, "2");
    }
}
