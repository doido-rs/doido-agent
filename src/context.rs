use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use crate::conversation::Conversation;
use crate::error::Result;
use crate::provider::{Completion, Provider};
use crate::store::ConversationStore;
use crate::tool::ToolRegistry;
use crate::turn;

/// Saco de uma run. Some no fim da execução. A conversa fica no store.
pub struct Context {
    pub(crate) conversation_id: String,
    pub(crate) store: Arc<dyn ConversationStore>,
    pub(crate) provider: Arc<dyn Provider>,
    pub(crate) tools: Arc<ToolRegistry>,
    pub(crate) system: String,
    pub(crate) max_iterations: usize,
    pub(crate) cancel: Arc<AtomicBool>,
}

impl Context {
    /// Id da conversa. A próxima execução usa o mesmo valor.
    pub fn conversation_id(&self) -> &str {
        &self.conversation_id
    }

    /// Lê as falas já gravadas, inclusive as de execuções anteriores.
    pub async fn conversation(&self) -> Result<Conversation> {
        self.store.get(&self.conversation_id).await
    }

    /// Troca o prompt de sistema desta run. Não é gravado na conversa.
    pub fn set_system(&mut self, system: impl Into<String>) {
        self.system = system.into();
    }

    /// Chama o modelo em loop até a resposta não pedir tool.
    ///
    /// Cada fala é gravada antes do passo seguinte. Se o processo cair no meio
    /// de uma tool, a próxima run executa o que faltou sem pedir de novo a
    /// resposta que já está na conversa.
    pub async fn complete(&self) -> Result<Completion> {
        turn::complete(self).await
    }
}
