//! How to reach the server in a running `agy`, which is what can begin a turn there: its address and token.
//!
//! **Neither ever leaves this program**, but in the environment of the `agy` that they are about, or of the one that sends it a message.
//! They are on no disk that Meridian writes to, in no log and no argument, and the daemon doesn't get them.

#[cfg(target_os = "linux")]
pub use linux::Way;
#[cfg(not(target_os = "linux"))]
pub use others::Way;

/// There `agy` tells nobody its token until its agent runs a shell command, and in its sandbox no such command can hand it on. So it
/// gets one that it is known by.
#[cfg(target_os = "linux")]
mod linux {
    use meridian::listens_on;
    use meridian::transport::random_id;
    use meridian_engine::adapter::agy_tui;
    use std::io;
    use std::path::Path;

    pub struct Way(String);

    impl Way {
        pub fn new() -> io::Result<Self> {
            Ok(Self(random_id()?))
        }

        /// What `agy` has to be started with.
        pub fn variable(&self) -> Option<(String, String)> {
            Some((agy_tui::TOKEN_FOR_SERVER.to_owned(), self.0.clone()))
        }

        pub fn find(&self, agy: u32, _persons: &Path) -> Option<[String; 2]> {
            let port = *listens_on(agy).ok()?.first()?;
            Some([agy_tui::address(port), self.0.clone()])
        }
    }
}

/// `agy` keeps both in a file there, from its start on.
#[cfg(not(target_os = "linux"))]
mod others {
    use meridian_engine::adapter::agy_tui;
    use std::io;
    use std::path::Path;

    pub struct Way;

    impl Way {
        pub fn new() -> io::Result<Self> {
            Ok(Self)
        }

        pub fn variable(&self) -> Option<(String, String)> {
            None
        }

        pub fn find(&self, agy: u32, persons: &Path) -> Option<[String; 2]> {
            let files = std::fs::read_dir(persons.join(agy_tui::SERVERS)).ok()?;
            let texts = files.filter_map(|it| std::fs::read_to_string(it.ok()?.path()).ok());
            texts.into_iter().find_map(|it| agy_tui::way_in(&it, agy))
        }
    }
}
