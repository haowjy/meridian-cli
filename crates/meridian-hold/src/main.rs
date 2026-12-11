#[cfg(unix)]
mod log;
mod platform;
#[cfg(unix)]
mod serve;

fn main() -> std::io::Result<()> {
    platform::run()
}
