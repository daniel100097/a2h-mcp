<img src="assets/logo.svg" width="64" height="64" alt="a2h-mcp logo">

# a2h-mcp

Lets agents message you on Telegram, and you answer them. Two tools:

- `send` sends you a message, with a file of up to 50 MB if needed. The agent gets back a unique name, like `webshop deploy~3fa2`.
- `wait` blocks until you answer that agent.

To answer, **reply** to a message of the agent. Telegram opens the reply field for the latest
message on its own. A message that is not a reply goes to nobody, and the bot tells you so. You
can only answer with text, and edits are ignored.

Agents attach files with a short Python script from the description of `send`, so the content does
not pass through the model. The script calls the server directly, so it has to run on the same
machine.

## Setup

1. Create a bot with [@BotFather](https://t.me/BotFather) and copy its token.
2. Start the server with chat id 0, and write anything to your bot. The server prints
   `ignored a message from chat 123456789`: that is your chat id.
3. Start it again with that id (`docker rm -f a2h` first). All other chats are ignored.

```bash
docker run -d --name a2h --restart unless-stopped -p 127.0.0.1:7424:7424 -v a2h:/home/nonroot \
  -e TELEGRAM_BOT_TOKEN=... -e TELEGRAM_CHAT_ID=0 ghcr.io/daniel100097/a2h-mcp
docker logs a2h
claude mcp add --transport http a2h http://127.0.0.1:7424/mcp
```

Without Docker, set the same variables and use `cargo run --release`.

Run one server for all agents: Telegram only lets one process receive the messages of a bot.

| Variable | Default | |
| --- | --- | --- |
| `TELEGRAM_BOT_TOKEN` | | |
| `TELEGRAM_CHAT_ID` | | A group works too, then all its members can answer. |
| `TELEGRAM_API_URL` | `https://api.telegram.org` | |
| `A2H_ADDR` | `127.0.0.1:7424` | There is no authentication, so keep it on localhost. The image uses `0.0.0.0:7424`: publish that port on `127.0.0.1` only. |
| `A2H_LOG` | `a2h.jsonl` | Your answers, so that they survive a restart. |

## Other providers

`src/telegram.rs` is all that knows about Telegram. Another provider needs the same two functions,
`send` and `poll`, and has to return the text of the message you replied to: its first line is the
name of the agent.
