use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{Error, Result};

/// Pedido de tool emitido pelo modelo.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    /// Id que liga o resultado a este pedido.
    pub id: String,
    /// Nome cadastrado no registry.
    pub name: String,
    /// Argumentos JSON.
    pub arguments: Value,
}

/// O que o provider recebe sobre cada tool.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolDefinition {
    /// Nome.
    pub name: String,
    /// Descrição curta para o modelo.
    pub description: String,
    /// JSON Schema dos argumentos.
    pub parameters: Value,
}

/// Dados que uma tool pode ler durante a run.
///
/// Não inclui `complete`: quem chama o modelo é a run, não a tool.
#[derive(Clone, Debug)]
pub struct ToolCtx {
    /// Conversa desta run.
    pub conversation_id: String,
    cancel: Arc<AtomicBool>,
}

impl ToolCtx {
    pub(crate) fn new(conversation_id: String, cancel: Arc<AtomicBool>) -> Self {
        Self {
            conversation_id,
            cancel,
        }
    }

    /// Pede para o loop parar antes da próxima chamada ao modelo.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Tool escrita pela app. Várias entram no mesmo registry.
#[async_trait]
pub trait Tool: Send + Sync {
    /// Nome estável, único no registry.
    fn name(&self) -> &str;

    /// Texto curto que o modelo vê.
    fn description(&self) -> &str;

    /// JSON Schema. O default aceita qualquer objeto.
    fn parameters(&self) -> Value {
        serde_json::json!({ "type": "object" })
    }

    /// Executa a tool. O loop grava o `String` como fala [`crate::Role::Tool`].
    async fn call(&self, ctx: ToolCtx, arguments: Value) -> Result<String>;
}

/// Conjunto de tools de uma run.
#[derive(Default)]
pub struct ToolRegistry {
    tools: Vec<Arc<dyn Tool>>,
}

impl ToolRegistry {
    /// Registry vazio.
    pub fn new() -> Self {
        Self { tools: Vec::new() }
    }

    /// Acrescenta uma tool. Se o nome repetir, a primeira registrada vence.
    pub fn push(&mut self, tool: Arc<dyn Tool>) {
        self.tools.push(tool);
    }

    pub(crate) fn definitions(&self) -> Vec<ToolDefinition> {
        self.tools
            .iter()
            .map(|tool| ToolDefinition {
                name: tool.name().to_string(),
                description: tool.description().to_string(),
                parameters: tool.parameters(),
            })
            .collect()
    }

    pub(crate) async fn invoke(
        &self,
        name: &str,
        ctx: ToolCtx,
        arguments: Value,
    ) -> Result<String> {
        let tool = self
            .tools
            .iter()
            .find(|tool| tool.name() == name)
            .ok_or_else(|| Error::UnknownTool(name.to_string()))?;
        tool.call(ctx, arguments).await
    }
}
