pub fn message(code: &str) -> Option<&'static str> {
    Some(match code {
        "unauthenticated" => "You've been signed out. Reload the page.",
        "wrong_password" => "That password didn't work. Check it and try again.",
        "bluetooth_unavailable" => "Bluetooth isn't available on this computer.",
        "bluetooth_off" => "Turn on Bluetooth first.",
        "pair_failed" => "Couldn't pair. Put the device in pairing mode and try again.",
        "device_connect_failed" => "Couldn't connect. Check the device is on and nearby.",
        "invalid_device" => "That isn't a Bluetooth device.",
        "connect_failed" => "Couldn't join that network. Move closer to it, then try again.",
        "unmanaged" => "This can only be done on an installed innaticalOS.",
        "forbidden" => "Only an admin can do that.",
        "tailscale_key_refused" => "Tailscale didn't accept that key. Check it hasn't expired or been used up.",
        "tailscale_client_refused" => "Tailscale didn't accept that OAuth client. Check the ID and secret.",
        "invalid_tag" => "Use a tag like tag:innos, with letters, numbers and dashes.",
        "invalid_webhook" => "Use a web address that starts with https:// or http://.",
        "no_webhook" => "Add a webhook address first.",
        "vault_locked" => "These secrets are locked on this server. Unlock them to continue.",
        "name_taken" => "There's already a secret with that name.",
        "value_too_long" => "That secret is too long. Keep it under 64 KB.",
        "note_too_long" => "That note is too long.",
        "already_unlocked" => "These secrets are already unlocked.",
        "no_vault" => "There are no secrets here yet.",
        "wrong_vault_key" => "The key innaticalCloud sent back doesn't match these secrets.",
        "invalid_credentials" => "That username and password don't match.",
        "invalid_username" => "Use lowercase letters, numbers, - and _, starting with a letter.",
        "account_exists" => "There's already an account with that name on this server.",
        "account_not_found" => "That account isn't on this server.",
        "account_chosen" => "An account is already set up. Reload the page.",
        "rate_limited" => "Too many attempts. Wait 15 minutes, then try again.",
        "invalid_name" => "Use lowercase letters, numbers and hyphens for the name.",
        "missing_setting" => "This app needs a setting filled in first. Reload Apps and try again.",
        "invalid_setting" => "One of the settings isn't valid. Check them and try again.",
        "app_exists" => "An app with that name is already installed.",
        "app_not_found" => "That app isn't installed.",
        "builtin_app" => "This app comes with innaticalOS, so it can't be removed.",
        "home_only" => "This app streams its screen, so it only opens on your home network.",
        "embed_failed" => "This app couldn't open here. Make sure it's running, then try again.",
        "project_gone" => "Those containers aren't on this server anymore. Reload the page.",
        "innatical_unreachable" => "Couldn't reach innatical. Check this server's internet.",
        "remote_unavailable" => "Remote access isn't available right now. Try again later.",
        "host_network" => {
            "This app uses the server's own network, so it needs to be allowed on your home network."
        }
        "invalid_port" => "That port isn't open on this app. Reload the page.",
        "invalid_version" => "That version can't be installed.",
        "not_from_store" => "This app wasn't installed from Apps, so it can't change version.",
        "no_free_port" => "This server has no free port for another app.",
        "busy" => "Something is already happening with this app. Wait for it to finish.",
        "low_disk" => "There's less than 2 GB free on this server. Free up space, then try again.",
        "no_entry" => {
            "This app needs an entry, a server that answers for your domains. Set one up first."
        }
        "domain_taken" => "Another app already uses that domain.",
        "invalid_domain" => {
            "Use a domain of your own, like blog.example.com. innatical.cloud addresses can't be used."
        }
        "missing_domain" | "domain_required" => "This app needs a domain to work.",
        "no_web_port" => "This app has no web page to send the domain to.",
        "not_found" => "This server needs an update to do that.",
        "stats_warming_up" => "Still gathering readings. Give it a few seconds.",
        "store_unavailable" => "Apps isn't available right now. Try again later.",
        "update_running" => "An update is already running.",
        "not_a_dev_build" => "Dev is only for servers running a build deployed from a checkout.",
        "releases_unavailable" => "Couldn't reach GitHub to download the update. Try again later.",
        "update_unsupported" => {
            "This server can't update itself. Run the installer on it again to update it."
        }
        "docker_unavailable" => "Docker isn't reachable. Check that it's running.",
        "invalid_path" => "That name can't be used.",
        "file_not_found" => "That item isn't there anymore. It may have been moved or deleted.",
        "file_exists" => "There's already an item with that name here.",
        "not_a_folder" => "That isn't a folder.",
        "is_a_folder" => "That's a folder.",
        "into_itself" => "A folder can't go inside itself.",
        "disk_full" => "There isn't enough space on this server.",
        "upload_interrupted" => "The upload stopped before it finished. Try again.",
        "permission_denied" => "You don't have permission to do that.",
        "system_files" => "That's a system file. Confirm before changing it.",
        "not_keepable" => {
            "Only folders inside a home folder or on a drive can be kept on other servers."
        }
        "already_replicated" => {
            "This folder, or one inside or around it, is already kept on other servers."
        }
        "no_account" => "Your account on this server is missing. Ask an admin to add you again.",
        "invalid_password" => "Use at least 12 characters for the password.",
        "invalid_email" => "Enter a valid email address.",
        "invalid_role" => "Pick Admin or Standard.",
        "owner_email" => "That's the owner's email. They already have access.",
        "already_invited" => "That person is already invited.",
        "reauthentication_required" => "Sign in to innaticalID again to confirm, then try again.",
        "yourself" => "You can't change your own access.",
        "owner" => "The owner always stays an admin.",
        "not_linked" => "This server isn't linked to innaticalCloud.",
        "needs_tailnet_name" => "Open this server at its tailnet name to link your innaticalID.",
        "no_password" => "Set a password first, so you can still sign in after unlinking.",
        "not_signed_in" => "Sign in to innaticalID in Settings first.",
        "no_account_key" => {
            "Finish setting up your innaticalID on innatical.com, then try again."
        }
        "invalid_token" => {
            "That join token isn't right. Copy a fresh one from a server in the cluster."
        }
        "already_in_cluster" => "That server is already in a cluster.",
        "already_linked" => "This server is still linked to innaticalCloud.",
        "address_taken" => "That address was just taken. Start again with another one.",
        "pairing_ended" | "no_pairing" => "That code has ended. Start again.",
        "wrong_clock" => "This server's clock is wrong. Fix its time, then try again.",
        "wrong_setup_code" => {
            "That setup code isn't right. Run sudo inn os setup-code on the new server for a fresh one."
        }
        "invalid_address" => "Enter the server's address, like 192.168.1.20 or tower.local.",
        "already_set_up" => {
            "That server is already set up, so it can't be added from here. Run the join command on it instead."
        }
        "setup_unreachable" => {
            "Couldn't reach that server's setup page. Check its address, and that it's on and still being set up."
        }
        "loopback_address" => {
            "localhost means the server you're on. Enter the new server's own address, like 192.168.1.20."
        }
        "cluster_unreachable" => {
            "The new server couldn't reach this cluster. Check that port 8091 is open between them."
        }
        "in_cluster" => "This server is in a cluster, so it stays on Pro.",
        "clustering_off" => "Switch to Pro in Settings \u{203a} Updates first.",
        "edition_unavailable" => "That edition isn't available yet.",
        "server_unreachable" => {
            "Couldn't reach that server. Check that it's on and port 8091 is open between them."
        }
        "no_leader" => "The cluster is choosing a leader. Try again in a few seconds.",
        "membership_changing" => {
            "The cluster is still adding or removing a server. Try again in a few seconds."
        }
        "cannot_remove_self" => {
            "A server can't remove itself. Remove it from another server in the cluster."
        }
        "server_not_found" => "That server isn't in the cluster anymore. Reload the page.",
        "no_cluster" => "This server isn't in a cluster.",
        "invalid_repository" => {
            "Enter the repository's address, like https://github.com/you/infra.git or git@github.com:you/infra.git."
        }
        "invalid_branch" => "That branch name isn't valid.",
        "invalid_access" => "Pick how to reach the repository.",
        "invalid_access_token" => "Paste the access token from your git host.",
        "no_deploy_key" => "Make a deploy key first.",
        "invalid_tunnel_token" => {
            "That doesn't look like a tunnel token. Copy it again from Cloudflare."
        }
        "not_a_database" => "That isn't a database in the deploy file.",
        "database_not_ready" => "The database is still being set up. Try again in a moment.",
        "standby_not_ready" => "The standby isn't caught up yet. Try again once it's following.",
        "no_standby" => "This database doesn't have a standby to switch to.",
        "too_early" => "There's no backup from before that moment. Pick a later one.",
        "backups_from_deploy_file" => "The deploy file sets these backups, so change them there.",
        "invalid_policy" => "Pick at least one day, and keep at least one backup.",
        "invalid_endpoint" => "The endpoint needs to start with https://.",
        "invalid_bucket" => "Fill in the bucket name and region.",
        "missing_access_keys" => "Enter the bucket's access key and secret.",
        "no_backup_key" => "There's no backup key yet. Connect a bucket to make one.",
        "no_bucket" => "Connect a bucket first.",
        "cant_rewind" => {
            "Only Postgres and MySQL databases can go back to a moment. Restore a full copy instead."
        }
        "query_timed_out" => "The query took too long, so it was stopped.",
        "query_too_long" => "That query is too long to run here.",
        "nothing_waiting" => "There's no commit waiting anymore. Reload the page.",
        "release_not_found" => "That deploy isn't in the history anymore.",
        "rollback_other_source" => {
            "That deploy came from a different source. Roll back to one from the repository or file you deploy from now."
        }
        "invalid_secret" => {
            "Secret names use capital letters, numbers and underscores, and values can't be empty."
        }
        "invalid_deploy" => "The deploy file has problems. Fix them and review again.",
        "primary_online" => {
            "That's the primary server. Make another server primary first, or unset it."
        }
        "server_temporary" => {
            "The cluster made that server to handle extra load and removes it when it's idle, so it can't be the primary or a witness."
        }
        "server_witness" => {
            "That server is a witness, so it can't be the primary or take public traffic. Let it run services first."
        }
        "server_primary" => "That's the primary server. Make another server primary first, or unset it.",
        "server_entry" => {
            "That server takes the cluster's public traffic. Move that to another server first."
        }
        "no_one_to_hand_over" => {
            "No other server is online to take over, so this one can't leave yet."
        }
        _ => return None,
    })
}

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
