/// Falha de uma run, de uma tool ou do store.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Não existe conversa com esse id.
    #[error("conversation {0} not found")]
    NotFound(String),
    /// O loop estourou o número de chamadas ao modelo.
    #[error("max iterations exceeded")]
    MaxIterations,
    /// A run foi cancelada entre uma iteração e outra.
    #[error("run cancelled")]
    Cancelled,
    /// A run pediu uma tool que não está no registry.
    #[error("unknown tool {0}")]
    UnknownTool(String),
    /// Falha vinda do provider, do store ou da tool.
    #[error(transparent)]
    Other(#[from] Box<dyn std::error::Error + Send + Sync>),
}

/// Resultado das operações públicas da crate.
pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    /// A run parou porque alguém cancelou.
    pub fn is_cancelled(&self) -> bool {
        matches!(self, Error::Cancelled)
    }

    /// Embrulha um erro qualquer.
    pub fn other(error: impl std::error::Error + Send + Sync + 'static) -> Self {
        Error::Other(Box::new(error))
    }
}
