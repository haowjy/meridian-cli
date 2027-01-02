//! `check` on a folder that has one of each mistake. One that it no longer finds would look like a clean folder.

#[allow(dead_code, reason = "this test needs little of it")]
#[path = "support/home.rs"]
mod home;

use home::{Home, text};

const PAGE: &str = "\
---
title: The lines count from here
---
Two lines of text, then [a page](gone.md), [another](other%20page.md#part),
![a picture](gone.png), [[a wikilink]], `[[code]]` and <https://example.com>.

```mermaid
flowchart TD
  A --> B
```

    loop over x

- In a list:
  ```Mermaid
  sequenceDiagram
    loop forever
  ```

> [!FLAG] Is this so?

<<<<<<< ours
=======
>>>>>>> theirs

```
<<<<<<< [in](code.md)
```
";

#[test]
fn every_mistake_is_found_on_its_line() {
    let home = Home::new();
    let files = [
        ("page.md", PAGE),
        ("other page.md", "[up](folder/../page.md)"),
        ("ignored/page.md", "[gone](gone.md)"),
        (".kgignore", "/ignored/"),
        ("node_modules/page.md", "[gone](gone.md)"),
        ("AGENTS.md", "[gone](gone.md)"),
        ("alone/.context/CONTEXT.md", ""),
        ("new.mmd", "newDiagram\n"),
    ];
    for (name, text) in files {
        let path = home.work.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let output = home.command(&["check"]).output().unwrap();
    let said = text(&output.stdout).replace('\\', "/");
    let found: Vec<_> = said.lines().map(str::trim).collect();
    let expected = [
        "error: AGENTS.md:1 [guides] Broken link: gone.md",
        "warning: alone/.context/CONTEXT.md [guides] there is no AGENTS.md",
        "error: new.mmd:1 [mermaid] unrecognized diagram type: newDiagram",
        "warning: page.md:4 [links] Broken link: gone.md",
        "warning: page.md:5 [links] Broken link: gone.png",
        "warning: page.md:5 [links] Wikilinks aren't supported; use a Markdown link: [[a wikilink]]",
        "error: page.md:15 [mermaid] a block isn't closed",
        "warning: page.md:20 [links] A flag",
        "error: page.md:22 [links] Git conflict",
        "error: page.md:23 [links] Git conflict",
        "error: page.md:24 [links] Git conflict",
        "6 errors, 5 warnings in ",
    ];
    assert_eq!(found.len(), expected.len(), "{said}");
    for (found, expected) in found.iter().zip(expected) {
        assert!(found.starts_with(expected), "{found}\n{expected}");
    }
    // macOS has more than one name for the folder that holds it.
    let folder = home.work.path().file_name().unwrap().to_str().unwrap();
    let sum = found.last().unwrap();
    assert!(sum.contains(&format!("/{folder} (")), "{sum}");
    assert_eq!(output.status.code(), Some(1));
    assert!(!home.root.path().join("run").exists(), "it asks no daemon");
}
