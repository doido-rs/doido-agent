use serde::{Deserialize, Serialize};

use crate::tool::ToolCall;

/// Quem falou na conversa.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Mensagem de quem chamou a API.
    User,
    /// Resposta do agente, com ou sem tool call.
    Agent,
    /// Resultado de uma tool.
    Tool,
}

/// Estado de trabalho de uma conversa.
///
/// `Queued` significa que existe fala nova esperando uma run. `Done` significa
/// que a última run terminou. A próxima mensagem volta para `Queued` sem apagar
/// as falas.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Há trabalho esperando o worker.
    Queued,
    /// Uma run está com o lease.
    Running,
    /// A última run terminou.
    Done,
    /// A última run falhou. As falas gravadas ficam.
    Failed,
    /// A run foi cancelada. As falas gravadas ficam.
    Cancelled,
}

/// Uma fala da conversa. A ordem do vetor é a ordem em que aconteceu.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Utterance {
    /// Quem falou.
    pub role: Role,
    /// Texto da fala. Vazio quando o agente só pediu tools.
    pub text: String,
    /// Pedidos de tool emitidos pelo agente nesta fala.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    /// Id do tool call que esta fala responde. Só em [`Role::Tool`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// Nome da tool. Só em [`Role::Tool`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
}

impl Utterance {
    /// Fala de quem usa a API.
    pub fn user(text: impl Into<String>) -> Self {
        Self::new(Role::User, text, Vec::new(), None, None)
    }

    /// Fala final do agente, sem tool call.
    pub fn agent(text: impl Into<String>) -> Self {
        Self::new(Role::Agent, text, Vec::new(), None, None)
    }

    /// Fala do agente que pede tools. `text` pode vir junto.
    pub fn agent_tool_calls(text: impl Into<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self::new(Role::Agent, text, tool_calls, None, None)
    }

    /// Resultado de uma tool, ligado ao id do call.
    pub fn tool_result(
        tool_call_id: impl Into<String>,
        tool_name: impl Into<String>,
        text: impl Into<String>,
    ) -> Self {
        Self::new(
            Role::Tool,
            text,
            Vec::new(),
            Some(tool_call_id.into()),
            Some(tool_name.into()),
        )
    }

    fn new(
        role: Role,
        text: impl Into<String>,
        tool_calls: Vec<ToolCall>,
        tool_call_id: Option<String>,
        tool_name: Option<String>,
    ) -> Self {
        Self {
            role,
            text: text.into(),
            tool_calls,
            tool_call_id,
            tool_name,
        }
    }
}

/// A conversa inteira, identificada por [`Conversation::id`].
///
/// Execuções diferentes leem este registro. O processo que rodou antes não
/// precisa estar vivo.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Conversation {
    /// Id estável. O cliente devolve este valor na próxima mensagem.
    pub id: String,
    /// Se há uma run em andamento ou trabalho esperando.
    pub status: Status,
    /// Falas na ordem em que foram gravadas.
    pub utterances: Vec<Utterance>,
}
