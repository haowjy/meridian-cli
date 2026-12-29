//! `meridian-next chat-bridge`: what Meridian's plugin in a person's chat starts to reach the daemon, as a plugin of
//! Claude's has no sockets. It carries lines both ways and knows nothing of what they mean (`daemon/chats.rs` and
//! the engine's `clients/chat.ts` do), except that after a refusal there is no use in coming back.
//!
//! **It ends when its input does**, whatever it is at, so it never outlives the CLI. The token is in its environment, and
//! nothing that it prints names it.

use crate::client::Client;
use meridian::transport::{ClientStream, Connection, random_id};
use meridian::wire::{ClientRequest, Refusal};
use serde_json::{Value, json};
use std::io::{self, Write};
use std::process::ExitCode;
use std::time::Duration;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::time::{sleep, timeout};

/// After one that lost its daemon or found none. Finding none takes seconds by itself.
const PAUSE: Duration = Duration::from_millis(250);
const LONGEST_PAUSE: Duration = Duration::from_secs(60);
/// A daemon that hangs must not keep this from seeing that its input has ended.
const SEND_LIMIT: Duration = Duration::from_secs(5);

pub async fn run() -> io::Result<ExitCode> {
    let (sender, mut words) = unbounded_channel();
    std::thread::spawn(move || {
        for word in io::stdin().lines().map_while(Result::ok) {
            if sender.send(word).is_err() {
                return;
            }
        }
    });
    let client = Client::from_environment()?;
    let mut pause = PAUSE;
    loop {
        // What is said to nobody is lost: the plugin says all that still counts once it hears that somebody is there.
        let connected = tokio::select! {
            connected = follow(&client) => connected,
            () = ended(&mut words) => leave(),
        };
        match connected {
            Ok(daemon) => {
                pause = PAUSE;
                say(&json!({ "bridge": "connected" }));
                if !carry(daemon, &mut words).await {
                    return Ok(ExitCode::SUCCESS);
                }
            }
            Err(error) => {
                let refusal = error.get_ref().and_then(|it| it.downcast_ref::<Refusal>());
                if let Some(Refusal { message, .. }) = refusal {
                    say(&json!({ "answer": "refused", "message": message }));
                    return Ok(ExitCode::SUCCESS);
                }
            }
        }
        tokio::select! {
            () = sleep(pause) => {}
            () = ended(&mut words) => leave(),
        }
        pause = LONGEST_PAUSE.min(pause * 2);
    }
}

async fn follow(client: &Client) -> io::Result<Connection<ClientStream>> {
    let (_, daemon) = client
        .ask_and_stay(ClientRequest::ChatFollow, &random_id()?)
        .await?;
    Ok(daemon)
}

/// Whether to come back.
async fn carry(
    mut daemon: Connection<ClientStream>,
    words: &mut UnboundedReceiver<String>,
) -> bool {
    loop {
        tokio::select! {
            word = words.recv() => {
                let Some(word) = word else {
                    // Its last words may be what became of an offer.
                    let _ = timeout(SEND_LIMIT, daemon.finish()).await;
                    leave();
                };
                let Ok(word) = serde_json::from_str::<Value>(&word) else {
                    continue;
                };
                if !matches!(timeout(SEND_LIMIT, daemon.send(&word)).await, Ok(Ok(()))) {
                    return true;
                }
            }
            answer = daemon.receive::<Value>() => match answer {
                Ok(Some(answer)) => {
                    say(&answer);
                    if answer["answer"] == "refused" {
                        return false;
                    }
                }
                Ok(None) | Err(_) => return true,
            },
        }
    }
}

/// Returns once the input has ended.
async fn ended(words: &mut UnboundedReceiver<String>) {
    while words.recv().await.is_some() {}
}

fn say(line: &Value) {
    let mut out = io::stdout().lock();
    if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
        leave();
    }
}

/// At once: the runtime would first wait for a daemon that is just being started.
fn leave() -> ! {
    std::process::exit(0)
}
