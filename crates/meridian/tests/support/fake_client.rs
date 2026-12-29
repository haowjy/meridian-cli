//! What runs beside the fake TUI as its child, as a CLI's hooks and plugins do: it asks the daemon in the name of one
//! of the TUI's conversations.

use meridian::limits::{Claim, Origin, TOKEN_VARIABLE};
use meridian::transport::{ClientStream, Connection, HOME_VARIABLE, Home};
use meridian::wire::{ClientRequest, Opening};
use meridian_engine::adapter::HarnessKind;
use serde_json::Value;
use std::io::stdin;
use tokio::sync::mpsc::unbounded_channel;

fn in_runtime<T>(what: impl Future<Output = T>) -> T {
    let mut runtime = tokio::runtime::Builder::new_current_thread();
    let runtime = runtime.enable_all().build();
    runtime.expect("a runtime").block_on(what)
}

async fn asking(session: &str, request: &str) -> Connection<ClientStream> {
    let home = std::env::var_os(HOME_VARIABLE).expect("a chat's TUI knows it");
    let home = Home::open(home.as_ref()).expect("the home");
    let token = std::env::var(TOKEN_VARIABLE).expect("a chat's TUI has one");
    let origin = Origin {
        claim: Claim::Token(token),
        conversations: vec![(HarnessKind::Fake, session.to_owned())],
        tool_use_id: None,
        from_mcp: false,
    };
    let request: ClientRequest = serde_json::from_str(request).expect("a request");
    let mut daemon = home.connect().await.expect("a daemon");
    let opening = Opening::client(origin, None, request);
    daemon.send(&opening).await.expect("the daemon reads this");
    daemon
}

/// Prints the answer.
pub fn ask(session: &str, request: &str) {
    let answer: Option<Value> = in_runtime(async {
        let mut daemon = asking(session, request).await;
        daemon.receive().await.expect("an answer")
    });
    println!("{}", answer.expect("an answer"));
}

/// Stays with the chat: what it reads goes to the daemon as it is, and it prints what comes back. Ends with either side.
pub fn follow(session: &str) {
    let (sender, mut words) = unbounded_channel::<String>();
    std::thread::spawn(move || {
        for word in stdin().lines() {
            let _ = sender.send(word.expect("text"));
        }
    });
    in_runtime(async {
        let mut daemon = asking(session, r#"{"op":"chat.follow"}"#).await;
        loop {
            tokio::select! {
                word = words.recv() => match word {
                    Some(word) => {
                        let word: Value = serde_json::from_str(&word).expect("JSON");
                        daemon.send(&word).await.expect("the daemon reads this");
                    }
                    None => return,
                },
                answer = daemon.receive::<Value>() => match answer {
                    Ok(Some(answer)) => println!("client: {answer}"),
                    _ => return println!("client: \"gone\""),
                },
            }
        }
    });
}
