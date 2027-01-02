//! `skills`. The texts are in the program (`skills.rs`), so this asks nobody.

use super::args::Args;
use super::{Action, Common, DONE, Entry, Reply, action};
use crate::client::program;
use meridian::skills::SKILLS;
use serde_json::json;

pub const COMMANDS: &[Entry] = &[Entry {
    name: "skills",
    summary: "print Meridian's own guides for agents",
    usage: "\
usage:
  meridian-next skills [list]
  meridian-next skills <name> [<file>]

  Guides that come with Meridian, for agents: what each is for, or the text of one. <file> is one that the text names, such as
  `resources/agents.md`. The skills of your project are Mars's: `meridian-next mars skills list`.",
    parse,
}];

fn parse(args: Args, _: &mut Common) -> Result<Action, String> {
    let words = args.words()?;
    let words: Vec<_> = words.iter().map(String::as_str).collect();
    let (name, file) = match words[..] {
        [] | ["list"] => {
            return Ok(action(async |_, json| {
                Ok(Reply::new(list(json), json, DONE))
            }));
        }
        [name] => (name, None),
        [name, file] => (name, Some(file)),
        _ => return Err("expected one name, and at most one file of it".to_owned()),
    };
    let text = text(name, file)?;
    let name = name.to_owned();
    Ok(action(async move |_, json| {
        let text = match json {
            true => json!({ "name": name, "content": text }).to_string(),
            false => text.to_owned(),
        };
        Ok(Reply::new(text, json, DONE))
    }))
}

fn list(json: bool) -> String {
    if json {
        let all = SKILLS.iter();
        let all: Vec<_> = all
            .map(|it| json!({ "name": it.name, "description": it.when }))
            .collect();
        return json!(all).to_string();
    }
    let each = SKILLS.iter().map(|it| format!("{}: {}", it.name, it.when));
    let each: Vec<_> = each.collect();
    format!(
        "{}\n\nRead one: {} skills <name>",
        each.join("\n"),
        program()
    )
}

fn text(name: &str, file: Option<&str>) -> Result<&'static str, String> {
    let all = SKILLS.iter().map(|it| it.name).collect::<Vec<_>>();
    let skill = SKILLS.iter().find(|it| it.name == name);
    let skill =
        skill.ok_or_else(|| format!("there is no guide {name:?}, only {}", all.join(", ")))?;
    let Some(file) = file else {
        return Ok(skill.files[0].1);
    };
    let found = skill.files.iter().find(|(path, _)| *path == file);
    found.map(|(_, text)| *text).ok_or_else(|| {
        let all: Vec<_> = skill.files.iter().map(|(path, _)| *path).collect();
        format!("{name} has no file {file:?}, only {}", all.join(", "))
    })
}

#[cfg(test)]
mod tests {
    use super::SKILLS;
    use crate::command::named;

    /// No compiler sees these, and an agent runs what it reads there.
    #[test]
    fn each_command_in_a_guide_is_one_of_ours_with_its_options() {
        let files = SKILLS.iter().flat_map(|it| it.files);
        let texts: Vec<_> = files
            .map(|(_, text)| text.replace("__meridian", ""))
            .collect();
        // A command may go on in the next line.
        let after = texts.iter().flat_map(|it| it.split("meridian ").skip(1));
        let mut seen = 0;
        for after in after {
            let command = after.split(['`', '#']).next().unwrap_or_default();
            let words: Vec<_> = command.split_whitespace().map(str::to_owned).collect();
            // These aren't in the table: a chat, which begins with an option, and two whose arguments are read elsewhere.
            if words[0].starts_with('-') || matches!(words[0].as_str(), "mars" | "attach") {
                continue;
            }
            let found = named(&words).unwrap_or_else(|| panic!("there is no `{command}`"));
            seen += 1;
            let rest = words[found.name.split(' ').count()..].iter();
            if found.name == "spawn" {
                let next = rest.clone().next();
                let is_option = next.is_none_or(|it| it.starts_with('-'));
                assert!(is_option, "there is no `{command}`");
            }
            let mut options = rest.filter(|it| {
                it.starts_with('-') && !matches!(it.as_str(), "--json" | "-h" | "--help")
            });
            let unknown = options.find(|it| !found.usage.contains(*it));
            assert_eq!(unknown, None, "{command}");
        }
        assert!(seen > 20, "{seen}");
    }
}
