# doido-agent — síntese das arquiteturas e plano

Pesquisa consolidada em 1 de dezembro de 2026. A crate ainda não implementa o runtime: este documento é a base para isso.

`doido-agent` é uma biblioteca Rust acoplada a um app Doido. O processo HTTP do app submete trabalho e observa eventos. Outro processo, o mesmo binário com outro subcomando, executa o turno: chama o modelo, dispara ferramentas e fala com servidores MCP. O desenho espelha o worker do `doido-jobs` (`Commands::Worker` em `doido/src/cli.rs` chama `doido_jobs::commands::worker::run`).

Duas superfícies, um processo de execução:

- **Interação interna do app.** Controllers e models não falam com a LLM. Gravam um turno e leem eventos. Ferramentas de domínio são funções Rust do próprio app, registradas na lib e executadas dentro do worker, com o pool do `doido-model`, do mesmo jeito que um `#[job]`.
- **Interface do agente com a LLM.** Catálogo de providers, loop, schema de tools e cliente MCP. Isso só roda no processo do agente.

## O que cada harness é, em uma frase

| Sistema | O que é | O que aproveitar | O que não trazer |
| --- | --- | --- | --- |
| Claude Code | Harness em volta de um modelo: prompt, tools, permissão, compactação | Loop, seções de prompt, MCP no mesmo pool de tools, hooks | Toolset de coding, subagentes e o produto CLI |
| Codex | Core em Rust + protocolo JSON-RPC bidirecional (thread / turn / item) | Fronteira processo, turno durável, aprovação que pausa o turno | Sandbox de SO e o app-server completo na v1 |
| OpenCode | Motor headless, provider como dado, clientes trocáveis | Catálogo, Ollama, MCP, teto de saída de tool, admissão durável | Servidor HTTP de 18 grupos, Effect, `models.dev` como dependência dura |
| LangGraph | Grafo de estado com checkpoint por super-step | Estado explícito, passo de tool separado da chamada ao modelo, `thread_id` | O runtime Python e um grafo genérico na v1 |
| IronClaw | Agent OS em Rust, com fronteira de host e lanes de execução | Um loop só, delegado por consumidor, segredo injetado na borda | WASM, canais, gateway, OS de credenciais |
| PicoClaw | Loop ReAct mínimo, bus de mensagens, provider por `protocol/model` | Trait de provider, MCP no mesmo registry, roteamento para modelo pequeno | Dezenas de canais e a meta de <10 MB |

Fontes primárias no final.

## O loop é o mesmo em todos

Todo harness pesquisado reduz ao mesmo ciclo. Os nomes mudam; a máquina de estados não.

1. Admitir o pedido do usuário de forma durável.
2. Montar system prompt, histórico e o conjunto de tools.
3. Chamar o modelo em stream.
4. Se a resposta não tem tool call, o turno acaba numa mensagem do assistente.
5. Se tem, executar cada tool, acrescentar o resultado e voltar ao passo 3.
6. Parar também por cancelamento, limite de iterações, estouro de contexto ou pedido de aprovação.

Claude Code descreve isso como gather context → take action → verify, com o harness em volta do modelo ([How Claude Code works](https://code.claude.com/docs/en/how-claude-code-works), [agent loop do SDK](https://code.claude.com/docs/en/agent-sdk/agent-loop)). Codex formaliza a mesma coisa como um **turn** dentro de uma **thread**, e cada pedaço (texto, reasoning, comando, patch) é um **item** ([Unrolling the Codex agent loop](https://openai.com/index/unrolling-the-codex-agent-loop/), [app server](https://learn.chatgpt.com/docs/app-server)). OpenCode sai do loop quando `finish != "tool-calls"` e trava um “doom loop” se a mesma tool se repete três vezes seguidas. PicoClaw limita a 10 iterações por padrão. IronClaw usa 50 e ainda empurra o modelo (“tool intent nudge”) quando ele descreve uma tool em texto sem emitir a chamada.

LangGraph é o mesmo ciclo escrito como grafo. `create_agent` liga dois nós: o nó do modelo e o `ToolNode`. Se a `AIMessage` traz `tool_calls`, a aresta volta para as tools; senão, termina. O checkpointer grava o estado a cada super-step, chaveado por `thread_id`. Um nó que quebra recomeça do início da função, então o efeito colateral precisa ser idempotente ([Graph API](https://docs.langchain.com/oss/python/langgraph/graph-api), [checkpointers](https://docs.langchain.com/oss/python/langgraph/checkpointers)).

Consequência para a crate: o passo do modelo e o passo da tool são registros separados. Se o processo morre depois da resposta do modelo e antes da tool, o worker retoma da tool, sem chamar o modelo de novo.

## Processo separado, no molde do doido-jobs

`doido-jobs` não é um daemon à parte. A lib entra no binário do app. `app server` atende HTTP. `app worker` é outro processo do mesmo binário: carrega a fila, reserva um job e despacha para o handler que o `inventory` registrou no link. O `WorkerEngine` limita concorrência, faz reclaim de lease e, no Ctrl-C, drena o que já está em voo.

O agente repete esse corte.

```text
processo HTTP (app server)              processo do agente (app agent)
─────────────────────────────           ──────────────────────────────
controller / model                      AgentEngine
submit_turn(session, input)  ───────►   reserva o turno (lease)
lê agent_events              ◄───────   loop: modelo → tools → eventos
não importa provider                    provider, MCP, tools de domínio
```

O banco é a fronteira, como `doido_jobs` é a fronteira entre o request e o worker. Não há RPC obrigatório entre os dois processos. O HTTP insere o turno e segue. O worker faz lease, executa, grava eventos, dá ack. Lease vencido volta para a fila, no mesmo espírito de `reclaim_expired`.

As tools de domínio rodam **dentro** do worker. São código do app, compilado no mesmo binário, e por isso enxergam models e o pool. A regra prática é a mesma dos jobs: a tool chama o model da app; não reimplementa regra de negócio.

Um protocolo JSON-RPC no estilo do Codex app server (`initialize`, `thread/start`, `turn/start`, notificações `item/*`, `turn/completed`, e o servidor pedindo aprovação no meio do turno) é o formato certo se um dia existir um cliente fora do binário. Na v1 a tabela de eventos cumpre esse papel para a UI do próprio app. O schema dos eventos já nasce com os três níveis do Codex: sessão (thread), turno, item.

Steering, que OpenCode e Codex tratam como cidadão de primeira classe: uma mensagem nova entra no turno em andamento em vez de esperar o fim. Na v1 basta cancelar o turno corrente e começar outro com o histórico. Steer de verdade fica para quando a UI precisar interromper no meio do stream.

## Providers: modelo é configuração

OpenCode separa o catálogo do código. O registro `models.dev` diz qual adapter e qual API; o endpoint OpenAI-compatible cobre o resto, inclusive local. A camada nova (`packages/llm`) parte o acesso em quatro eixos: protocolo de fio, rota (URL + auth), provider e política de cache. Ollama entra sem conta: a lib sonda `http://127.0.0.1:11434`, fica só com modelos cuja metadata tem capability `completion`, e aceita `baseURL` terminada em `/v1` (daí deriva `/api/tags` e `/api/show`). A descoberta refresca e, se o daemon cai, conserva o último inventário bom ([Providers](https://opencode.ai/docs/providers/), [Ollama + OpenCode](https://docs.ollama.com/integrations/opencode)).

PicoClaw faz a versão magra do mesmo desenho: uma entrada `model_list` com `protocol/model` e `api_base`. Ollama e vLLM são OpenAI-compatible em `localhost` ([README](https://github.com/sipeed/picoclaw/)).

Para esta crate o provider é um trait com uma operação: `stream(request) -> eventos`. A rota é dado. O teste do framework não usa nenhum desses fios: usa o provider `gguf`, descrito abaixo.

| Protocolo | Quem cobre | Quando |
| --- | --- | --- |
| `gguf` | Um arquivo `.gguf` executado no próprio processo | Provider dos testes do framework. Feature opcional para um app que queira o mesmo modo offline |
| `openai-chat` e `openai-compatible` | OpenAI, Groq, Together, OpenRouter, vLLM, llama.cpp server, Ollama em `/v1` | Um cliente, muitos hosts. Smoke test opcional, fora do `cargo test` padrão |
| `anthropic-messages` | Claude, e proxies que falam o fio da Anthropic | Tool use e cache de prompt não cabem no fio da OpenAI sem perda |
| `gemini` | Google | Se um app precisar |

Não embutir dezenas de SDKs. Provedor novo sem fio novo é uma linha de configuração: `base_url`, `api_key` (ou env), `model`, capabilities. O catálogo vive no `config/*.yml` do app, não num fetch obrigatório para `models.dev`. Um snapshot embutido pode existir mais tarde; a rede não pode ser condição para o worker subir.

### Provider `gguf`: o teste do framework

O suite do `doido-agent` exercita loop, pipeline, tools e worker com um modelo de verdade, no mesmo processo do teste, sem rede, sem Ollama e sem `llama-cli`. O provider recebe o conteúdo do `.gguf` já em memória e a chamada `stream` não faz I/O: não abre arquivo, não abre socket, não cria subprocesso.

```text
include_bytes!("fixtures/agent-test.gguf")
        │  &[u8]  (o teste não lê o disco em runtime)
        ▼
GgufProvider::from_bytes(bytes)     construção: pesos e contexto no processo
        │
        ▼
stream(request)                     tokenizar → forward → amostrar
        │                           só CPU, n_gpu_layers = 0
        ▼
eventos do mesmo trait dos providers remotos
```

Contrato:

- A API do provider aceita `&[u8]`, nunca um `Path`. Quem quiser usar um arquivo em produção lê os bytes uma vez na subida do worker e entrega o buffer. Essa leitura fica fora do provider e fora dos testes.
- Os testes embutem o fixture com `include_bytes!`. O binário de teste não abre o `.gguf` em runtime.
- Backend: `llama.cpp` ligado na crate, backend CPU. A crate monta o contexto, tokeniza e amostra. Não há processo auxiliar.
- A API C estável (`llama_model_load_from_file` / `llama_model_load_from_splits`) só aceita path. Não existe `load_from_buffer` suportado. A construção usa um `memfd` anônimo no Linux: os bytes vão para um inode sem nome no próprio processo, o runtime mapeia esse descritor, e `stream` não toca mais nele. Não se grava arquivo em `/tmp` nem no workspace. Se o upstream ganhar carga por buffer, o `memfd` sai e os bytes entram direto.
- Amostragem dos testes é greedy (`temperature = 0`, seed fixa, `n_ctx` curto, na casa de 256–512). Duas chamadas com o mesmo request produzem os mesmos token ids.
- O fixture versionado em `tests/fixtures/` é um GGUF minúsculo, da classe de centenas de KB a poucos MB. Não é um modelo de chat útil. Serve para o caminho real de inferência.
- Tool call no teste não depende do modelo “acertar” a ferramenta. O request de teste pode trazer uma gramática GBNF com uma única sequência legal, o tool call que o parser da crate já entende. O forward roda de verdade; o sampler só aceita essa sequência. O loop então executa a tool Rust e faz a segunda geração. Sem a gramática, o provider só completa texto.
- Capability `tools` deste provider é “parse do texto gerado”, não o campo `tool_calls` do fio OpenAI. O loop não sabe qual provider produziu o evento.

O que este provider não é: um mock que devolve tool calls scriptadas, um download na hora do teste, nem o modo default de um app Doido. App em produção continua em provider remoto ou Ollama. A feature `gguf` existe para o suite e para quem quiser o mesmo modo offline. O `cargo test` da crate liga essa feature e não tem teste `#[ignore]` esperando daemon ou chave.

Cada modelo declara capabilities, porque modelo pequeno mente se a gente assumir o contrário:

- `completion` — aparece na descoberta do Ollama; embedding fica de fora.
- `tools` — se falso, o turno é uma completação só. Sem loop de tool. Muitos modelos de 1B–3B não emitem tool call de forma confiável.
- `stream` — se falso, a lib ainda entrega eventos, só que o item inteiro chega de uma vez.
- `vision` — fora da v1.
- `context_window` — teto real, não um 128k imaginário.

### O que a máquina aguenta

Ollama escolhe o contexto default pela VRAM: 4k abaixo de 24 GiB, 32k entre 24 e 48, 256k a partir de 48 ([context length](https://docs.ollama.com/context-length)). Agente de coding pede 64k ou mais; numa máquina pequena isso empurra o modelo para a CPU e o turno fica inutilizável. Um agente de app Doido, com tools curtas de domínio, vive bem em 4k–8k se compactar cedo e truncar saída de tool.

Estimativa de memória para um modelo Q4, um request, contexto curto (~4k). É ordem de grandeza, não medição: conferir com `GET /api/ps` (`size`, `size_vram`, `context_length`) e com `POST /api/show`.

| Classe | Exemplos | Memória aproximada | Uso honesto |
| --- | --- | --- | --- |
| ~1B | Llama 3.2 1B | ~2 GB | Completação curta, sem tools |
| 1.5B–4B | Qwen3 1.7B / 4B, Llama 3.2 3B | ~3–4 GB | Tools só se a ficha disser `tools: true`; contexto 4k |
| 7B–8B | Llama 3.1 8B, Qwen3 8B | ~6–8 GB | Loop de tools com poucas definições e contexto 4k–8k |
| 14B | Qwen e similares | ~10–12 GB | Agent default em workstation |
| 32B+ | — | ~20 GB ou mais | Só se `/api/ps` mostrar folga e GPU perto de 100% |

A seleção na v1 é por sessão, não por mensagem. PicoClaw tem roteamento “pergunta simples → modelo barato”; isso fica para depois.

Ordem de escolha:

1. Se o app fixou `model`, usar esse.
2. Senão, se Ollama responde, listar modelos com `completion` cujo tamanho estimado cabe na RAM livre (deixa uma reserva; não usar 100% da máquina).
3. Entre os que cabem, preferir o que tem `tools` quando o turno pede tools.
4. Se nenhum cabe, ou o daemon não está no ar, cair para o provider remoto configurado.
5. Se o escolhido não tem `tools`, executar pipeline de uma chamada, e gravar isso no evento do turno para a UI não prometer um agente.

`num_ctx` vai no request. Não herdar 64k de um agente de repositório.

## MCP: o worker é o cliente

A especificação estável usada como base é a [revisão 2025-11-25](https://modelcontextprotocol.io/specification/2025-11-25). Dois transportes padrão:

- **stdio.** O cliente lança o servidor como subprocesso. Mensagens JSON-RPC delimitadas por newline em stdin/stdout. Log vai para stderr. Nada que não seja mensagem MCP pode ir para stdout.
- **Streamable HTTP.** Um endpoint POST/GET. O cliente manda `Accept: application/json, text/event-stream` e aceita os dois tipos de resposta. O transporte HTTP+SSE antigo (2024-11-05) só entra como compatibilidade, se um servidor local ainda exigir.

Ciclo, igual em Claude Code, OpenCode, PicoClaw e IronClaw:

1. `initialize` com a versão do protocolo e as capabilities do cliente.
2. Notificação `notifications/initialized`.
3. `tools/list`, paginado por `cursor`, até acabar.
4. No loop, `tools/call` com `name` e `arguments`. O resultado é `content[]` mais `isError`.
5. Se o servidor anunciou `tools.listChanged`, escutar `notifications/tools/list_changed` e refazer a lista.

OpenCode ainda sonda uma revisão mais nova (2026-07-28, método `server/discover`) e cai para o `initialize` clássico. A crate começa no 2025-11-25. Probe de revisão futura é opcional e não bloqueia a conexão.

PicoClaw liga os servidores em paralelo na subida, a partir de `tools.mcp.servers`, e mistura as tools deles no mesmo registry das tools nativas. O comando `picoclaw mcp` só edita configuração; quem mantém o processo filho é o agente. IronClaw trata MCP como uma lane: o HTTP do servidor passa por um cliente de host, com allowlist, e o segredo é injetado na borda, nunca no argumento que o modelo vê.

Regras para a crate:

- O processo do agente é o dono dos filhos stdio. Morreram com ele. O processo HTTP não lança MCP.
- Tool MCP entra no mesmo registry, com nome `mcp__<servidor>__<tool>`, para não colidir com as tools de `app/tools`.
- Instruções do servidor, quando existirem, vão numa seção **não cacheável** do system prompt. Claude Code faz isso porque servidor conecta e cai no meio da sessão.
- Saída grande é truncada (OpenCode usa 2000 linhas ou 50 KB, guarda o resto em arquivo e devolve o caminho ao modelo). Sem isso um `tools/call` come a janela de 4k.
- Servidor MCP é extensão confiável. Codex deixa explícito que tool MCP **não** passa pelo sandbox do shell. Não prometer isolamento que o protocolo não dá. Allowlist de host para MCP HTTP, e não colocar API key dentro do texto enviado ao modelo.
- Resources e prompts MCP ficam fora da v1. Tools primeiro.

Configuração, no YAML do app:

```yaml
agent:
  mcp:
    filesystem:
      transport: stdio
      command: npx
      args: ["-y", "@modelcontextprotocol/server-filesystem", "/caminho/do/app"]
    docs:
      transport: http
      url: https://example.com/mcp
      # header de auth lido de env, injetado pelo worker
```

## Prompt, tools e o que o app registra

Claude Code monta o system prompt por seções. A maior parte é estável e pode ser cacheada; a seção de instruções MCP é recalculada. OpenCode faz a mesma álgebra com “context sources”: a base é imutável por época e uma mudança (skill, data, MCP) vira uma mensagem de sistema no meio da conversa, sem reescrever o prefixo inteiro.

Na crate, quatro seções, nesta ordem, para o prefixo cachear:

1. Papel e regras fixas do app.
2. Tools de `app/tools`: nome, descrição, quando usar. Texto curto, no arquivo da tool.
3. Ambiente estável (nome do app, fuso, modelo escolhido, janela).
4. Bloco dinâmico: instruções MCP e aviso de compactação. Por último, de propósito.

Tool de `app/tools`:

```text
nome, descrição, JSON Schema de entrada, fn async(args, ctx) -> resultado
```

`ctx` carrega a conversa, o cancelamento e o pool da app, análogo ao `JobContext` do `doido-jobs` e ao `Context` de tool do OpenCode (`sessionID`, `abort`, `ask`). Três origens, uma lista materializada por turno:

- tools cadastradas em `app/tools`;
- tools MCP conectadas;
- nada de bash/editar arquivo na lib. Se um app quiser isso, cadastra uma tool em `app/tools` ou sobe um MCP. A lib não vira um agente de coding.

Permissão na v1 é allow/deny por nome de tool na config. `ask` (pausar e esperar o HTTP responder) usa o mesmo mecanismo de lease: o turno fica `waiting_approval` e o worker solta o slot. Codex faz isso com request JSON-RPC para o cliente; aqui o cliente é a tabela.

Compactação: quando a estimativa de tokens passa de uma fração da janela (começar em ~70%), resumir o miolo e manter o system prompt, as últimas mensagens e o resultado das tools ainda não consumidas. OpenCode e PicoClaw fazem isso; LangGraph faz por reducer de mensagens mais uma política que o app escolhe. A estimativa pode ser grosseira (chars/4) até existir um tokenizer por provider.

## Pipeline, para quando o app quer mandar

LangChain separa duas coisas que a crate também deve separar:

- **Agente.** O modelo decide a próxima tool. É o loop acima. Serve quando o caminho não é conhecido.
- **Pipeline.** O app declara os passos. O modelo só completa. LangGraph modela isso como `State` + nós + arestas fixas ou condicionais, compilado antes de rodar. Os padrões úteis são cadeia (passo 2 vê a saída do passo 1), roteador (uma classificação escolhe o ramo) e worker paralelo (vários nós no mesmo super-step). O `create_agent` é o caso especial em que a aresta condicional é “tem tool_call?”.

Na crate, pipeline é uma lista ordenada de passos que o app registra: `prompt`, `complete`, uma tool de `app/tools` (sem o modelo escolher), `route`. Mesmo provider, mesma tabela de eventos, mesmo worker. A diferença é quem escolhe o próximo passo. Modelo sem capability `tools` só pode rodar pipeline.

Não adotar LangGraph como dependência, nem um interpretador de grafo genérico na v1. Uma lista de passos com um `route` já cobre o que um controller Doido precisa. Grafo com checkpoint por nó fica viável depois, porque o turno já é durável.

## O que IronClaw e PicoClaw ensinam, e onde param

IronClaw tem um único `run_agentic_loop`. Chat, job e container variam por um `LoopDelegate`: `check_signals`, `before_llm_call`, `call_llm`, `handle_text_response`, `execute_tool_calls`. O loop em si conta iteração, refresca a lista de tools e aplica o nudge. A fronteira de host é o outro ensinamento: segredo não entra no WASM nem no argumento da tool; a resposta volta por um detector de vazamento. Isso, em escala de lib, vira uma regra simples: credencial de provider e header de MCP ficam no worker; o texto que volta para o modelo passa por truncamento e por um filtro de segredos conhecidos (a própria API key, se aparecer na saída).

O resto do IronClaw — WASM com fuel, lane Docker, rotinas, heartbeat, gateway web — duplica o que o Doido já tem (jobs, cron, server) ou é um produto diferente. Não portar.

PicoClaw confirma que o núcleo cabe em pouco código: bus, `AgentLoop`, `ContextBuilder`, `LLMProvider`, `ToolRegistry`, `SessionManager`, `mcp.Manager`. O bus existe porque há muitos canais (Telegram, CLI, …). Num app Doido o “canal” é a tabela escrita pelo HTTP. Não criar um message bus interno além da fila de turnos.

## Agent e run

No `doido-controller`, o router entrega um request a uma action. A action é um `async fn(ctx: &mut Context) -> Response` dentro de um `#[controller]`. O controller agrupa essas actions, os `before_action` / `after_action` / `around_action`, e o recurso. O corpo da action fica fino e chama model. O `Context` existe só durante aquele request.

O paralelo nesta lib tem a mesma forma e outro nome. `controller` e `action` já são a camada HTTP do mesmo binário: é uma action de controller que enfileira o trabalho do agente.

| doido-controller | doido-agent | Papel |
| --- | --- | --- |
| Controller (`app/controllers`, `#[controller] impl PostsController`) | **Agent** (`app/agents`, `#[agent] impl SupportAgent`) | Impl que o app cadastra. Agrupa as entradas, o prompt, as tools de `app/tools` e os filtros |
| Action (`show`, `create`, …) | **Run** (`reply`, `classify`, …) | Unidade que o worker invoca. `async fn(ctx: &mut Context) -> Outcome` |
| `Context` | `Context` | Saco de um turno: sessão, input, cancelamento, pool do app. Não é o `Context` HTTP |
| `before_action` / `around_action` | `before_run` / `around_run` | Filtro em volta da run. Pode cortar o caminho, por exemplo para negar ou pedir aprovação |
| Router | Worker | Escolhe a run (`SupportAgent#reply`) e a executa no processo do agente |
| Response | `Outcome` + eventos | O que a run devolve. O stream de itens fica na tabela; a run devolve o desfecho |

Uma run abre o loop com a LLM ou uma pipeline de passos fixos. As duas são runs. Tool não é run: tool é o que o loop chama no meio da run, do mesmo jeito que uma action chama um model. Quem escolhe a run é o app. Quem escolhe a tool é o modelo.

O irmão que já existe é o job. Action atende o request HTTP, job atende a fila, run atende o turno. Job ficou uma função solta porque não compartilha filtro nem prompt. Agent existe porque várias runs compartilham.

```rust
#[agent(tools = [get_document])]
impl SupportAgent {
    #[before_run(load_ticket)]
    async fn reply(ctx: &mut Context) -> Outcome {
        ctx.complete().await
    }
}
```

`load_ticket` lê o model da app e coloca o estado no `Context`. `reply` não contém regra de negócio. O nome da run no despacho é `SupportAgent#reply`. `get_document` não está definida nesse arquivo.

## Onde o app cadastra

O padrão do app Doido é o mesmo de `app/controllers` e `app/jobs`. Agent e tool não ficam dentro do controller, nem soltos em `src/`.

| Caminho | O que é | Arquivo |
| --- | --- | --- |
| `app/agents/` | Um agent por arquivo | `support_agent.rs` exporta `SupportAgent` |
| `app/tools/` | Uma tool por arquivo | `get_document.rs` exporta a tool `get_document` |
| `src/main.rs` | Liga os módulos no binário | `mod agents` e `mod tools`, como já faz com `mod jobs` |

`app/agents/mod.rs` declara os agents. `app/tools/mod.rs` declara as tools. Os dois entram no binário pelo `src/main.rs`, senão o linker corta o registro e o processo do agente sobe sem eles. O processo HTTP e o processo do agente são o mesmo binário, então os dois enxergam o cadastro.

```rust
#[path = "../app/agents/mod.rs"]
mod agents;

#[path = "../app/tools/mod.rs"]
mod tools;
```

```rust
// app/agents/mod.rs
pub mod support_agent;

// app/tools/mod.rs
pub mod get_document;
```

```rust
// app/tools/get_document.rs
#[tool(description = "Lê um documento pelo id")]
async fn get_document(ctx: &Context, input: GetDocumentInput) -> Result<String> {
    let documento = ctx
        .mcp("docs")
        .call("get_document", json!({ "id": input.id }))
        .await?;
    ctx.converse()
        .append("agent", format!("Documento carregado:\n{documento}"))
        .await?;
    Ok(documento)
}
```

O agent só escolhe quais tools de `app/tools` entram naquela run. A tool é quem fala com model, MCP ou os dois. Vários agents podem listar a mesma tool. Tool MCP que veio de um servidor não ganha arquivo em `app/tools`: ela entra pelo YAML e pelo cliente do worker, com o prefixo `mcp__`. Arquivo em `app/tools` é tool escrita pela app. Ela pode, por dentro, chamar um MCP, como `get_document` faz.

## Fluxo: HTTP, modelo e Kafka

Um agent escuta a API HTTP, fala com o modelo e grava a conversa num tópico. São quatro pontos. O dado atravessa os quatro. Nenhum ponto fala com o vizinho do vizinho: a action não chama o modelo e não produz no Kafka. A run não lê o socket HTTP.

```text
cliente                processo HTTP              processo do agente
  │                         │                            │
  │  POST /conversas/c1     │                            │
  │  { "texto": "..." }     │                            │
  │ ───────────────────────►│ ConversasController#create │
  │                         │  grava a fala do usuário   │
  │                         │  enfileira SupportAgent    │
  │ ◄─────── 202 { c1 } ────│         #reply            │
  │                         │                            │
  │                         │   reserva a conversa c1    │
  │                         │ ──────────────────────────►│ lê as falas de c1
  │                         │                            │ manda ao modelo
  │                         │                            │ recebe a resposta
  │                         │                            │ produz no tópico
  │                         │                            │   agent.conversas
  │                         │                            │   chave = c1
  │                         │                            │ solta a reserva
```

A conversa `c1` já existe ou nasce nesse POST. O id volta na resposta. A próxima mensagem repete o POST com o mesmo `c1`. O modelo vê as falas anteriores porque elas foram parar no log sob essa chave.

O corpo que entra na action:

```json
{ "texto": "qual o status do pedido 42?" }
```

`app/controllers/conversas_controller.rs` anexa a fala, marca a conversa como `queued` e enfileira a run. A resposta HTTP fecha nesse ponto. O handler termina. O modelo ainda não foi chamado. O corpo não traz texto do agente.

```json
{ "conversa_id": "c1", "status": "queued" }
```

```rust
#[controller]
impl ConversasController {
    async fn create(ctx: &mut Context) -> Response {
        let conversa_id = ctx.param("id").unwrap_or_else(Conversation::create);
        let texto = ctx.body_json::<Mensagem>().await.unwrap().texto;

        Conversation::append(&conversa_id, "user", &texto).await.unwrap();
        SupportAgent::reply(RunRequest {
            conversa_id: conversa_id.clone(),
        })
        .enqueue()
        .await;

        ctx.json(json!({ "conversa_id": conversa_id }))
    }
}
```

O que fica gravado para a run ler, antes do modelo:

```json
{ "conversa_id": "c1", "ordem": 1, "papel": "user", "texto": "qual o status do pedido 42?" }
```

`app/agents/support_agent.rs` roda no worker. `complete` monta a janela com as falas de `c1`, chama o provider e devolve o texto. Em seguida a run produz no tópico. A chave é o id da conversa, então todas as execuções da mesma conversa caem na mesma partição, em ordem.

```rust
#[agent]
impl SupportAgent {
    async fn reply(ctx: &mut Context) -> Outcome {
        let resposta = ctx.complete().await?;

        ctx.kafka("agent.conversas")
            .publish(
                &ctx.conversa_id(),
                json!({
                    "conversa_id": ctx.conversa_id(),
                    "papel": "agent",
                    "texto": resposta.text,
                }),
            )
            .await?;

        Outcome::done(resposta.text)
    }
}
```

O pedido que `complete` manda ao modelo é a conversa, não o HTTP e não o Kafka:

```json
{
  "messages": [
    { "role": "system", "content": "Você responde sobre pedidos." },
    { "role": "user", "content": "qual o status do pedido 42?" }
  ]
}
```

A resposta do modelo:

```json
{ "role": "assistant", "content": "O pedido 42 está em trânsito." }
```

O registro produzido no tópico `agent.conversas`. A chave Kafka é `c1`. O valor é a fala:

```json
{
  "conversa_id": "c1",
  "papel": "agent",
  "texto": "O pedido 42 está em trânsito."
}
```

Quem escuta o tópico aplica o registro na conversa `c1` e marca `done`. O cliente, que já recebeu o `202`, busca o resultado quando quiser. `GET /conversas/c1` lê a conversa. Enquanto o worker não terminou, `status` é `queued` ou `running` e a fala do agente ainda não está lá. Depois do registro no tópico, a mesma URL devolve o texto.

```rust
#[controller]
impl ConversasController {
    async fn show(ctx: &mut Context) -> Response {
        let conversa_id = ctx.param("id").expect("id");
        let conversa = Conversation::load(&conversa_id).await.unwrap();
        ctx.json(json!({
            "conversa_id": conversa_id,
            "status": conversa.status,
            "falas": conversa.falas,
        }))
    }
}
```

```json
{
  "conversa_id": "c1",
  "status": "done",
  "falas": [
    { "papel": "user", "texto": "qual o status do pedido 42?" },
    { "papel": "agent", "texto": "O pedido 42 está em trânsito." }
  ]
}
```

A run seguinte, com o mesmo id, lê as duas falas e manda as duas ao modelo. O processo que produziu o registro não precisa continuar no ar. O processo HTTP que respondeu o `202` também não.

```json
{
  "messages": [
    { "role": "system", "content": "Você responde sobre pedidos." },
    { "role": "user", "content": "qual o status do pedido 42?" },
    { "role": "assistant", "content": "O pedido 42 está em trânsito." },
    { "role": "user", "content": "e a previsão?" }
  ]
}
```

O tópico é o log que atravessa execuções. A action HTTP não escolhe partição, não chama provider e não monta mensagem de modelo. A run não lê o body do request. Ela lê a conversa pelo id, fala com o modelo e devolve uma fala para o mesmo id.

## Forma da crate

Biblioteca. Sem binário próprio. O app Doido ganha o subcomando no CLI do framework, como já acontece com `worker`.

Módulos, na ordem em que passam a existir:

| Módulo | Responsabilidade |
| --- | --- |
| `session` | Sessão, turno, item, estados (`queued`, `running`, `waiting_approval`, `succeeded`, `failed`, `cancelled`) |
| `loop_` | O ciclo único. Limite de iterações, doom-loop de tool idêntica, cancelamento entre iterações |
| `provider` | Trait `stream`, fio OpenAI-compatible, fio Anthropic, catálogo vindo do YAML |
| `gguf` | Provider in-process. `from_bytes`, `llama.cpp` CPU, `stream` sem I/O. Fixture dos testes |
| `ollama` | Descoberta `/api/tags` + `/api/show`, filtro `completion`, checagem de memória via `/api/ps` e RAM livre |
| `tool` | Registry do que está em `app/tools`, truncamento de saída |
| `mcp` | Cliente stdio e Streamable HTTP, `initialize` / `tools/list` / `tools/call` |
| `pipeline` | Passos fixos declarados pelo app |
| `worker` | `run(shutdown)`: lease, concorrência, drain no Ctrl-C |
| `store` | Persistência. Feature opcional em cima do `doido-model`, para o HTTP e o worker compartilharem o banco |

Features de Cargo, para um app que só quer o loop remoto não puxar MCP nem o model:

- default: tipos, loop, provider OpenAI-compatible;
- `gguf`: runtime in-process. Ligada nos testes da crate; o app só liga se for servir `.gguf` sem daemon;
- `anthropic`;
- `ollama`;
- `mcp`;
- `persist` (`doido-model`);
- `cli` (o subcomando, atrás de clap, no mesmo estilo de `doido-jobs`).

Concorrência: N turnos, um por sessão. Duas entregas na mesma sessão serializam. Sessões diferentes correm em paralelo até o limite do engine, como o semáforo do `WorkerEngine`.

Eventos mínimos, para a UI do app reproduzir o stream sem estar no processo: `turn.started`, `item.delta`, `item.completed`, `tool.started`, `tool.completed`, `turn.completed`, `turn.failed`. O HTTP faz polling nessa tabela no começo. SSE ou Cable entram quando a UI existir; não são parte do núcleo.

## Plano de implementação

Cada fase deixa a crate utilizável. Nenhuma fase abre sandbox, subagente, skill ou WASM. Da fase 1 em diante, o teste automatizado do framework passa pelo provider `gguf`. Provedor scriptado não faz parte do suite.

### 1. Tipos, provider `gguf` e loop

Sessão em memória. `GgufProvider::from_bytes` com o fixture embutido. `stream` greedy, determinístico, sem I/O. O loop respeita limite, cancelamento e a parada quando não há tool call. O teste de tools manda uma gramática de uma sequência só, executa a tool Rust e faz a segunda geração no mesmo modelo. Retomada: a resposta do modelo já gravada não é pedida de novo se a tool ainda não rodou.

Critério: `cargo test` passa offline. Um turno de duas gerações (tool no meio) roda inteiro in-process. Duas execuções do mesmo request produzem os mesmos token ids.

### 2. Provider OpenAI-compatible

`stream` real contra chat completions, incluindo `tools` / `tool_calls`. A mesma implementação aponta para Ollama (`http://127.0.0.1:11434/v1`) e para um host remoto, mudando só a rota. Anthropic fica na fase seguinte, com o próprio fio, porque tool use não é igual. O evento de saída é o mesmo do provider `gguf`, para o loop não ganhar um segundo caminho.

Critério: o teste do framework continua sendo o GGUF. Um smoke test, ignorado sem `OLLAMA_HOST` ou sem chave, completa um turno contra o fio compatível. Ele não entra no `cargo test` padrão.

### 3. Descoberta local e capabilities

Cliente Ollama nativo só para inventário (`/api/tags`, `/api/show`, `/api/ps`), não para o chat. Classificar `completion` e, por configuração ou heurística de família, `tools`. Seleção por sessão conforme a tabela de memória. Modelo sem `tools` força pipeline de uma chamada.

Critério: com o daemon no ar, a lib escolhe um modelo que cabe e registra a janela que vai usar. Sem daemon, cai para o remoto configurado sem falhar o boot. Esse comportamento é smoke do provider Ollama. O suite do framework segue no GGUF e não sobe o daemon.

### 4. Tools de domínio e MCP

Registry único. Tool de `app/tools` com schema. Cliente MCP stdio e HTTP na revisão 2025-11-25. Truncamento de saída. Nome prefixado. Segredo de header fora do prompt.

Critério: o modelo do teste continua sendo o GGUF in-process. Um servidor MCP stdio de teste (um script que responde JSON-RPC) lista uma tool e o loop a chama. O subprocesso é do servidor MCP, não do modelo. Uma tool em `app/tools` vê o contexto da app e, se precisar, chama esse MCP.

### 5. Worker como processo

Store no banco via `doido-model` (sqlite no teste, o backend do app em produção). `submit_turn` no processo HTTP, `run` no outro. Lease, ack, reclaim, drain no sinal. Eventos gravados a cada item.

Critério: dois processos do mesmo binário de teste; o primeiro enfileira, o segundo executa o turno no GGUF in-process, o primeiro lê `turn.completed`. O padrão de teste é o de `doido-jobs` (`run(once)` drena e sai). Nenhum dos dois processos fala com a rede.

### 6. Pipeline

Passos `complete` e `tool` declarados pelo app, mesmo store e mesmo worker. Roteador simples (a saída de um passo escolhe o próximo nome).

Critério: um fluxo de duas completações roda no GGUF, sem tool call decidida pelo modelo.

### 7. Operação do loop

Compactação ao passar da fração da janela. Doom-loop. `waiting_approval` que solta o slot. Filtro de segredo na saída que volta ao modelo. Seção dinâmica de instruções MCP.

Isso fecha o núcleo. Skill preguiçosa (só nome e descrição no prompt, corpo sob demanda), subagente e steer no meio do stream são extensões, cada uma com o loop atual intacto.

## Fora de escopo

- Agente de coding: shell, patch, busca em repositório, sandbox landlock/seatbelt.
- Servidor HTTP de agente, SDK gerado, TUI.
- WASM e construção dinâmica de tool.
- Canais (Telegram, Slack, e-mail).
- Grafo arbitrário, time-travel de checkpoint, middleware no estilo LangChain.
- Dependência de rede para o catálogo de modelos.
- Embeddings e RAG. Se um app precisar, é uma tool em `app/tools` ou um MCP.
- Mock de provider no suite. Inferência de teste é o `.gguf` in-process.
- `llama-cli`, servidor `llama.cpp` ou arquivo temporário como forma de carregar o fixture.

## Fontes

Consultadas em 1 de dezembro de 2026.

- Claude Code: [How Claude Code works](https://code.claude.com/docs/en/how-claude-code-works), [agent loop do Agent SDK](https://code.claude.com/docs/en/agent-sdk/agent-loop). O desenho interno do `queryLoop` (shapers, permission gate, MCP em vários escopos) está descrito no preprint [Dive into Claude Code](https://arxiv.org/abs/2604.14228v3).
- Codex: [Unrolling the Codex agent loop](https://openai.com/index/unrolling-the-codex-agent-loop/), [Unlocking the Codex harness](https://openai.com/index/unlocking-the-codex-harness/), [Inside the Codex sandbox](https://openai.com/index/inside-the-codex-sandbox/), [App Server](https://learn.chatgpt.com/docs/app-server).
- OpenCode: [Providers](https://opencode.ai/docs/providers/), [MCP servers](https://opencode.ai/docs/mcp-servers/), [Ollama](https://docs.ollama.com/integrations/opencode). A leitura do código (loop legado versus V2, quatro eixos do `packages/llm`, teto de saída de tool) segue a análise do commit `beaaa174` / pacote 1.17.11 em [MartianLee, 29 jun 2026](https://martianlee.github.io/posts/2026-06-29-opencode-architecture). Onde o post e a doc discordam, a doc manda.
- LangChain / LangGraph: [Workflows and agents](https://docs.langchain.com/oss/python/langgraph/workflows-agents), [Graph API](https://docs.langchain.com/oss/python/langgraph/graph-api), [Checkpointers](https://docs.langchain.com/oss/python/langgraph/checkpointers), [`create_agent`](https://reference.langchain.com/python/langchain/agents/create_agent).
- IronClaw: [repositório](https://github.com/nearai/ironclaw/), `agentic_loop.rs` e o sandbox WASM em docs.rs (`LoopDelegate`, lanes WASM / sandbox / MCP).
- PicoClaw: [repositório](https://github.com/sipeed/picoclaw/) (providers, `model_list`, MCP stdio). O `AgentLoop` e o `mcp.Manager` estão descritos na DeepWiki do projeto; tratar detalhe de arquivo como secundário frente ao README.
- MCP: [especificação 2025-11-25](https://modelcontextprotocol.io/specification/2025-11-25), [transports](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports), [tools](https://modelcontextprotocol.io/specification/2025-11-25/server/tools).
- Ollama: [context length](https://docs.ollama.com/context-length), [`/api/ps`](https://docs.ollama.com/api/ps), [`/api/show`](https://docs.ollama.com/api-reference/show-model-details).
- GGUF in-process: `llama_model_load_from_file` em [`llama.h`](https://github.com/ggml-org/llama.cpp/blob/master/include/llama.h) (não há carga por buffer na API estável; ver a discussão [llama.cpp #10990](https://github.com/ggml-org/llama.cpp/discussions/10990)). Bindings de referência: [`llama-cpp-2`](https://docs.rs/llama-cpp-2/latest/llama_cpp_2/).
- Doido: `doido-jobs` (`WorkerEngine`, `commands::worker::run`) e o despacho `Commands::Worker` em `doido/src/cli.rs`.
