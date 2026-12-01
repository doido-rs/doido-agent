use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::conversation::{Conversation, Status, Utterance};
use crate::error::{Error, Result};

/// Onde a conversa mora entre uma execução e outra.
///
/// O processo HTTP e o worker abrem o mesmo store. O que viaja de uma execução
/// para a outra é o id; as falas são lidas daqui.
#[async_trait]
pub trait ConversationStore: Send + Sync {
    /// Cria a conversa, ou devolve o id se ela já existe. Não apaga falas.
    async fn create(&self, id: Option<String>) -> Result<String>;

    /// Acrescenta uma fala no fim. Não muda o status.
    ///
    /// A run usa isto para gravar resposta e tool. Mensagem de usuário que
    /// chega com a run em andamento entra por [`post`](Self::post).
    async fn append(&self, id: &str, utterance: Utterance) -> Result<()>;

    /// Acrescenta uma fala e pede uma run.
    ///
    /// Se já existe lease, a fala fica retida e só entra na conversa quando o
    /// lease acaba, depois do que a run gravou.
    async fn post(&self, id: &str, utterance: Utterance) -> Result<()>;

    /// Lê a conversa como ela está agora.
    async fn get(&self, id: &str) -> Result<Conversation>;

    /// Marca trabalho pendente. Se uma run já está `Running`, fica um
    /// follow-up: ao soltar o lease a conversa volta para a fila.
    async fn enqueue(&self, id: &str) -> Result<()>;

    /// Reserva a próxima conversa da fila. `None` se não há trabalho.
    /// Lease vencido volta para a fila antes da escolha.
    async fn lease_next(&self, ttl: Duration) -> Result<Option<String>>;

    /// Solta o lease. Se chegou mensagem durante a run, o status fica `Queued`
    /// em vez de `status`.
    async fn complete_lease(&self, id: &str, status: Status) -> Result<()>;
}

struct Record {
    status: Status,
    utterances: Vec<Utterance>,
    /// Falas de usuário chegadas enquanto `status` é `Running`.
    buffer: Vec<Utterance>,
    in_queue: bool,
    follow_up: bool,
    lease_until: Option<Instant>,
}

#[derive(Default)]
struct Memory {
    records: HashMap<String, Record>,
    queue: VecDeque<String>,
}

/// Store em memória. Serve o teste e um processo único. Morre com o processo.
#[derive(Clone, Default)]
pub struct MemoryStore {
    inner: Arc<Mutex<Memory>>,
}

impl MemoryStore {
    /// Store vazio.
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(Memory {
                records: HashMap::new(),
                queue: VecDeque::new(),
            })),
        }
    }
}

#[async_trait]
impl ConversationStore for MemoryStore {
    async fn create(&self, id: Option<String>) -> Result<String> {
        let mut memory = self.inner.lock().await;
        if let Some(id) = id {
            if !memory.records.contains_key(&id) {
                memory.records.insert(id.clone(), new_record());
            }
            return Ok(id);
        }
        let id = Uuid::new_v4().to_string();
        memory.records.insert(id.clone(), new_record());
        Ok(id)
    }

    async fn append(&self, id: &str, utterance: Utterance) -> Result<()> {
        let mut memory = self.inner.lock().await;
        let record = record_mut(&mut memory, id)?;
        record.utterances.push(utterance);
        Ok(())
    }

    async fn post(&self, id: &str, utterance: Utterance) -> Result<()> {
        let mut memory = self.inner.lock().await;
        let running = {
            let record = record_mut(&mut memory, id)?;
            if record.status == Status::Running {
                record.buffer.push(utterance);
                record.follow_up = true;
                true
            } else {
                record.utterances.push(utterance);
                false
            }
        };
        if !running {
            push_queue(&mut memory, id);
        }
        Ok(())
    }

    async fn get(&self, id: &str) -> Result<Conversation> {
        let memory = self.inner.lock().await;
        let record = memory
            .records
            .get(id)
            .ok_or_else(|| Error::NotFound(id.to_string()))?;
        Ok(Conversation {
            id: id.to_string(),
            status: record.status,
            utterances: record.utterances.clone(),
        })
    }

    async fn enqueue(&self, id: &str) -> Result<()> {
        let mut memory = self.inner.lock().await;
        let running = record_mut(&mut memory, id)?.status == Status::Running;
        if running {
            record_mut(&mut memory, id)?.follow_up = true;
            return Ok(());
        }
        push_queue(&mut memory, id);
        Ok(())
    }

    async fn lease_next(&self, ttl: Duration) -> Result<Option<String>> {
        let mut memory = self.inner.lock().await;
        let now = Instant::now();
        let expired: Vec<String> = memory
            .records
            .iter()
            .filter(|(_, record)| {
                record.status == Status::Running
                    && record.lease_until.is_some_and(|until| until <= now)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in expired {
            push_queue(&mut memory, &id);
        }

        let Some(id) = memory.queue.pop_front() else {
            return Ok(None);
        };
        let record = record_mut(&mut memory, &id)?;
        record.in_queue = false;
        record.status = Status::Running;
        record.lease_until = Some(now + ttl);
        Ok(Some(id))
    }

    async fn complete_lease(&self, id: &str, status: Status) -> Result<()> {
        let mut memory = self.inner.lock().await;
        let follow_up = {
            let record = record_mut(&mut memory, id)?;
            record.lease_until = None;
            let follow_up = record.follow_up;
            record.follow_up = false;
            if follow_up {
                let buffered = std::mem::take(&mut record.buffer);
                record.utterances.extend(buffered);
            }
            follow_up
        };
        if follow_up {
            push_queue(&mut memory, id);
        } else {
            record_mut(&mut memory, id)?.status = status;
        }
        Ok(())
    }
}

fn new_record() -> Record {
    Record {
        status: Status::Done,
        utterances: Vec::new(),
        buffer: Vec::new(),
        in_queue: false,
        follow_up: false,
        lease_until: None,
    }
}

fn record_mut<'a>(memory: &'a mut Memory, id: &str) -> Result<&'a mut Record> {
    memory
        .records
        .get_mut(id)
        .ok_or_else(|| Error::NotFound(id.to_string()))
}

fn push_queue(memory: &mut Memory, id: &str) {
    let record = match memory.records.get_mut(id) {
        Some(record) => record,
        None => return,
    };
    record.status = Status::Queued;
    record.lease_until = None;
    if !record.in_queue {
        record.in_queue = true;
        memory.queue.push_back(id.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn lease_is_fifo_and_keeps_history() {
        let store = MemoryStore::new();
        let first = store.create(Some("c1".into())).await.unwrap();
        let second = store.create(Some("c2".into())).await.unwrap();
        store.append(&first, Utterance::user("one")).await.unwrap();
        store.append(&second, Utterance::user("two")).await.unwrap();
        store.enqueue(&first).await.unwrap();
        store.enqueue(&second).await.unwrap();

        let leased = store.lease_next(Duration::from_secs(30)).await.unwrap();
        assert_eq!(leased.as_deref(), Some("c1"));
        store
            .append("c1", Utterance::agent("echo:one"))
            .await
            .unwrap();
        store.complete_lease("c1", Status::Done).await.unwrap();

        let again = store.get("c1").await.unwrap();
        assert_eq!(again.status, Status::Done);
        assert_eq!(again.utterances.len(), 2);

        store.append("c1", Utterance::user("again")).await.unwrap();
        store.enqueue("c1").await.unwrap();
        let next = store.lease_next(Duration::from_secs(30)).await.unwrap();
        assert_eq!(next.as_deref(), Some("c2"));
        store.complete_lease("c2", Status::Done).await.unwrap();
        let followed = store.lease_next(Duration::from_secs(30)).await.unwrap();
        assert_eq!(followed.as_deref(), Some("c1"));
        assert_eq!(store.get("c1").await.unwrap().utterances.len(), 3);
    }

    #[tokio::test]
    async fn message_during_run_requeues_when_the_lease_ends() {
        let store = MemoryStore::new();
        store.create(Some("c1".into())).await.unwrap();
        store.append("c1", Utterance::user("oi")).await.unwrap();
        store.enqueue("c1").await.unwrap();
        assert_eq!(
            store
                .lease_next(Duration::from_secs(30))
                .await
                .unwrap()
                .as_deref(),
            Some("c1")
        );

        store
            .post("c1", Utterance::user("enquanto roda"))
            .await
            .unwrap();
        assert_eq!(store.get("c1").await.unwrap().utterances.len(), 1);
        store
            .append("c1", Utterance::agent("primeira"))
            .await
            .unwrap();
        assert!(
            store
                .lease_next(Duration::from_secs(30))
                .await
                .unwrap()
                .is_none()
        );

        store.complete_lease("c1", Status::Done).await.unwrap();
        let conversation = store.get("c1").await.unwrap();
        assert_eq!(conversation.status, Status::Queued);
        assert_eq!(
            conversation
                .utterances
                .iter()
                .map(|utterance| utterance.text.as_str())
                .collect::<Vec<_>>(),
            vec!["oi", "primeira", "enquanto roda"]
        );
    }

    #[tokio::test]
    async fn expired_lease_returns_to_the_queue() {
        let store = MemoryStore::new();
        store.create(Some("c1".into())).await.unwrap();
        store.enqueue("c1").await.unwrap();
        store.lease_next(Duration::from_millis(0)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(1)).await;
        let reclaimed = store.lease_next(Duration::from_secs(30)).await.unwrap();
        assert_eq!(reclaimed.as_deref(), Some("c1"));
    }
}
