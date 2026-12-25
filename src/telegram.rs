use std::{env, time::Duration};

use anyhow::{Context, Result, anyhow};
use reqwest::{
    RequestBuilder,
    multipart::{Form, Part},
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

/// Everything the rest of the server knows about a provider: `send`, `poll`, this and `File`.
pub struct Incoming {
    /// None if it was a photo, a voice message, ...
    pub text: Option<String>,
    /// Full text of the message that the human replied to.
    pub reply_to: Option<String>,
}

pub struct File {
    pub name: String,
    pub bytes: Vec<u8>,
}

pub struct Telegram {
    http: reqwest::Client,
    url: String,
    chat: i64,
}

#[derive(Deserialize)]
struct Update {
    update_id: i64,
    message: Option<Message>,
}

#[derive(Deserialize)]
struct Message {
    chat: Chat,
    text: Option<String>,
    /// What a message with a file has instead of `text`.
    caption: Option<String>,
    reply_to_message: Option<Box<Message>>,
}

#[derive(Deserialize)]
struct Chat {
    id: i64,
}

impl Telegram {
    pub fn from_env() -> Result<Self> {
        let token = env::var("TELEGRAM_BOT_TOKEN").context("TELEGRAM_BOT_TOKEN is not set")?;
        let api = env::var("TELEGRAM_API_URL").unwrap_or("https://api.telegram.org".into());
        Ok(Self {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(60))
                .build()?,
            url: format!("{api}/bot{token}"),
            chat: env::var("TELEGRAM_CHAT_ID")
                .context("TELEGRAM_CHAT_ID is not set. Set it to 0 to find yours, see README")?
                .parse()
                .context("TELEGRAM_CHAT_ID is not a number")?,
        })
    }

    /// `ask` opens the reply field on the human's side, so that they don't have to pick the message.
    pub async fn send(&self, text: &str, file: Option<File>, ask: bool) -> Result<()> {
        let mut form = Form::new().text("chat_id", self.chat.to_string());
        if ask {
            form = form.text("reply_markup", r#"{"force_reply":true}"#);
        }
        let text = text.to_owned();
        let request = match file {
            None => self.post("sendMessage").multipart(form.text("text", text)),
            Some(File { name, bytes }) => {
                let form = form
                    .text("caption", text)
                    .part("document", Part::bytes(bytes).file_name(name));
                self.post("sendDocument")
                    .multipart(form)
                    .timeout(Duration::from_secs(600))
            }
        };
        self.call::<Value>(request).await?;
        Ok(())
    }

    /// Blocks until something arrives, up to 50 seconds. Telegram forgets a batch once the next
    /// poll passes the increased `offset`.
    pub async fn poll(&self, offset: &mut i64) -> Result<Vec<Incoming>> {
        let body = json!({ "offset": *offset, "timeout": 50, "allowed_updates": ["message"] });
        let mut incoming = vec![];
        for update in self
            .call::<Vec<Update>>(self.post("getUpdates").json(&body))
            .await?
        {
            *offset = update.update_id + 1;
            let Some(message) = update.message else {
                continue;
            };
            // Anyone on Telegram can write to the bot.
            if message.chat.id != self.chat {
                eprintln!("ignored a message from chat {}", message.chat.id);
                continue;
            }
            incoming.push(Incoming {
                text: message.text,
                reply_to: message.reply_to_message.and_then(|m| m.text.or(m.caption)),
            });
        }
        Ok(incoming)
    }

    fn post(&self, method: &str) -> RequestBuilder {
        self.http.post(format!("{}/{method}", self.url))
    }

    async fn call<T: DeserializeOwned>(&self, request: RequestBuilder) -> Result<T> {
        #[derive(Deserialize)]
        struct Reply<T> {
            result: Option<T>,
            description: Option<String>,
        }
        let reply: Reply<T> = async { request.send().await?.json().await }
            .await
            .map_err(|e: reqwest::Error| e.without_url())?; // the URL contains the token
        reply
            .result
            .ok_or_else(|| anyhow!("Telegram: {}", reply.description.unwrap_or_default()))
    }
}
