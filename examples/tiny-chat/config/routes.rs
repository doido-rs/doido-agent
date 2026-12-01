use crate::controllers::MensagensController;
use doido::controller::{axum, routes};

pub fn router() -> axum::Router {
    routes! {
        post!("/mensagens", MensagensController::create);
    }
}
