use async_trait::async_trait;

use crate::conversation::Role;
use crate::error::Result;
use crate::tool::{ToolCall, ToolDefinition};

/// Uma fala no formato que o provider recebe.
#[derive(Clone, Debug, PartialEq)]
pub struct ChatMessage {
    /// Papel na conversa.
    pub role: Role,
    /// Texto.
    pub text: String,
    /// Tool calls, quando `role` é o agente.
    pub tool_calls: Vec<ToolCall>,
    /// Preenchido quando `role` é tool.
    pub tool_call_id: Option<String>,
    /// Preenchido quando `role` é tool.
    pub tool_name: Option<String>,
}

/// Pedido de uma chamada ao modelo.
#[derive(Clone, Debug)]
pub struct CompletionRequest {
    /// Prompt de sistema desta run. Não é uma fala da conversa.
    pub system: String,
    /// Falas já gravadas, na ordem.
    pub messages: Vec<ChatMessage>,
    /// Tools que o modelo pode pedir.
    pub tools: Vec<ToolDefinition>,
}

/// Resposta inteira de uma chamada ao modelo.
#[derive(Clone, Debug, PartialEq)]
pub struct Completion {
    /// Texto para a conversa. Pode ser vazio se só houver tool calls.
    pub text: String,
    /// Tools que o loop deve executar antes de chamar o modelo de novo.
    pub tool_calls: Vec<ToolCall>,
}

/// Quem fala com o modelo. A run não sabe se por baixo é GGUF, HTTP ou outro fio.
#[async_trait]
pub trait Provider: Send + Sync {
    /// Uma geração. O loop chama de novo depois de cada rodada de tools.
    async fn complete(&self, request: CompletionRequest) -> Result<Completion>;
}
