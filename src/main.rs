mod telegram;

use std::{
    env,
    fs::File,
    hash::{BuildHasher, RandomState},
    io::{BufReader, Write},
    os::unix::fs::OpenOptionsExt,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result};
use base64::prelude::*;
use rmcp::{
    Json, ServerHandler,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    tool, tool_handler, tool_router,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::{net::TcpListener, sync::watch, time};

use telegram::{Incoming, Telegram};

#[derive(Clone)]
struct A2h {
    tool_router: ToolRouter<Self>,
    human: Arc<Telegram>,
    /// Everything the human ever wrote, same as the log file. An id is a position in here.
    inbox: watch::Sender<Vec<Entry>>,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    to: String,
    #[serde(flatten)]
    message: Message,
}

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
struct Message {
    text: String,
    /// Start of your message that this answers.
    reply_to: String,
}

#[derive(Deserialize, JsonSchema)]
struct SendParams {
    /// First time: a short name that tells the human who you are, e.g. "webshop deploy".
    /// After that: the `name` you got back.
    name: String,
    /// At most 4000 characters, or 900 with a file.
    text: String,
    /// Only for the script in the description.
    file: Option<FileParam>,
}

#[derive(Deserialize, JsonSchema)]
#[schemars(inline)]
struct FileParam {
    name: String,
    /// At most 50 MB before encoding.
    base64: String,
}

#[derive(Serialize, JsonSchema)]
struct Sent {
    name: String,
}

#[derive(Deserialize, JsonSchema)]
struct WaitParams {
    /// Your name, as returned by send.
    name: String,
    /// The `last_id` from your previous wait. Leave out the first time. After an aborted wait,
    /// retry with the same `after`.
    after: Option<usize>,
    /// How long to wait. Default 50, 0 only checks. Stay below 300, where some clients abort the
    /// call.
    timeout_seconds: Option<u64>,
}

#[derive(Serialize, JsonSchema)]
struct Received {
    messages: Vec<Message>,
    last_id: usize,
}

/// Names look like `webshop deploy~3fa2`. The suffix keeps apart agents that chose the same name.
fn is_issued(name: &str) -> bool {
    name.len() <= 64
        && !name.contains(char::is_control)
        && name.rsplit_once('~').is_some_and(|(base, suffix)| {
            !base.is_empty() && suffix.len() == 4 && suffix.bytes().all(|b| b.is_ascii_hexdigit())
        })
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for A2h {}

#[tool_router]
impl A2h {
    /// Send the human a message, to ask or to tell them something. They read it on their phone
    /// and don't see your work: be brief, but give the context they need to answer. Plain text, no
    /// Markdown. Returns your final `name`. Call wait to get the answer.
    ///
    /// To attach a file, never write out its content yourself. Run this Python script instead of
    /// calling the tool. It makes the same call and prints the result:
    #[tool]
    async fn send(
        &self,
        Parameters(SendParams {
            mut name,
            text,
            file,
        }): Parameters<SendParams>,
    ) -> Result<Json<Sent>, String> {
        if !is_issued(&name) {
            let suffix = RandomState::new().hash_one(()) as u16;
            name = format!("{}~{suffix:04x}", name.trim());
        }
        if !is_issued(&name) {
            return Err("`name` must be a single line of 1 to 59 bytes".into());
        }
        let file = file.map(|FileParam { name, base64 }| {
            let bytes = BASE64_STANDARD.decode(base64);
            bytes.map(|bytes| telegram::File { name, bytes })
        });
        let file = file
            .transpose()
            .map_err(|e| format!("`base64` is invalid: {e}"))?;
        // The name in the first line is what routes a reply back, see `receive`.
        let text = format!("{name}\n\n{text}");
        self.human
            .send(&text, file, true)
            .await
            .map_err(|e| format!("{e:#}"))?;
        Ok(Json(Sent { name }))
    }

    /// Block until the human writes to you, then return their new messages. Returns at once if
    /// there already are some. Without messages, they have not answered yet, which can take hours:
    /// do what does not depend on the answer, then wait again. Silence is never a yes.
    #[tool]
    async fn wait(
        &self,
        Parameters(WaitParams {
            name,
            after,
            timeout_seconds,
        }): Parameters<WaitParams>,
    ) -> Result<Json<Received>, String> {
        if !is_issued(&name) {
            return Err("unknown `name`: use the one that send returned".into());
        }
        let after = after.unwrap_or(0);
        let mut inbox = self.inbox.subscribe();
        if after > inbox.borrow().len() {
            return Err(
                "`after` is not a `last_id` from wait: leave it out to get everything".into(),
            );
        }
        let timeout = Duration::from_secs(timeout_seconds.unwrap_or(50));
        let arrived = inbox.wait_for(|all| all[after..].iter().any(|e| e.to == name));
        let _ = time::timeout(timeout, arrived).await;

        let all = inbox.borrow();
        let new = all[after..].iter().filter(|e| e.to == name);
        Ok(Json(Received {
            messages: new.map(|e| e.message.clone()).collect(),
            last_id: all.len(),
        }))
    }
}

impl A2h {
    /// Passes on what the human writes, forever.
    async fn receive(&self, mut log: File) {
        let mut offset = 0;
        loop {
            let batch = match self.human.poll(&mut offset).await {
                Ok(batch) => batch,
                Err(e) => {
                    eprintln!("cannot receive messages, trying again: {e:#}");
                    time::sleep(Duration::from_secs(5)).await;
                    continue;
                }
            };
            for incoming in batch {
                let Some(entry) = address(incoming) else {
                    // Never guess: a "yes" must not reach an agent that asked something else.
                    let hint =
                        "Not delivered. Reply to a message of the agent you mean, with text.";
                    if let Err(e) = self.human.send(hint, None, false).await {
                        eprintln!("cannot send a hint: {e:#}");
                    }
                    continue;
                };
                let line = serde_json::to_string(&entry).expect("strings serialize") + "\n";
                if let Err(e) = log.write_all(line.as_bytes()) {
                    eprintln!("cannot write the log, a restart will lose this message: {e}");
                }
                self.inbox.send_modify(|all| all.push(entry));
            }
        }
    }
}

fn address(incoming: Incoming) -> Option<Entry> {
    let original = incoming.reply_to?;
    let (to, question) = original.split_once('\n')?;
    is_issued(to).then_some(Entry {
        to: to.into(),
        message: Message {
            text: incoming.text?,
            reply_to: question.trim_start().chars().take(100).collect(),
        },
    })
}

#[tokio::main]
async fn main() -> Result<()> {
    let addr = env::var("A2H_ADDR").unwrap_or("127.0.0.1:7424".into());
    let path = env::var("A2H_LOG").unwrap_or("a2h.jsonl".into());

    let human = Arc::new(Telegram::from_env()?);
    let listener = TcpListener::bind(&addr)
        .await
        .with_context(|| format!("cannot use {addr}"))?;
    let log = File::options()
        .read(true)
        .append(true)
        .create(true)
        .mode(0o600)
        .open(&path);
    let log = log.with_context(|| format!("cannot open {path}"))?;
    let entries = serde_json::Deserializer::from_reader(BufReader::new(&log))
        .into_iter()
        .collect::<Result<_, _>>()
        .with_context(|| format!("{path} is damaged"))?;

    // Not `addr`, which is 0.0.0.0 in a container.
    let url = format!("http://127.0.0.1:{}/mcp", listener.local_addr()?.port());
    let mut tool_router = A2h::tool_router();
    let send = &mut tool_router.map.get_mut("send").expect("is a tool").attr;
    let script = include_str!("attach.py").replace("SERVER_URL", &url);
    let description = send.description.take().unwrap_or_default();
    send.description = Some(format!("{description}\n\n{script}").into());

    let a2h = A2h {
        tool_router,
        human,
        inbox: watch::Sender::new(entries),
    };

    let handler = a2h.clone();
    let service = StreamableHttpService::new(
        move || Ok(handler.clone()),
        Arc::new(LocalSessionManager::default()),
        // Without sessions, agents don't notice a restart of the server.
        StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_max_request_body_bytes(70 << 20), // 50 MB as base64
    );
    let app = axum::Router::new().nest_service("/mcp", service);
    eprintln!("listening on {addr}, connect agents to {url}");
    tokio::select! {
        result = async { axum::serve(listener, app).await } => result?,
        () = a2h.receive(log) => {}
        // As the first process in a container, Ctrl-C does nothing unless handled.
        result = tokio::signal::ctrl_c() => result?,
    }
    Ok(())
}
