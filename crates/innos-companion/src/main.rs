use innos_companion::{desktop, downloads, run};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    // The session's apps run as the same user, so they mustn't be able to take the computer's key.
    #[cfg(target_os = "linux")]
    unsafe {
        libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0)
    };
    let (desktop, events) = desktop::connect(desktop::passed()?)?;
    run(desktop, events, downloads()?).await?;
    Ok(())
}
