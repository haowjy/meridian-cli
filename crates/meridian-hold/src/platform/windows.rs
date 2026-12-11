use std::io;
pub fn run() -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "meridian-hold: suspended launch, job ownership, log lock handoff and local socket are not supported on Windows yet",
    ))
}
