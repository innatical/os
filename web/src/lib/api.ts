const TOKEN = "innos-token";

export class ApiError extends Error {
  constructor(
    public code: string,
    public detail?: string,
  ) {
    super(code);
  }
}

async function call<T>(
  method: string,
  path: string,
  body?: unknown,
  setupCode?: string,
) {
  const token = localStorage.getItem(TOKEN);
  const headers = new Headers();
  if (setupCode) headers.set("authorization", `Setup ${setupCode}`);
  else if (token) headers.set("authorization", `Bearer ${token}`);
  if (body !== undefined) headers.set("content-type", "application/json");
  const response = await fetch(`/api${path}`, {
    method,
    headers,
    credentials: "same-origin",
    redirect: "manual",
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (response.type === "opaqueredirect") throw new ApiError("moved");
  const data = await response.json().catch(() => null);
  if (!response.ok) {
    throw new ApiError(data?.error ?? "server_error", data?.detail);
  }
  return data as T;
}

const signIn = async (path: string, body: unknown) => {
  const { token } = await call<{ token: string }>("POST", path, body);
  localStorage.setItem(TOKEN, token);
};

export type User = { id: string; username: string; role: string };

export type Status = {
  mode: "setup" | "local" | "cloud";
  setup_required: boolean;
  cloud: boolean;
  cloud_url: string | null;
  user: User | null;
  edition?: "home" | "pro" | "enterprise";
  cluster?: { name: string; home: string | null } | null;
};

export type Usage = { used: number; total: number };

export type System = {
  version: string;
  hostname: string | null;
  os: string | null;
  arch: string;
  uptime: number;
  cpu_cores: number;
  cpu_percent: number;
  memory: Usage;
  disk: Usage | null;
};

export type Update = {
  version: string;
  supported: boolean;
  beta: boolean;
  available: string | null;
  unreachable: boolean;
  state: "idle" | "updating" | "failed";
  target: string | null;
  detail: string | null;
};

export type Container = {
  id: string;
  names: string[];
  image: string;
  state: string;
  status: string;
  ports: { public: number | null; private: number; protocol: string }[];
};

export type App = {
  name: string;
  status: "not_created" | "stopped" | "partial" | "running";
  containers: Container[];
  port: number | null;
  public: boolean;
  local: boolean;
};

export type LocalProblem = "port_in_use" | "port_denied" | "port_failed" | "no_home_address" | "publish_failed";

export const LOCAL_PROBLEMS: Record<LocalProblem, string> = {
  port_in_use: "Something else on the server is using port 443. Stop it, or move it to another port.",
  port_denied: "innatical OS isn't allowed to use port 443 on the server.",
  port_failed: "Couldn't open port 443 on the server.",
  no_home_address: "Couldn't find the server's address on your home network.",
  publish_failed: "Couldn't reach innatical Cloud to publish the address. It'll try again in a few minutes.",
};

export type Remote = {
  local: boolean;
  local_problem?: LocalProblem | null;
  tunnel: "off" | "certificate" | "connecting" | "online";
  link: {
    server_id: string;
    account_email: string;
    address: string;
    linked_at: number;
    access: boolean;
    local: boolean;
  } | null;
  pairing: {
    code: string;
    url: string;
    expires_at: number;
    status: "pending" | "approved" | "denied" | "expired" | "linked";
    account: { id: string; email: string } | null;
    address: string | null;
  } | null;
  fingerprint: string | null;
};

export const api = {
  status: () => call<Status>("GET", "/status"),
  checkCode: (code: string) =>
    call("POST", "/setup/check", undefined, code),
  setupLocal: (code: string) => call("POST", "/setup/local", undefined, code),
  setupCloud: (code: string) =>
    call<Remote>("GET", "/setup/cloud", undefined, code),
  setupPair: (code: string) => call("POST", "/setup/cloud", undefined, code),
  setupConfirm: (code: string, account_id: string) =>
    call("POST", "/setup/cloud/confirm", { account_id }, code),
  setupCancel: (code: string) =>
    call("POST", "/setup/cloud/cancel", undefined, code),
  setupUnlink: (code: string) =>
    call("POST", "/setup/cloud/unlink", undefined, code),
  setupJoinCluster: (code: string, token: string) =>
    call("POST", "/setup/cluster/join", { token }, code),
  setup: (body: { code: string; username: string; password: string }) =>
    signIn("/setup", body),
  login: (body: { username: string; password: string }) =>
    signIn("/login", body),
  cloudLogout: async () => {
    await fetch("/_innatical/logout", { method: "POST", redirect: "manual" });
  },
  logout: async () => {
    await call("POST", "/logout");
    localStorage.removeItem(TOKEN);
  },
  system: () => call<System>("GET", "/system"),
  update: (check = false) =>
    call<Update>("GET", check ? "/update?check=true" : "/update"),
  startUpdate: (version: string) => call("POST", "/update", { version }),
  dismissUpdate: () => call("DELETE", "/update"),
  setUpdateChannel: (beta: boolean) =>
    call("PUT", "/update/channel", { beta }),
  remote: () => call<Remote>("GET", "/remote"),
  pair: () => call("POST", "/remote/pair"),
  confirmPairing: (account_id: string) =>
    call("POST", "/remote/confirm", { account_id }),
  cancelPairing: () => call("POST", "/remote/cancel"),
  setRemoteAccess: (on: boolean) => call("PUT", "/remote/access", { on }),
  setLocal: (on: boolean) => call("PUT", "/remote/local", { on }),
  setAppAccess: (
    name: string,
    access: { port: number | null; public: boolean; local: boolean },
  ) => call("PUT", `/apps/${name}/access`, access),
  unlink: () => call("DELETE", "/remote"),
  apps: () => call<App[]>("GET", "/apps"),
  install: (body: { name: string; compose: string; local: boolean }) =>
    call("POST", "/apps", body),
  act: (name: string, action: "start" | "stop" | "restart") =>
    call("POST", `/apps/${name}/${action}`),
  remove: (name: string, delete_volumes: boolean) =>
    call("DELETE", `/apps/${name}`, { delete_volumes }),
};
