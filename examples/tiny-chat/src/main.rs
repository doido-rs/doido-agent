#[path = "../app/agents/mod.rs"]
mod agents;

#[path = "../app/controllers/mod.rs"]
mod controllers;

#[path = "../config/routes.rs"]
mod routes;

use std::path::PathBuf;
use std::time::Duration;

use doido_agent::{Config, GgufProvider, MemoryStore, Worker};

#[tokio::main]
async fn main() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    std::env::set_current_dir(&root).expect("diretório da aplicação");
    std::fs::create_dir_all("db").ok();
    std::fs::create_dir_all("storage").ok();

    let model = root.join("models/Qwen2.5-0.5B-Instruct-Q4_K_M.gguf");
    eprintln!("carregando {}", model.display());
    let provider = GgufProvider::from_file(&model).unwrap_or_else(|error| {
        eprintln!("{error}");
        eprintln!(
            "baixe Qwen2.5-0.5B-Instruct-Q4_K_M.gguf (0,49B parâmetros) para {}",
            model.display()
        );
        std::process::exit(1);
    });
    eprintln!("modelo Qwen2.5-0.5B carregado");

    let store = std::sync::Arc::new(MemoryStore::new());
    let worker = Worker::new(
        store,
        std::sync::Arc::new(provider),
        std::sync::Arc::new(agents::ChatAgent),
    )
    .with_config(Config {
        system: "Responda em português, em uma frase curta.".into(),
        lease: Duration::from_secs(300),
        ..Config::default()
    });
    let background = worker.clone();
    agents::install(worker);
    tokio::spawn(async move {
        if let Err(error) = background.run(std::future::pending::<()>()).await {
            eprintln!("agente: {error}");
        }
    });

    eprintln!("POST http://127.0.0.1:4019/mensagens  {{\"texto\":\"...\"}}");
    doido::run(Some(routes::router())).await;
}
