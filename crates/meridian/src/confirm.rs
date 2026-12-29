//! `meridian-next config confirm`: whoever is at the terminal looks at what counts of a project's files, also at what they answered before.

use crate::client::{Client, unexpected};
use crate::review::{Answers, ask, shown, visible};
use meridian::config::load::EnvStanding;
use meridian::git::PROJECT_FILE;
use meridian::plain::aside;
use meridian::wire::{ClientRequest, ClientResponse, ProjectReview, refusal};
use std::io;
use std::path::PathBuf;

pub async fn confirm(client: &Client, directory: PathBuf) -> io::Result<String> {
    loop {
        let request = ClientRequest::ConfigReview {
            project_root: Some(directory.clone()),
        };
        let review = match client.ask(request).await? {
            ClientResponse::ConfigReview(review) => review,
            other => return Err(unexpected(&other)),
        };
        let root = shown(&review.project_root);
        if !client.asks_person {
            return without_a_person(&review, &root);
        }
        if review.changed.is_empty() && review.env.is_none() {
            return Ok(format!("There is nothing to confirm in {root}."));
        }
        let answers = ask(&review)?;
        if client.keep(answers.to(review)).await? {
            return Ok(said(&answers));
        }
        aside("The files have changed since they were shown. This is what they say now.\n");
    }
}

fn without_a_person(review: &ProjectReview, root: &str) -> io::Result<String> {
    let mut names: Vec<_> = review.changed.iter().map(|it| visible(&it.name)).collect();
    let env = review.env.as_ref();
    let open = env.filter(|it| it.standing == EnvStanding::Unanswered);
    let variables = open.into_iter().flat_map(|it| &it.variables);
    names.extend(variables.map(|it| format!("`[env] {}` in {PROJECT_FILE}", visible(&it.name))));
    if names.is_empty() {
        return Ok(format!("There is nothing left to confirm in {root}."));
    }
    let message = format!(
        "a person has to look at this, at a terminal and without --json: {}. Run `meridian-next config confirm` in {root} there",
        names.join(", ")
    );
    Err(refusal(message, Some("not_confirmed".to_owned())))
}

fn said(answers: &Answers) -> String {
    let changed = answers.changed.map(|it| match it {
        true => "What changed is confirmed.",
        false => "What changed isn't confirmed, so no agent starts by its profile here.",
    });
    let env = answers.env.map(|it| match it {
        true => "The variables count for every agent that starts in this project, until one of them changes.",
        false => "Agents start without the variables. You are asked again when one of them changes.",
    });
    let lines: Vec<_> = changed.into_iter().chain(env).collect();
    lines.join("\n")
}
