use doido::controller::axum::body::Body;
use doido::controller::axum::http::{header, StatusCode};
use doido::controller::axum::response::Response;
use doido::controller::controller;
use serde::Deserialize;
use serde_json::json;

use crate::agents;

pub struct MensagensController;

#[derive(Deserialize)]
struct Mensagem {
    texto: String,
}

#[controller]
impl MensagensController {
    /// Grava o texto na conversa e volta. O modelo roda na task do agente.
    pub async fn create(mut ctx: doido::controller::Context) -> doido::controller::Response {
        let mensagem = match ctx.body_json::<Mensagem>().await {
            Ok(mensagem) => mensagem,
            Err(_) => return json_status(StatusCode::BAD_REQUEST, json!({"error": "json inválido"})),
        };
        let texto = mensagem.texto.trim();
        if texto.is_empty() {
            return json_status(StatusCode::BAD_REQUEST, json!({"error": "texto vazio"}));
        }
        match agents::submit(texto.to_string()).await {
            Ok(id) => json_status(
                StatusCode::ACCEPTED,
                json!({"conversa_id": id, "status": "queued"}),
            ),
            Err(error) => {
                eprintln!("submit: {error}");
                json_status(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    json!({"error": error.to_string()}),
                )
            }
        }
    }
}

fn json_status(status: StatusCode, body: serde_json::Value) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .expect("resposta json")
}
