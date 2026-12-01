//! Runtime de agentes para apps Doido.
//!
//! O processo HTTP chama [`Worker::submit`]: grava a fala na conversa e volta.
//! Outro processo, com o mesmo store, chama [`Worker::run_once`] ou [`Worker::run`]
//! e continua essa conversa pelo id.

mod context;
mod conversation;
mod engine;
mod error;
#[cfg(feature = "gguf")]
mod gguf;
mod provider;
mod store;
mod tool;
mod turn;

pub use context::Context;
pub use conversation::{Conversation, Role, Status, Utterance};
pub use engine::{Agent, Config, Outcome, Worker};
pub use error::{Error, Result};
#[cfg(feature = "gguf")]
pub use gguf::GgufProvider;
pub use provider::{ChatMessage, Completion, CompletionRequest, Provider};
pub use store::{ConversationStore, MemoryStore};
pub use tool::{Tool, ToolCall, ToolCtx, ToolDefinition, ToolRegistry};

pub use async_trait::async_trait;
