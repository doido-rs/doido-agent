use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::task::{Context as TaskContext, Poll, Waker};
use std::time::Duration;

use async_trait::async_trait;

use crate::context::Context;
use crate::conversation::{Status, Utterance};
use crate::error::Result;
use crate::provider::Provider;
use crate::store::ConversationStore;
use crate::tool::{Tool, ToolRegistry};

/// O que a run devolve para quem a disparou. As falas já estão na conversa.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    /// Texto final do agente.
    pub text: String,
}

impl Outcome {
    /// Run que terminou com este texto.
    pub fn done(text: impl Into<String>) -> Self {
        Self { text: text.into() }
    }
}

/// Uma run. O worker chama `reply` com a conversa já reservada.
#[async_trait]
pub trait Agent: Send + Sync {
    /// Executa a run. [`Context::complete`] fala com o modelo.
    async fn reply(&self, ctx: &mut Context) -> Result<Outcome>;
}

/// Limites do worker.
#[derive(Clone, Debug)]
pub struct Config {
    /// Chamadas ao modelo por run, no máximo.
    pub max_iterations: usize,
    /// Depois disso um lease `Running` volta para a fila.
    pub lease: Duration,
    /// Espera quando a fila está vazia.
    pub poll: Duration,
    /// Prompt de sistema inicial. A run pode trocar com [`Context::set_system`].
    pub system: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            max_iterations: 10,
            lease: Duration::from_secs(30),
            poll: Duration::from_millis(200),
            system: String::new(),
        }
    }
}

/// Reserva conversas e executa uma run por vez.
///
/// `submit` é o lado HTTP: grava a fala e volta. `run_once` é o lado do
/// worker: reserva, chama o agente, solta. Os dois compartilham o store.
#[derive(Clone)]
pub struct Worker {
    store: Arc<dyn ConversationStore>,
    provider: Arc<dyn Provider>,
    agent: Arc<dyn Agent>,
    tools: Arc<ToolRegistry>,
    config: Config,
}

impl Worker {
    /// Worker com a config default e sem tools.
    pub fn new(
        store: Arc<dyn ConversationStore>,
        provider: Arc<dyn Provider>,
        agent: Arc<dyn Agent>,
    ) -> Self {
        Self {
            store,
            provider,
            agent,
            tools: Arc::new(ToolRegistry::new()),
            config: Config::default(),
        }
    }

    /// Troca os limites.
    pub fn with_config(mut self, config: Config) -> Self {
        self.config = config;
        self
    }

    /// Tools que o modelo pode pedir nesta run.
    pub fn with_tools(mut self, tools: Vec<Arc<dyn Tool>>) -> Self {
        let mut registry = ToolRegistry::new();
        for tool in tools {
            registry.push(tool);
        }
        self.tools = Arc::new(registry);
        self
    }

    /// Store compartilhado. O HTTP lê o status por aqui depois do `submit`.
    pub fn store(&self) -> &Arc<dyn ConversationStore> {
        &self.store
    }

    /// Grava a fala do usuário e deixa a conversa na fila.
    ///
    /// Não chama o modelo. `conversation_id` `None` cria um id novo. Um id já
    /// existente continua a mesma conversa.
    pub async fn submit(
        &self,
        conversation_id: Option<String>,
        text: impl Into<String>,
    ) -> Result<String> {
        let id = self.store.create(conversation_id).await?;
        self.store.post(&id, Utterance::user(text)).await?;
        Ok(id)
    }

    /// Reserva uma conversa e roda o agente. `false` se a fila está vazia.
    pub async fn run_once(&self) -> Result<bool> {
        let Some(id) = self.store.lease_next(self.config.lease).await? else {
            return Ok(false);
        };
        let mut ctx = Context {
            conversation_id: id.clone(),
            store: Arc::clone(&self.store),
            provider: Arc::clone(&self.provider),
            tools: Arc::clone(&self.tools),
            system: self.config.system.clone(),
            max_iterations: self.config.max_iterations,
            cancel: Arc::new(AtomicBool::new(false)),
        };
        let finished = self.agent.reply(&mut ctx).await;
        match finished {
            Ok(_) => {
                self.store.complete_lease(&id, Status::Done).await?;
                Ok(true)
            }
            Err(error) => {
                let status = if error.is_cancelled() {
                    Status::Cancelled
                } else {
                    Status::Failed
                };
                self.store.complete_lease(&id, status).await?;
                Err(error)
            }
        }
    }

    /// Processa a fila até `shutdown`. A run já iniciada termina antes de sair.
    pub async fn run(&self, shutdown: impl Future<Output = ()>) -> Result<()> {
        let mut shutdown = std::pin::pin!(shutdown);
        loop {
            let ran = self.run_once().await?;
            if future_ready(shutdown.as_mut()) {
                return Ok(());
            }
            if !ran {
                tokio::select! {
                    _ = &mut shutdown => return Ok(()),
                    _ = tokio::time::sleep(self.config.poll) => {}
                }
            }
        }
    }
}

fn future_ready(mut future: Pin<&mut impl Future<Output = ()>>) -> bool {
    let mut task = TaskContext::from_waker(Waker::noop());
    matches!(future.as_mut().poll(&mut task), Poll::Ready(()))
}
