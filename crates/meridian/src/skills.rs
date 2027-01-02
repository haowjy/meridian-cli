//! The guides for agents that come with Meridian: what an agent has to know to use a command well, and `-h` has no room for. They are in
//! `crates/meridian/skills/`, as text in the program.

pub struct Skill {
    /// As in Python Meridian, where agents and prompts learned it.
    pub name: &'static str,
    /// Goes on from "Read it ".
    pub when: &'static str,
    /// Only who starts others needs it.
    pub for_leads: bool,
    /// By the path that the text has for it. The first is what the skill says.
    pub files: &'static [(&'static str, &'static str)],
}

macro_rules! files {
    ($skill:literal: $($file:literal),+) => {
        &[$(($file, include_str!(concat!("../skills/", $skill, "/", $file)))),+]
    };
}

/// **A guide names only commands that this program has**, which the test in `command/skills.rs` checks.
pub const SKILLS: &[Skill] = &[
    Skill {
        name: "escalation__meridian",
        when: "when a spawn was refused a tool, a command or a permission",
        for_leads: true,
        files: files!("escalation__meridian": "SKILL.md"),
    },
    Skill {
        name: "handoff__meridian",
        when: "when a brief must launch a new lead that the user will talk to",
        for_leads: true,
        files: files!("handoff__meridian": "SKILL.md"),
    },
    Skill {
        name: "md-validation__meridian",
        when: "when checking Markdown links, guides or Mermaid diagrams before committing them",
        for_leads: false,
        files: files!("md-validation__meridian": "SKILL.md"),
    },
    Skill {
        name: "messaging__meridian",
        when: "when another session needs a message, one arrives, or a send fails",
        for_leads: false,
        files: files!("messaging__meridian": "SKILL.md"),
    },
    Skill {
        name: "prompt-authoring__meridian",
        when: "when you write, review or explain an agent profile, a skill or a plugin",
        for_leads: true,
        files: files!("prompt-authoring__meridian": "SKILL.md", "resources/agents.md"),
    },
    Skill {
        name: "sessions__meridian",
        when: "when what the human chose, or other context, must be found in past sessions",
        for_leads: false,
        files: files!("sessions__meridian": "SKILL.md"),
    },
    Skill {
        name: "work__meridian",
        when: "when an effort needs a shared work item or owned lifecycle across sessions",
        for_leads: true,
        files: files!("work__meridian": "SKILL.md"),
    },
];
