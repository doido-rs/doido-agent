//! Provider que roda um GGUF no processo, em CPU.
//!
//! O arquivo é lido na construção. `complete` só gera tokens.

use std::num::NonZeroU32;
use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use llama_cpp_2::context::params::LlamaContextParams;
use llama_cpp_2::llama_backend::LlamaBackend;
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::model::LlamaModel;
use llama_cpp_2::model::params::LlamaModelParams;
use llama_cpp_2::sampling::LlamaSampler;

use crate::conversation::Role;
use crate::error::{Error, Result};
use crate::provider::{Completion, CompletionRequest, Provider};

const N_CTX: u32 = 512;
const MAX_NEW_TOKENS: i32 = 64;

/// Modelo GGUF carregado uma vez e reutilizado pelas runs.
pub struct GgufProvider {
    inner: Arc<Inner>,
}

struct Inner {
    backend: LlamaBackend,
    model: LlamaModel,
    gate: Mutex<()>,
}

impl GgufProvider {
    /// Carrega o arquivo. `n_gpu_layers` fica em zero: a geração é em CPU.
    ///
    /// O backend do llama.cpp só inicializa uma vez por processo.
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if !path.is_file() {
            return Err(Error::other(GgufError(format!(
                "modelo não encontrado em {}",
                path.display()
            ))));
        }
        let backend = LlamaBackend::init().map_err(map_err)?;
        let params = LlamaModelParams::default().with_n_gpu_layers(0);
        let model = LlamaModel::load_from_file(&backend, path, &params).map_err(map_err)?;
        Ok(Self {
            inner: Arc::new(Inner {
                backend,
                model,
                gate: Mutex::new(()),
            }),
        })
    }
}

#[async_trait]
impl Provider for GgufProvider {
    async fn complete(&self, request: CompletionRequest) -> Result<Completion> {
        let inner = Arc::clone(&self.inner);
        tokio::task::spawn_blocking(move || generate(&inner, &request))
            .await
            .map_err(Error::other)?
    }
}

fn generate(inner: &Inner, request: &CompletionRequest) -> Result<Completion> {
    let _guard = inner.gate.lock().unwrap_or_else(|err| err.into_inner());
    let prompt = prompt_of(request);
    let vocab = inner.model.vocab();
    let mut tokens = vocab.tokenize(prompt.as_bytes(), false, true);
    let budget = (N_CTX as usize)
        .saturating_sub(MAX_NEW_TOKENS as usize)
        .saturating_sub(1)
        .max(1);
    if tokens.len() > budget {
        tokens = tokens.split_off(tokens.len() - budget);
    }
    if tokens.is_empty() {
        return Err(Error::other(GgufError("prompt vazio".into())));
    }

    let threads = std::thread::available_parallelism()
        .map(|n| i32::try_from(n.get()).unwrap_or(4))
        .unwrap_or(4);
    let params = LlamaContextParams::default()
        .with_n_ctx(NonZeroU32::new(N_CTX))
        .with_n_batch(N_CTX)
        .with_n_threads(threads)
        .with_n_threads_batch(threads);
    let mut ctx = inner
        .model
        .new_context(&inner.backend, params)
        .map_err(map_err)?;

    let mut batch = LlamaBatch::new(N_CTX as usize, 1);
    batch.add_sequence(&tokens, 0, false).map_err(map_err)?;
    ctx.decode(&mut batch).map_err(map_err)?;

    let mut sampler = LlamaSampler::greedy();
    let mut bytes = Vec::new();
    let mut n_cur = i32::try_from(tokens.len()).unwrap_or(i32::MAX);
    for _ in 0..MAX_NEW_TOKENS {
        if n_cur >= i32::try_from(N_CTX).unwrap_or(i32::MAX) {
            break;
        }
        let token = sampler.sample(&ctx, -1);
        if vocab.is_eog(token) {
            break;
        }
        let piece = vocab.token_to_piece(token, true, None);
        let piece_text = String::from_utf8_lossy(&piece);
        if piece_text.contains("<|im_end|>") || piece_text.contains("<|im_start|>") {
            break;
        }
        bytes.extend_from_slice(&piece);
        batch.clear();
        batch.add(token, n_cur, &[0], true).map_err(map_err)?;
        ctx.decode(&mut batch).map_err(map_err)?;
        n_cur += 1;
    }

    Ok(Completion {
        text: String::from_utf8_lossy(&bytes).trim().to_string(),
        tool_calls: Vec::new(),
    })
}

fn prompt_of(request: &CompletionRequest) -> String {
    let mut prompt = String::new();
    if !request.system.is_empty() {
        prompt.push_str("<|im_start|>system\n");
        prompt.push_str(request.system.trim());
        prompt.push_str("<|im_end|>\n");
    }
    for message in &request.messages {
        let role = match message.role {
            Role::User | Role::Tool => "user",
            Role::Agent => "assistant",
        };
        prompt.push_str("<|im_start|>");
        prompt.push_str(role);
        prompt.push('\n');
        if message.role == Role::Tool {
            if let Some(name) = &message.tool_name {
                prompt.push_str(name);
                prompt.push_str(": ");
            }
        }
        prompt.push_str(&message.text);
        prompt.push_str("<|im_end|>\n");
    }
    prompt.push_str("<|im_start|>assistant\n");
    prompt
}

fn map_err(error: impl ToString) -> Error {
    Error::other(GgufError(error.to_string()))
}

#[derive(Debug)]
struct GgufError(String);

impl std::fmt::Display for GgufError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for GgufError {}
