use std::process::ExitCode;

#[tokio::main]
async fn main() -> ExitCode {
    inn::inn::run().await
}
