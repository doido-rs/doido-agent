use doido_agent::{async_trait, Agent, Context, Outcome, Result, Role};

/// Manda a conversa para o modelo e imprime o texto e a resposta.
pub struct ChatAgent;

#[async_trait]
impl Agent for ChatAgent {
    async fn reply(&self, ctx: &mut Context) -> Result<Outcome> {
        let conversation = ctx.conversation().await?;
        let texto = conversation
            .utterances
            .iter()
            .rev()
            .find(|utterance| utterance.role == Role::User)
            .map(|utterance| utterance.text.clone())
            .unwrap_or_default();
        println!("texto: {texto}");
        let completion = match ctx.complete().await {
            Ok(completion) => completion,
            Err(error) => {
                eprintln!("resposta: erro: {error}");
                return Err(error);
            }
        };
        println!("resposta: {}", completion.text);
        Ok(Outcome::done(completion.text))
    }
}
