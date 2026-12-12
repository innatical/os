import { useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { GlobeIcon, PlayIcon, RotateCwIcon, SquareIcon, Trash2Icon } from "lucide-react";
import { Install } from "@/components/install";
import { Problem } from "@/components/problem";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { type App, api, type Remote } from "@/lib/api";
import { errorText } from "@/lib/errors";
import { useAction } from "@/lib/use-action";
import { cn } from "@/lib/utils";

const STATUS: Record<App["status"], string> = {
  running: "Running",
  partial: "Partly running",
  stopped: "Stopped",
  not_created: "Not running",
};

const DOT: Record<App["status"], string> = {
  running: "bg-emerald-500",
  partial: "bg-amber-500",
  stopped: "bg-mist",
  not_created: "bg-mist",
};

function ports(app: App) {
  const open = app.containers
    .flatMap((container) => container.ports)
    .filter((port) => port.protocol === "tcp" && port.public)
    .map((port) => port.public as number);
  return [...new Set(open)].sort((a, b) => a - b);
}

const Access = (props: {
  app: App;
  address: string;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  closed: boolean;
  onSave: (access: {
    port: number | null;
    public: boolean;
    local: boolean;
  }) => void;
}) => {
  const { app } = props;
  const [port, setPort] = useState(app.port);
  const [isPublic, setPublic] = useState(app.public);
  const [local, setLocal] = useState(app.local);
  return (
    <Dialog open={props.open} onOpenChange={props.onOpenChange}>
      <DialogContent className="sm:max-w-sm">
        <DialogHeader>
          <DialogTitle>Access to {app.name}</DialogTitle>
          <DialogDescription className="break-all">
            {app.port ? `${app.name}.${props.address}` : "No web address"}
          </DialogDescription>
        </DialogHeader>
        {ports(app).length > 1 ? (
          <label className="flex flex-col gap-2 text-sm font-medium">
            Port
            <select
              className="border-input focus-visible:ring-ring/50 h-11 rounded-full border bg-transparent px-4 outline-none focus-visible:ring-[3px]"
              value={port ?? ""}
              onChange={(event) => setPort(Number(event.target.value))}
            >
              {ports(app).map((option) => (
                <option key={option} value={option}>
                  {option}
                </option>
              ))}
            </select>
          </label>
        ) : null}
        {app.port ? <label className="flex cursor-pointer items-start gap-3 text-sm">
          <input
            type="checkbox"
            className="accent-inndigo mt-0.5 size-4"
            checked={isPublic}
            onChange={(event) => setPublic(event.target.checked)}
          />
          <span>
            <span className="font-medium">Open to anyone</span>
            <span className="text-mist block">
              {isPublic
                ? "Only the app's own sign-in protects it."
                : "Off: only you, signed in to innatical Cloud."}
            </span>
          </span>
        </label> : null}
        {props.closed ? (
          <label className="flex cursor-pointer items-start gap-3 text-sm">
            <input
              type="checkbox"
              className="accent-inndigo mt-0.5 size-4"
              checked={local}
              onChange={(event) => setLocal(event.target.checked)}
            />
            <span>
              <span className="font-medium">Allow on my home network</span>
              <span className="text-mist block">
                {local
                  ? "Anyone on your network can reach it, without innatical Cloud."
                  : "For TVs, casting and other devices at home."}
              </span>
            </span>
          </label>
        ) : null}
        <DialogFooter>
          <Button variant="outline" onClick={() => props.onOpenChange(false)}>
            Cancel
          </Button>
          <Button
            onClick={() => props.onSave({ port, public: isPublic, local })}
          >
            Save
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
};

const Row = ({
  app,
  remote,
  closed,
}: {
  app: App;
  remote?: Remote;
  closed: boolean;
}) => {
  const queryClient = useQueryClient();
  const [removing, setRemoving] = useState(false);
  const [volumes, setVolumes] = useState(false);
  const [sharing, setSharing] = useState(false);
  const address = remote?.link?.access ? remote.link.address : null;
  const { pending, problem, run } = useAction();

  const act = (action: () => Promise<unknown>) =>
    run(async () => {
      try {
        await action();
      } finally {
        await queryClient.invalidateQueries({ queryKey: ["apps"] });
      }
    });

  return (
    <li className="flex flex-col gap-3 py-4">
      <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
        <div className="min-w-0">
          <p className="truncate text-base font-medium">{app.name}</p>
          <div className="text-mist flex flex-wrap items-center gap-x-3 gap-y-1 text-sm">
            <span className="flex items-center gap-2">
              <span className={cn("size-2 rounded-full", DOT[app.status])} />
              {STATUS[app.status]}
            </span>
            {(closed ? [] : ports(app)).map((port) => (
              <a
                key={port}
                href={`http://${window.location.hostname}:${port}`}
                target="_blank"
                rel="noreferrer"
                className="text-inndigo font-medium"
              >
                Port {port}
              </a>
            ))}
            {address && app.port ? (
              <a
                href={`https://${app.name}.${address}`}
                target="_blank"
                rel="noreferrer"
                className="text-inndigo font-medium break-all"
              >
                {app.name}.{address}
              </a>
            ) : null}
            {address && app.port && remote?.local ? (
              <a
                href={`https://${app.name}.local.${address}`}
                target="_blank"
                rel="noreferrer"
                className="text-inndigo font-medium"
              >
                At home
              </a>
            ) : null}
            {address && app.port && app.public ? <span>Open to anyone</span> : null}
            {closed && app.local ? <span>On your home network</span> : null}
          </div>
        </div>
        <div className="flex gap-2 max-sm:-ml-3">
          {app.status === "running" ? (
            <Button
              variant="ghost"
              disabled={pending}
              onClick={() => act(() => api.act(app.name, "stop"))}
            >
              <SquareIcon />
              Stop
            </Button>
          ) : (
            <Button
              variant="ghost"
              disabled={pending}
              onClick={() => act(() => api.act(app.name, "start"))}
            >
              <PlayIcon />
              Start
            </Button>
          )}
          <Button
            variant="ghost"
            disabled={pending || app.status === "not_created"}
            onClick={() => act(() => api.act(app.name, "restart"))}
          >
            <RotateCwIcon />
            Restart
          </Button>
          {address ? (
            <Button
              variant="ghost"
              size="icon"
              aria-label={`Access to ${app.name}`}
              disabled={pending}
              onClick={() => setSharing(true)}
            >
              <GlobeIcon />
            </Button>
          ) : null}
          <Button
            variant="ghost"
            size="icon"
            aria-label={`Remove ${app.name}`}
            disabled={pending}
            onClick={() => {
              setVolumes(false);
              setRemoving(true);
            }}
          >
            <Trash2Icon />
          </Button>
        </div>
      </div>
      <Problem>{problem}</Problem>
      {sharing && address ? (
        <Access
          app={app}
          address={address}
          open
          onOpenChange={setSharing}
          closed={closed}
          onSave={(access) => {
            setSharing(false);
            act(() => api.setAppAccess(app.name, access));
          }}
        />
      ) : null}
      <Dialog open={removing} onOpenChange={setRemoving}>
        <DialogContent className="sm:max-w-sm">
          <DialogHeader>
            <DialogTitle>Remove {app.name}?</DialogTitle>
            <DialogDescription>
              Its containers are deleted. Its volumes are kept unless you choose
              to delete them.
            </DialogDescription>
          </DialogHeader>
          <label className="flex cursor-pointer items-center gap-3 text-sm font-medium">
            <input
              type="checkbox"
              className="accent-inndigo size-4"
              checked={volumes}
              onChange={(event) => setVolumes(event.target.checked)}
            />
            Delete its volumes and their data too
          </label>
          <DialogFooter>
            <Button variant="outline" onClick={() => setRemoving(false)}>
              Cancel
            </Button>
            <Button
              variant="destructive"
              onClick={() => {
                setRemoving(false);
                act(() => api.remove(app.name, volumes));
              }}
            >
              Remove
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </li>
  );
};

export function Apps({ closed }: { closed: boolean }) {
  const { data, error } = useQuery({
    queryKey: ["apps"],
    queryFn: api.apps,
    refetchInterval: 10_000,
    retry: false,
  });
  const remote = useQuery({
    queryKey: ["remote"],
    queryFn: api.remote,
    retry: false,
  });

  return (
    <section className="flex flex-col gap-4">
      <div className="flex items-center justify-between">
        <h2 className="text-xl">Apps</h2>
        <Install closed={closed} />
      </div>
      <Problem>{error ? errorText(error) : null}</Problem>
      {data?.length === 0 ? (
        <p className="text-mist">No apps installed yet.</p>
      ) : null}
      <ul className="flex flex-col">
        {data?.map((app) => (
          <Row key={app.name} app={app} remote={remote.data} closed={closed} />
        ))}
      </ul>
    </section>
  );
}
