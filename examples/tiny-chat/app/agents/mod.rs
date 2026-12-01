mod chat_agent;

use std::sync::OnceLock;

use doido_agent::{Result, Worker};

pub use chat_agent::ChatAgent;

static WORKER: OnceLock<Worker> = OnceLock::new();

pub fn install(worker: Worker) {
    if WORKER.set(worker).is_err() {
        panic!("worker instalado uma vez");
    }
}

pub fn worker() -> &'static Worker {
    WORKER.get().expect("worker não instalado")
}

pub async fn submit(texto: String) -> Result<String> {
    worker().submit(None, texto).await
}
