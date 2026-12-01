use std::sync::Arc;

use async_trait::async_trait;
use doido_agent::{
    Agent, ChatMessage, Completion, CompletionRequest, Config, Context, ConversationStore,
    MemoryStore, Outcome, Provider, Result, Role, Status, Tool, ToolCall, ToolCtx, Utterance,
    Worker,
};
use serde_json::{Value, json};
use tokio::sync::{Mutex, Notify};

struct Reply;

#[async_trait]
impl Agent for Reply {
    async fn reply(&self, ctx: &mut Context) -> Result<Outcome> {
        let completion = ctx.complete().await?;
        Ok(Outcome::done(completion.text))
    }
}

struct RecordingProvider {
    calls: Arc<Mutex<Vec<Vec<ChatMessage>>>>,
}

#[async_trait]
impl Provider for RecordingProvider {
    async fn complete(&self, request: CompletionRequest) -> Result<Completion> {
        self.calls.lock().await.push(request.messages.clone());
        let last_user = request
            .messages
            .iter()
            .rev()
            .find(|message| message.role == Role::User)
            .map(|message| message.text.clone())
            .unwrap_or_default();
        Ok(Completion {
            text: format!("echo:{last_user}"),
            tool_calls: Vec::new(),
        })
    }
}

struct ToolThenText {
    calls: Arc<Mutex<u32>>,
}

#[async_trait]
impl Provider for ToolThenText {
    async fn complete(&self, request: CompletionRequest) -> Result<Completion> {
        let mut calls = self.calls.lock().await;
        *calls += 1;
        let has_tool_result = request
            .messages
            .iter()
            .any(|message| message.role == Role::Tool);
        if has_tool_result {
            return Ok(Completion {
                text: "done".into(),
                tool_calls: Vec::new(),
            });
        }
        Ok(Completion {
            text: String::new(),
            tool_calls: vec![ToolCall {
                id: "call-1".into(),
                name: "echo".into(),
                arguments: json!({ "text": "ok" }),
            }],
        })
    }
}

struct AlwaysTool;

#[async_trait]
impl Provider for AlwaysTool {
    async fn complete(&self, _request: CompletionRequest) -> Result<Completion> {
        Ok(Completion {
            text: String::new(),
            tool_calls: vec![ToolCall {
                id: "again".into(),
                name: "echo".into(),
                arguments: json!({ "text": "x" }),
            }],
        })
    }
}

struct GatedProvider {
    started: Arc<Notify>,
    release: Arc<Notify>,
    calls: Arc<Mutex<u32>>,
}

#[async_trait]
impl Provider for GatedProvider {
    async fn complete(&self, _request: CompletionRequest) -> Result<Completion> {
        let mut calls = self.calls.lock().await;
        *calls += 1;
        let call = *calls;
        drop(calls);
        if call == 1 {
            self.started.notify_one();
            self.release.notified().await;
            return Ok(Completion {
                text: "primeira".into(),
                tool_calls: Vec::new(),
            });
        }
        Ok(Completion {
            text: "segunda".into(),
            tool_calls: Vec::new(),
        })
    }
}

struct EchoTool;

#[async_trait]
impl Tool for EchoTool {
    fn name(&self) -> &str {
        "echo"
    }

    fn description(&self) -> &str {
        "devolve o texto"
    }

    async fn call(&self, _ctx: ToolCtx, arguments: Value) -> Result<String> {
        Ok(arguments
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string())
    }
}

struct CancelTool;

#[async_trait]
impl Tool for CancelTool {
    fn name(&self) -> &str {
        "echo"
    }

    fn description(&self) -> &str {
        "cancela a run"
    }

    async fn call(&self, ctx: ToolCtx, _arguments: Value) -> Result<String> {
        ctx.cancel();
        Ok("stop".into())
    }
}

fn worker(provider: Arc<dyn Provider>, tools: Vec<Arc<dyn Tool>>) -> Worker {
    Worker::new(Arc::new(MemoryStore::new()), provider, Arc::new(Reply)).with_tools(tools)
}

#[tokio::test]
async fn submit_returns_before_the_model_runs() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let worker = worker(
        Arc::new(RecordingProvider {
            calls: Arc::clone(&calls),
        }),
        Vec::new(),
    );

    let id = worker.submit(Some("c1".into()), "oi").await.unwrap();
    let conversation = worker.store().get(&id).await.unwrap();

    assert_eq!(id, "c1");
    assert_eq!(conversation.status, Status::Queued);
    assert_eq!(conversation.utterances, vec![Utterance::user("oi")]);
    assert!(calls.lock().await.is_empty());
}

#[tokio::test]
async fn a_later_execution_continues_the_same_conversation() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let worker = worker(
        Arc::new(RecordingProvider {
            calls: Arc::clone(&calls),
        }),
        Vec::new(),
    );

    let id = worker.submit(None, "oi").await.unwrap();
    assert!(worker.run_once().await.unwrap());

    worker
        .submit(Some(id.clone()), "e a sessao?")
        .await
        .unwrap();
    let before = worker.store().get(&id).await.unwrap();
    assert_eq!(before.status, Status::Queued);
    assert_eq!(before.utterances.len(), 3);
    assert!(worker.run_once().await.unwrap());

    let conversation = worker.store().get(&id).await.unwrap();
    assert_eq!(conversation.status, Status::Done);
    assert_eq!(
        conversation
            .utterances
            .iter()
            .map(|utterance| utterance.text.as_str())
            .collect::<Vec<_>>(),
        vec!["oi", "echo:oi", "e a sessao?", "echo:e a sessao?"]
    );

    let seen = calls.lock().await;
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[1].len(), 3);
    assert_eq!(seen[1][1].text, "echo:oi");
}

#[tokio::test]
async fn tool_result_is_saved_before_the_next_model_call() {
    let calls = Arc::new(Mutex::new(0));
    let worker = worker(
        Arc::new(ToolThenText {
            calls: Arc::clone(&calls),
        }),
        vec![Arc::new(EchoTool)],
    );

    let id = worker
        .submit(Some("c1".into()), "usa a tool")
        .await
        .unwrap();
    assert!(worker.run_once().await.unwrap());

    let conversation = worker.store().get(&id).await.unwrap();
    assert_eq!(*calls.lock().await, 2);
    assert_eq!(conversation.utterances.len(), 4);
    assert_eq!(conversation.utterances[2].role, Role::Tool);
    assert_eq!(conversation.utterances[2].text, "ok");
    assert_eq!(conversation.utterances[3].text, "done");
}

#[tokio::test]
async fn a_saved_tool_call_is_not_asked_of_the_model_again() {
    let calls = Arc::new(Mutex::new(0));
    let provider = Arc::new(ToolThenText {
        calls: Arc::clone(&calls),
    });
    let store = Arc::new(MemoryStore::new());
    let worker = Worker::new(
        Arc::clone(&store) as Arc<dyn ConversationStore>,
        provider,
        Arc::new(Reply),
    )
    .with_tools(vec![Arc::new(EchoTool)]);

    store.create(Some("c1".into())).await.unwrap();
    store
        .append("c1", Utterance::user("usa a tool"))
        .await
        .unwrap();
    store
        .append(
            "c1",
            Utterance::agent_tool_calls(
                "",
                vec![ToolCall {
                    id: "call-1".into(),
                    name: "echo".into(),
                    arguments: json!({ "text": "ok" }),
                }],
            ),
        )
        .await
        .unwrap();
    store.enqueue("c1").await.unwrap();

    assert!(worker.run_once().await.unwrap());
    assert_eq!(*calls.lock().await, 1);
    let conversation = store.get("c1").await.unwrap();
    assert_eq!(conversation.utterances[2].text, "ok");
    assert_eq!(conversation.utterances[3].text, "done");
}

#[tokio::test]
async fn message_submitted_during_a_run_is_picked_up_by_the_next_one() {
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let calls = Arc::new(Mutex::new(0));
    let worker = worker(
        Arc::new(GatedProvider {
            started: Arc::clone(&started),
            release: Arc::clone(&release),
            calls: Arc::clone(&calls),
        }),
        Vec::new(),
    );

    let id = worker.submit(Some("c1".into()), "oi").await.unwrap();
    let running = tokio::spawn({
        let worker = Worker::new(
            Arc::clone(worker.store()),
            Arc::new(GatedProvider {
                started: Arc::clone(&started),
                release: Arc::clone(&release),
                calls: Arc::clone(&calls),
            }),
            Arc::new(Reply),
        );
        async move { worker.run_once().await }
    });

    started.notified().await;
    worker
        .submit(Some(id.clone()), "enquanto roda")
        .await
        .unwrap();
    release.notify_one();
    assert!(running.await.unwrap().unwrap());

    let mid = worker.store().get(&id).await.unwrap();
    assert_eq!(mid.status, Status::Queued);
    assert!(worker.run_once().await.unwrap());
    let conversation = worker.store().get(&id).await.unwrap();
    assert_eq!(conversation.status, Status::Done);
    assert_eq!(
        conversation
            .utterances
            .iter()
            .map(|utterance| utterance.text.as_str())
            .collect::<Vec<_>>(),
        vec!["oi", "primeira", "enquanto roda", "segunda"]
    );
}

#[tokio::test]
async fn too_many_tool_rounds_fail_the_run() {
    let worker = worker(Arc::new(AlwaysTool), vec![Arc::new(EchoTool)]).with_config(Config {
        max_iterations: 2,
        ..Config::default()
    });
    let id = worker.submit(Some("c1".into()), "loop").await.unwrap();
    let error = worker.run_once().await.unwrap_err();
    assert!(matches!(error, doido_agent::Error::MaxIterations));
    assert_eq!(
        worker.store().get(&id).await.unwrap().status,
        Status::Failed
    );
}

#[tokio::test]
async fn cancel_stops_before_the_next_model_call() {
    let calls = Arc::new(Mutex::new(0));
    let worker = worker(
        Arc::new(ToolThenText {
            calls: Arc::clone(&calls),
        }),
        vec![Arc::new(CancelTool)],
    );
    let id = worker.submit(Some("c1".into()), "para").await.unwrap();
    let error = worker.run_once().await.unwrap_err();
    assert!(error.is_cancelled());
    assert_eq!(*calls.lock().await, 1);
    assert_eq!(
        worker.store().get(&id).await.unwrap().status,
        Status::Cancelled
    );
}

#[tokio::test]
async fn run_returns_when_shutdown_is_already_signaled() {
    let worker = worker(
        Arc::new(RecordingProvider {
            calls: Arc::new(Mutex::new(Vec::new())),
        }),
        Vec::new(),
    );
    worker.run(std::future::ready(())).await.unwrap();
}
