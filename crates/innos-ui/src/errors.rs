pub use api::message;

pub fn innatical_id_error(code: &str) -> &'static str {
    match code {
        "not_linked" => "This server isn't linked to innaticalCloud. Sign in with your password.",
        "needs_tailnet_name" => "Open this server at its tailnet name to link your innaticalID.",
        "cloud_unreachable" => "innaticalCloud can't be reached right now. Sign in with your password.",
        "link_expired" => "That link expired. Start again from Settings.",
        "no_account" => {
            "Your innaticalID doesn't have an account here. Sign in with your password and link it in Settings, or ask an admin to invite you."
        }
        "id_taken" => "That innaticalID is already linked to another account on this server.",
        _ => "Signing in with innaticalID didn't finish. Try again.",
    }
}

pub fn error_text(error: &api::ApiError) -> String {
    match error.code.as_str() {
        "network" => crate::place::pick(
            "Couldn't reach the server. Check your connection.",
            "Couldn't reach innaticalOS. Try again in a moment.",
        )
        .into(),
        "webhook_failed" => format!(
            "The webhook didn't accept the test: {}",
            error.detail.as_deref().unwrap_or("no answer")
        ),
        "compose_failed" => error
            .detail
            .clone()
            .unwrap_or_else(|| "Docker couldn't do that.".into()),
        "deploy_unreadable" | "servers_behind" | "wrong_repository" => error
            .detail
            .clone()
            .unwrap_or_else(|| "Something went wrong. Try again.".into()),
        "disk_password_failed" => format!(
            "This computer couldn't change who can unlock its disk. {}",
            error.detail.as_deref().unwrap_or_default()
        ),
        "recovery_key_failed" => error
            .detail
            .clone()
            .unwrap_or_else(|| "Couldn't make a new recovery key.".into()),
        "git_failed" => match &error.detail {
            Some(detail) => {
                let mut chars = detail.chars();
                chars
                    .next()
                    .map(|first| first.to_uppercase().chain(chars).collect())
                    .unwrap_or_default()
            }
            None => "Git couldn't do that.".into(),
        },
        code => {
            let text = message(code).unwrap_or("Something went wrong. Try again.");
            if crate::place::desktop() {
                on_a_computer(text)
            } else {
                text.into()
            }
        }
    }
}

fn on_a_computer(text: &str) -> String {
    text.replace("this server", "this computer")
        .replace("This server", "This computer")
        .replace("the server's", "this computer's")
        .replace("on the server", "on this computer")
}
