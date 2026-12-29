//! What runs beside the fake TUI as its child, as a CLI's hooks and plugins do: it asks the daemon in the name of one
//! of the TUI's conversations.

use meridian::limits::{Claim, Origin, TOKEN_VARIABLE};
use meridian::transport::{ClientStream, Connection, HOME_VARIABLE, Home};
use meridian::wire::{ClientRequest, Opening};
use meridian_engine::adapter::HarnessKind;
use serde_json::Value;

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
    let mut runtime = tokio::runtime::Builder::new_current_thread();
    let runtime = runtime.enable_all().build().expect("a runtime");
    let answer: Option<Value> = runtime.block_on(async {
        let mut daemon = asking(session, request).await;
        daemon.receive().await.expect("an answer")
    });
    println!("{}", answer.expect("an answer"));
}
