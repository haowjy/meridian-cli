//! Which conversation `agy` shows, told to the daemon by the program that started it: nothing inside `agy` hears of a change.

use super::links::Links;
use crate::client::{Client, unexpected};
use meridian::open_in;
use meridian::shim::client::Client as ChatClient;
use meridian::transport::Home;
use meridian::wire::{ClientRequest, ClientResponse, HeldUp, ShimOf};
use meridian_engine::adapter::{HookedInstructions, agy_tui};
use std::convert::Infallible;
use std::ffi::OsStr;
use std::future::pending;
use std::io;
use std::path::Path;
use std::thread::{sleep, spawn};
use std::time::Duration;
use tokio::sync::watch;

/// How often to look for the first conversation, whose agent may call Meridian a second after it began.
const FIRST_LOOK: Duration = Duration::from_millis(250);
/// The person takes longer than that to write the first prompt after they changed to another one.
const NEXT_LOOK: Duration = Duration::from_secs(1);

impl Links {
    /// Tell the daemon which conversation `agy` shows, for as long as this is polled.
    pub async fn follow(&self, client: &Client, home: Home, chat: ShimOf, agy: u32) -> Infallible {
        // There is nothing to hand over: it says that this chat takes nothing.
        let follower = ChatClient::start(home, chat.clone(), |_, _| ());
        let mut looks = self.look(agy);
        let mut shown = None;
        // It comes again with each look, so one that the daemon doesn't take is told it once more.
        while looks.changed().await.is_ok() {
            let seen = looks.borrow_and_update().clone();
            if let Some(native_id) = seen
                && shown.as_ref() != Some(&native_id)
                && report(client, chat.clone(), native_id.clone())
                    .await
                    .is_ok()
            {
                follower.run(|chat| {
                    chat.switched(native_id.clone());
                    chat.lacks(&native_id, Some(HeldUp::NotWithThisCli));
                });
                shown = Some(native_id);
            }
        }
        // The chat goes on without.
        pending().await
    }

    /// What is on the screen, said at each look. On a thread of its own: a look may take long, or never end
    /// (`platform::open_in`), and nobody may wait for that, least of all the end of the chat.
    fn look(&self, agy: u32) -> watch::Receiver<Option<String>> {
        let (seen, looks) = watch::channel(None);
        let presence = self.persons.join(agy_tui::PRESENCE);
        spawn(move || {
            while !seen.is_closed() {
                let shown = on_screen(agy, &presence);
                let pause = match shown {
                    Some(_) => NEXT_LOOK,
                    None => FIRST_LOOK,
                };
                seen.send_replace(shown);
                sleep(pause);
            }
        });
        looks
    }
}

/// Nobody knows while it holds two, as when it goes from one to the other.
fn on_screen(agy: u32, presence: &Path) -> Option<String> {
    let held = open_in(agy, presence).ok()?;
    let mut held = held
        .iter()
        .filter(|it| it.extension() == Some(OsStr::new("lock")));
    let native_id = held.next()?.file_stem()?.to_str()?;
    held.next().is_none().then(|| native_id.to_owned())
}

async fn report(client: &Client, chat: ShimOf, native_id: String) -> io::Result<()> {
    let report = ClientRequest::ReportConversation {
        native_id,
        shown: true,
        tool_use_id: None,
        // Its rules are those of the launch, in each of them.
        instructions: Some(HookedInstructions::OfTheTui),
        chat: Some(chat),
    };
    match client.ask(report).await? {
        ClientResponse::ConversationReported { .. } => Ok(()),
        other => Err(unexpected(&other)),
    }
}
