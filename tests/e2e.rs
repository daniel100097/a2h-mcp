//! Runs the real binary against a fake Telegram.

use std::{
    process::{Child, Command},
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, FromRequest, Multipart, Path, Request},
    routing::post,
};
use serde_json::{Value, json};
use tokio::{net::TcpListener, time::sleep};

const HUMAN: i64 = 42;

/// What the bot sent, and what it can receive.
#[derive(Clone, Default)]
struct Fake {
    sent: Arc<Mutex<Vec<Value>>>,
    files: Arc<Mutex<Vec<Bytes>>>,
    updates: Arc<Mutex<Vec<Value>>>,
}

impl Fake {
    async fn start(&self) -> String {
        let fake = self.clone();
        let handler = move |Path(method): Path<String>, request: Request| async move {
            if method != "getUpdates" {
                let mut form = Multipart::from_request(request, &()).await.unwrap();
                let mut body = json!({ "method": method });
                while let Some(field) = form.next_field().await.unwrap() {
                    let key = field.name().unwrap().to_owned();
                    body[key] = if let Some(name) = field.file_name().map(str::to_owned) {
                        let bytes = field.bytes().await.unwrap();
                        fake.files.lock().unwrap().push(bytes);
                        name.into()
                    } else {
                        field.text().await.unwrap().into()
                    };
                }
                fake.sent.lock().unwrap().push(body);
                return Json(json!({ "ok": true, "result": {} }));
            }
            let body = Json::<Value>::from_request(request, &()).await.unwrap();
            sleep(Duration::from_millis(20)).await;
            let mut updates = fake.updates.lock().unwrap().clone();
            updates.retain(|u| u["update_id"].as_i64() >= body["offset"].as_i64());
            Json(json!({ "ok": true, "result": updates }))
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .route("/botSECRET/{method}", post(handler))
            .layer(DefaultBodyLimit::disable());
        tokio::spawn(async { axum::serve(listener, app).await });
        url
    }

    fn write(&self, chat: i64, text: Option<&str>, reply_to: Option<&Value>) {
        let mut updates = self.updates.lock().unwrap();
        let mut message = json!({ "chat": { "id": chat } });
        if let Some(text) = text {
            message["text"] = text.into();
        }
        if let Some(sent) = reply_to {
            message["reply_to_message"] =
                json!({ "chat": { "id": chat }, "text": sent["text"], "caption": sent["caption"] });
        }
        let id = updates.len() + 1;
        updates.push(json!({ "update_id": id, "message": message }));
    }

    fn sent(&self) -> Vec<Value> {
        self.sent.lock().unwrap().clone()
    }
}

struct Server {
    process: Child,
    url: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Server {
    async fn start(telegram: &str, log: &str) -> Self {
        let free = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap()
            .local_addr()
            .unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_a2h-mcp"));
        command
            .env("TELEGRAM_API_URL", telegram)
            .env("TELEGRAM_BOT_TOKEN", "SECRET")
            .env("TELEGRAM_CHAT_ID", HUMAN.to_string())
            .env("A2H_ADDR", free.to_string())
            .env("A2H_LOG", log);
        let server = Self {
            process: command.spawn().unwrap(),
            url: format!("http://{free}/mcp"),
        };
        for _ in 0..250 {
            if tokio::net::TcpStream::connect(free).await.is_ok() {
                return server;
            }
            sleep(Duration::from_millis(20)).await;
        }
        panic!("the server did not start");
    }

    async fn rpc(&self, method: &str, params: Value) -> Value {
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        let request = reqwest::Client::new()
            .post(&self.url)
            .header("Accept", "application/json, text/event-stream")
            .json(&body);
        let reply = request.send().await.unwrap().text().await.unwrap();
        let data = reply.lines().filter_map(|l| l.strip_prefix("data:"));
        let answer = data
            .filter_map(|d| serde_json::from_str::<Value>(d).ok())
            .next_back();
        answer.unwrap_or_else(|| panic!("no answer in {reply:?}"))["result"].clone()
    }

    async fn call(&self, tool: &str, arguments: Value) -> Result<Value, String> {
        let result = self
            .rpc(
                "tools/call",
                json!({ "name": tool, "arguments": arguments }),
            )
            .await;
        if result["isError"] == true {
            return Err(result["content"][0]["text"].as_str().unwrap().into());
        }
        Ok(result["structuredContent"].clone())
    }

    async fn send(&self, name: &str, text: &str) -> String {
        let sent = self
            .call("send", json!({ "name": name, "text": text }))
            .await
            .unwrap();
        sent["name"].as_str().unwrap().into()
    }
}

fn log(name: &str) -> String {
    let path = format!("{}/{name}.jsonl", env!("CARGO_TARGET_TMPDIR"));
    let _ = std::fs::remove_file(&path);
    path
}

#[tokio::test]
async fn a_reply_reaches_only_the_agent_that_asked() {
    let fake = Fake::default();
    let telegram = fake.start().await;
    let log = log("reply");
    let server = Server::start(&telegram, &log).await;

    let tools = server.rpc("tools/list", json!({})).await;
    let names: Vec<_> = tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| &t["name"])
        .collect();
    assert_eq!(names, ["send", "wait"]);

    let a = server.send("deploy", "Ship it?").await;
    let b = server.send("deploy", "Drop the database?").await;
    assert_ne!(a, b);
    assert_eq!(server.send(&a, "Still there?").await, a);
    let question = fake.sent()[0].clone();
    assert_eq!(question["chat_id"], HUMAN.to_string());
    assert_eq!(question["text"], format!("{a}\n\nShip it?"));

    let answer = async {
        sleep(Duration::from_millis(200)).await; // `wait` is blocking by now
        let question = Some(&question);
        fake.write(666, Some("stranger"), question);
        fake.write(HUMAN, Some("yes, but whom?"), None);
        fake.write(HUMAN, None, question); // a photo
        fake.write(HUMAN, Some("yes"), question);
    };
    let (got, ()) = tokio::join!(server.call("wait", json!({ "name": a })), answer);
    let yes = json!({ "messages": [{ "text": "yes", "reply_to": "Ship it?" }], "last_id": 1 });
    assert_eq!(got.unwrap(), yes);

    let check = |name: &str, after| json!({ "name": name, "after": after, "timeout_seconds": 0 });
    let nothing = json!({ "messages": [], "last_id": 1 });
    assert_eq!(server.call("wait", check(&b, 0)).await.unwrap(), nothing);
    // Two hints to the human, none to the stranger.
    let hints = fake.sent()[3..].to_vec();
    assert_eq!(hints.len(), 2);
    assert!(
        hints
            .iter()
            .all(|h| h["chat_id"] == question["chat_id"] && h.get("reply_markup").is_none())
    );

    drop(server);
    fake.updates.lock().unwrap().clear();
    let server = Server::start(&telegram, &log).await;
    assert_eq!(server.call("wait", check(&a, 0)).await.unwrap(), yes);
    assert_eq!(server.call("wait", check(&a, 1)).await.unwrap(), nothing);
}

/// Runs the script from the tool description, like an agent does.
#[tokio::test]
async fn a_script_attaches_a_file_of_50_mb() {
    let fake = Fake::default();
    let server = Server::start(&fake.start().await, &log("file")).await;
    let path = format!("{}/übersicht \"1\".bin", env!("CARGO_TARGET_TMPDIR"));
    let content: Vec<u8> = (0..50 << 20).map(|i: u32| (i % 251) as u8).collect();
    std::fs::write(&path, &content).unwrap();

    let tools = server.rpc("tools/list", json!({})).await;
    let description = tools["tools"][0]["description"].as_str().unwrap();
    assert!(description.len() < 2000, "Claude Code cuts it off at 2 KB");
    let script = description[description.find("import base64").unwrap()..]
        .replace("YOUR NAME", "report")
        .replace("YOUR TEXT", "Good like this?")
        .replace("\"/path/to/report.pdf\"", &json!(path).to_string());
    let run = move || {
        Command::new("python3")
            .args(["-c", &script])
            .output()
            .unwrap()
    };
    let output = tokio::task::spawn_blocking(run).await.unwrap();
    std::fs::remove_file(&path).unwrap();
    let printed = String::from_utf8(output.stdout).unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let sent = fake.sent()[0].clone();
    assert_eq!(sent["method"], "sendDocument");
    assert_eq!(sent["document"], "übersicht \"1\".bin");
    assert!(fake.files.lock().unwrap()[0] == content);
    let (name, text) = sent["caption"]
        .as_str()
        .unwrap()
        .split_once("\n\n")
        .unwrap();
    assert_eq!(text, "Good like this?");
    assert!(printed.contains(name), "{printed}");

    fake.write(HUMAN, Some("yes"), Some(&sent));
    let got = server.call("wait", json!({ "name": name })).await.unwrap();
    assert_eq!(
        got["messages"][0],
        json!({ "text": "yes", "reply_to": "Good like this?" })
    );
}

#[tokio::test]
async fn mistakes_are_explained_without_the_token() {
    let server = Server::start("http://127.0.0.1:1", &log("mistakes")).await;
    let error = async |tool, arguments| server.call(tool, arguments).await.unwrap_err();

    assert!(
        error("wait", json!({ "name": "deploy" }))
            .await
            .contains("send returned")
    );
    let after = json!({ "name": "deploy~3fa2", "after": 9 });
    assert!(error("wait", after).await.contains("leave it out"));
    assert!(
        error("send", json!({ "name": "a\nb", "text": "" }))
            .await
            .contains("single line")
    );
    let file = json!({ "name": "deploy", "text": "", "file": { "name": "a.txt", "base64": "?" } });
    assert!(error("send", file).await.contains("`base64` is invalid"));
    let unreachable = error("send", json!({ "name": "deploy", "text": "hi" })).await;
    assert!(
        unreachable.contains("error sending request"),
        "{unreachable}"
    );
    assert!(!unreachable.contains("SECRET"), "{unreachable}");
}
