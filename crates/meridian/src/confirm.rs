//! `meridian-next config confirm`: whoever is at the terminal looks at what their project sets for every agent, also at what they answered for
//! before.

use crate::client::{Client, unexpected};
use crate::review::{shown, visible};
use meridian::wire::{ClientRequest, ClientResponse, EnvReview, refusal};
use std::io;
use std::path::{Path, PathBuf};

pub async fn confirm(client: &Client, directory: PathBuf) -> io::Result<String> {
    let here = shown(&directory);
    let mut review = look(client, &directory).await?;
    if !client.asks_person {
        return without_a_person(review, &here);
    }
    while let Some(env) = review {
        match client.settle(&env).await? {
            Some(true) => {
                return Ok("They count for every agent that starts in this project, until one of them changes.".to_owned());
            }
            Some(false) => {
                return Ok(
                    "Agents start without them. You are asked again when one of them changes."
                        .to_owned(),
                );
            }
            None => review = look(client, &directory).await?,
        }
    }
    Ok(format!("There is nothing to confirm in {here}."))
}

async fn look(client: &Client, directory: &Path) -> io::Result<Option<EnvReview>> {
    let project_root = Some(directory.to_owned());
    match client
        .ask(ClientRequest::ConfigReview { project_root })
        .await?
    {
        ClientResponse::ConfigReview(review) => Ok(review),
        other => Err(unexpected(&other)),
    }
}

fn without_a_person(review: Option<EnvReview>, here: &str) -> io::Result<String> {
    let names = review.map_or(Vec::new(), |it| it.open());
    let names: Vec<_> = names.iter().map(|it| visible(it)).collect();
    if names.is_empty() {
        return Ok(format!("There is nothing left to confirm in {here}."));
    }
    let message = format!(
        "a person has to look at this, at a terminal and without --json: {}. Run `meridian-next config confirm` in {here} there",
        names.join(", ")
    );
    Err(refusal(message, "not_confirmed".to_owned()))
}
