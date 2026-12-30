//! `meridian-next config confirm`: whoever is at the terminal looks at what counts of a project's files, also at what they answered before.

use crate::client::{Client, unexpected};
use crate::review::{shown, visible};
use meridian::wire::{ClientRequest, ClientResponse, Part, PartReview, ProjectReview, refusal};
use std::io;
use std::path::{Path, PathBuf};

pub async fn confirm(client: &Client, directory: PathBuf) -> io::Result<String> {
    let review = look(client, &directory).await?;
    let here = shown(&directory);
    if !client.asks_person {
        return without_a_person(&review, &here);
    }
    let mut said = Vec::new();
    for part in review.parts {
        let kind = part.part();
        let mut next = Some(part);
        while let Some(part) = next.take() {
            match client.settle(&part).await? {
                Some(counts) => said.push(outcome(kind, counts)),
                None => {
                    // Its place may be another one by now, further in.
                    let now = look(client, &directory).await?;
                    next = now.parts.into_iter().find(|it| it.part() == kind);
                }
            }
        }
    }
    Ok(match said.is_empty() {
        true => format!("There is nothing to confirm in {here}."),
        false => said.join("\n"),
    })
}

async fn look(client: &Client, directory: &Path) -> io::Result<ProjectReview> {
    let project_root = Some(directory.to_owned());
    match client
        .ask(ClientRequest::ConfigReview { project_root })
        .await?
    {
        ClientResponse::ConfigReview(review) => Ok(review),
        other => Err(unexpected(&other)),
    }
}

fn without_a_person(review: &ProjectReview, here: &str) -> io::Result<String> {
    let names = review.parts.iter().flat_map(PartReview::open);
    let names: Vec<_> = names.map(|it| visible(&it)).collect();
    if names.is_empty() {
        return Ok(format!("There is nothing left to confirm in {here}."));
    }
    let message = format!(
        "a person has to look at this, at a terminal and without --json: {}. Run `meridian-next config confirm` in {here} there",
        names.join(", ")
    );
    Err(refusal(message, Some("not_confirmed".to_owned())))
}

fn outcome(part: Part, counts: bool) -> &'static str {
    match (part, counts) {
        (Part::Mars, true) => "What agents are held to here is confirmed.",
        (Part::Mars, false) => {
            "That isn't confirmed, so no agent starts by its profile or with --skills here."
        }
        (Part::Id, true) => "The project's ID is confirmed.",
        (Part::Id, false) => {
            "The project's ID isn't confirmed, so no sandboxed agent starts anything on another machine from here, and no other machine \
             starts anything here by it. You are asked again when you start something there."
        }
        (Part::Env, true) => {
            "The variables count for every agent that starts in this project, until one of them changes."
        }
        (Part::Env, false) => {
            "Agents start without the variables. You are asked again when one of them changes."
        }
    }
}
