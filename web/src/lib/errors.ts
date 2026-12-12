import { ApiError } from "./api";

const MESSAGES: Record<string, string> = {
  wrong_setup_code: "That setup code isn't right.",
  already_set_up: "This server is already set up. Reload the page.",
  invalid_username: "Use lowercase letters, numbers, - and _ for the username, starting with a letter.",
  invalid_password: "Use a password of at least 12 characters.",
  invalid_credentials: "That username and password don't match.",
  rate_limited: "Too many attempts. Wait 15 minutes, then try again.",
  unauthenticated: "You've been signed out. Reload the page.",
  forbidden: "Only an admin can do that.",
  invalid_name: "Use lowercase letters, numbers and hyphens for the name.",
  app_exists: "An app with that name is already installed.",
  app_not_found: "That app isn't installed.",
  innatical_unreachable: "Couldn't reach innatical. Check this server's internet.",
  wrong_clock: "This server's clock is wrong. Fix its time, then try again.",
  invalid_token:
    "That join token isn't right. Copy a fresh one from Settings › Servers on a server in the cluster.",
  already_in_cluster: "This server is already in a cluster.",
  in_cluster: "This server is part of a cluster, so it's set up from there.",
  clustering_off: "Clusters are part of the Pro edition.",
  server_unreachable:
    "Couldn't reach the cluster. Check that port 8091 is open between the servers.",
  no_leader: "The cluster is choosing a leader. Try again in a few seconds.",
  already_linked: "This server is still linked to an innatical account.",
  address_taken: "That address was just taken. Start again with another one.",
  remote_unavailable: "Remote access isn't available right now. Try again later.",
  host_network:
    "This app uses the server's own network, so it needs to be allowed on your home network.",
  invalid_port: "That port isn't open on this app. Reload the page.",
  only_way_in: "Remote access is how you reach this server.",
  moved: "This server moved. Reload the page.",
  pairing_ended: "That code has ended. Start again.",
  no_pairing: "That code has ended. Start again.",
  update_running: "An update is already running.",
  invalid_version: "That version can't be installed. Check for updates again.",
  releases_unavailable: "Couldn't reach GitHub to download the update. Try again later.",
  update_unsupported: "This server can't update itself. Run the installer again instead.",
  docker_unavailable: "Docker isn't reachable. Check that it's running.",
};

export function errorText(error: unknown) {
  if (error instanceof ApiError) {
    if (error.code === "compose_failed") return error.detail || "Docker couldn't do that.";
    return MESSAGES[error.code] ?? "Something went wrong. Try again.";
  }
  return "Couldn't reach the server. Check your connection.";
}
