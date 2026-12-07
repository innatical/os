import { useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { ExternalLinkIcon, LinkIcon } from "lucide-react";
import { Waiting } from "@/components/pairing";
import { Problem } from "@/components/problem";
import { Button, buttonVariants } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { api, LOCAL_PROBLEMS, type Remote } from "@/lib/api";
import { errorText } from "@/lib/errors";
import { useAction } from "@/lib/use-action";

const TUNNEL: Record<Remote["tunnel"], string> = {
  off: "Off",
  certificate: "Getting your certificate",
  connecting: "Connecting",
  online: "On",
};

export function Cloud({ only }: { only: boolean }) {
  const queryClient = useQueryClient();
  const [unlinking, setUnlinking] = useState(false);
  const { pending, problem, run } = useAction();
  const { data, error } = useQuery({
    queryKey: ["remote"],
    queryFn: api.remote,
    refetchInterval: ({ state }) =>
      state.data?.pairing?.status === "pending" ||
      (state.data?.link?.access && state.data.tunnel !== "online")
        ? 2000
        : 30_000,
    retry: false,
  });

  const act = (action: () => Promise<unknown>) =>
    run(async () => {
      try {
        await action();
      } finally {
        await queryClient.invalidateQueries({ queryKey: ["remote"] });
      }
    });

  const pairing = data?.pairing;
  const account = pairing?.status === "approved" ? pairing.account : null;
  const waiting = pairing?.status === "pending";
  const ended =
    pairing?.status === "denied"
      ? "The code was refused."
      : pairing?.status === "expired"
        ? "The code expired."
        : null;

  return (
    <section className="flex flex-col gap-5">
      <h2 className="text-xl">innatical Cloud</h2>
      <Problem>{problem ?? (error ? errorText(error) : null)}</Problem>
      {data?.link ? (
        <>
        <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
          <div className="min-w-0">
            <p className="font-medium break-all">
              {data.tunnel === "online" ? (
                <a
                  href={`https://${data.link.address}`}
                  target="_blank"
                  rel="noreferrer"
                  className="text-inndigo"
                >
                  {data.link.address}
                </a>
              ) : (
                data.link.address
              )}
            </p>
            <p className="text-mist text-sm">
              Linked to {data.link.account_email} on{" "}
              {new Date(data.link.linked_at * 1000).toLocaleDateString(undefined, {
                day: "numeric",
                month: "short",
                year: "numeric",
              })}
            </p>
          </div>
          <div className="flex flex-wrap items-center gap-3">
            <span className="text-mist text-sm" aria-live="polite">
              Remote access: {TUNNEL[data.link.access ? data.tunnel : "off"]}
            </span>
            {only ? null : <Button
              variant={data.link.access ? "outline" : "default"}
              disabled={pending}
              onClick={() => {
                const on = !data.link?.access;
                act(() => api.setRemoteAccess(on));
              }}
            >
              {data.link.access ? "Turn off" : "Turn on"}
            </Button>}
            <Button
              variant="outline"
              disabled={pending}
              onClick={() => setUnlinking(true)}
            >
              Unlink
            </Button>
          </div>
        </div>
        {data.link.access ? (
          <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
            <div className="min-w-0">
              <p className="font-medium break-all">
                {data.local ? (
                  <a
                    href={`https://local.${data.link.address}`}
                    target="_blank"
                    rel="noreferrer"
                    className="text-inndigo"
                  >
                    local.{data.link.address}
                  </a>
                ) : (
                  `local.${data.link.address}`
                )}
              </p>
              <p className="text-mist text-sm text-pretty">
                {data.link.local
                  ? data.local
                    ? "Direct at home, with no speed limit."
                    : data.local_problem
                      ? LOCAL_PROBLEMS[data.local_problem]
                      : "Setting it up. This needs port 443 on the server."
                  : "Direct at home, with no speed limit. Puts this server's home network address in public DNS."}
              </p>
            </div>
            <div>
              <Button
                variant="outline"
                disabled={pending}
                onClick={() => {
                  const on = !data.link?.local;
                  act(() => api.setLocal(on));
                }}
              >
                {data.link.local ? "Turn off" : "Turn on"}
                <span className="sr-only"> local address</span>
              </Button>
            </div>
          </div>
        ) : null}
        </>
      ) : account ? (
        <>
          <div>
            <p className="font-medium break-all">Link to {account.email}?</p>
            <p className="text-mist text-sm">
              Its address will be {pairing?.address}. Only continue if this is your
              account.
            </p>
          </div>
          <div className="flex gap-2">
            <Button
              disabled={pending}
              onClick={() => act(() => api.confirmPairing(account.id))}
            >
              Link server
            </Button>
            <Button
              variant="outline"
              disabled={pending}
              onClick={() => act(api.cancelPairing)}
            >
              Cancel
            </Button>
          </div>
        </>
      ) : waiting ? (
        <>
          <Waiting pairing={pairing} fingerprint={data?.fingerprint ?? null} />
          <div className="flex gap-2">
            <a
              href={pairing.url}
              target="_blank"
              rel="noreferrer"
              className={buttonVariants()}
            >
              <ExternalLinkIcon />
              Open innatical Cloud
            </a>
            <Button
              variant="outline"
              disabled={pending}
              onClick={() => act(api.cancelPairing)}
            >
              Cancel
            </Button>
          </div>
        </>
      ) : data ? (
        <>
          <p className="text-mist">
            {ended ?? "Link this server to innatical Cloud. It's optional."}
          </p>
          <div>
            <Button
              variant="outline"
              disabled={pending}
              onClick={() => act(api.pair)}
            >
              <LinkIcon />
              {ended ? "Try again" : "Link server"}
            </Button>
          </div>
        </>
      ) : null}
      <Dialog open={unlinking} onOpenChange={setUnlinking}>
        <DialogContent className="sm:max-w-sm">
          <DialogHeader>
            <DialogTitle>Unlink this server?</DialogTitle>
            <DialogDescription>
              {only
                ? "You'll lose this page and have to set up the server again on its own network. Your apps keep running."
                : "It will be removed from innatical Cloud. Your apps keep running."}
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="outline" onClick={() => setUnlinking(false)}>
              Cancel
            </Button>
            <Button
              variant="destructive"
              onClick={() => {
                setUnlinking(false);
                act(api.unlink);
              }}
            >
              Unlink
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </section>
  );
}
