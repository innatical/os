import { useEffect, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Problem } from "@/components/problem";
import { Button } from "@/components/ui/button";
import { api } from "@/lib/api";
import { errorText } from "@/lib/errors";
import { useAction } from "@/lib/use-action";

export function Update() {
  const queryClient = useQueryClient();
  const { pending, problem, run } = useAction();
  const [waiting, setWaiting] = useState<string | null>(null);
  const { data, error } = useQuery({
    queryKey: ["update"],
    queryFn: () => api.update(),
    refetchInterval: ({ state }) =>
      waiting || state.data?.state === "updating" ? 2000 : 10 * 60_000,
    retry: false,
  });
  const updating = waiting ?? (data?.state === "updating" ? data.target : null);

  useEffect(() => {
    if (!data) return;
    if (waiting && data.version === waiting) window.location.reload();
    if (waiting && data.state === "failed") setWaiting(null);
  }, [data, waiting]);

  const act = (action: () => Promise<unknown>) =>
    run(async () => {
      try {
        await action();
      } finally {
        await queryClient.invalidateQueries({ queryKey: ["update"] });
      }
    });

  return (
    <section className="flex flex-col gap-5">
      <h2 className="text-xl">Updates</h2>
      <Problem>{problem ?? (error && !updating ? errorText(error) : null)}</Problem>
      {data?.state === "failed" ? (
        <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
          <Problem>
            {`The update to ${data.target} didn't finish, so this server is still on ${data.version}.`}
            {data.detail ? ` ${data.detail[0].toUpperCase()}${data.detail.slice(1)}.` : null}
          </Problem>
          <Button variant="outline" disabled={pending} onClick={() => act(api.dismissUpdate)}>
            Dismiss
          </Button>
        </div>
      ) : null}
      {data ? (
        <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
          <div className="min-w-0">
            <p className="font-medium">innatical OS {data.version}</p>
            <p className="text-mist text-sm text-pretty">
              {updating
                ? `Updating to ${updating}. The server restarts, and this page reloads when it's back.`
                : !data.supported
                  ? "This server can't update itself from here. Run the installer again to update it."
                  : data.available
                    ? `Version ${data.available} is available.`
                    : data.unreachable
                      ? "Couldn't check for updates."
                      : "Up to date."}
            </p>
          </div>
          {data.supported && !updating ? (
            <div className="flex flex-wrap gap-2">
              <Button
                variant="outline"
                disabled={pending}
                onClick={() =>
                  act(async () => {
                    queryClient.setQueryData(["update"], await api.update(true));
                  })
                }
              >
                Check again
              </Button>
              {data.available ? (
                <Button
                  disabled={pending}
                  onClick={() => {
                    const version = data.available!;
                    act(async () => {
                      await api.startUpdate(version);
                      setWaiting(version);
                    });
                  }}
                >
                  Update to {data.available}
                </Button>
              ) : null}
            </div>
          ) : null}
        </div>
      ) : null}
      {data?.supported ? (
        <label className="flex items-start gap-3">
          <input
            type="checkbox"
            className="accent-inndigo mt-1 size-4"
            checked={data.beta}
            disabled={pending || !!updating}
            onChange={(event) => {
              const beta = event.target.checked;
              act(async () => {
                await api.setUpdateChannel(beta);
                queryClient.setQueryData(["update"], await api.update(true));
              });
            }}
          />
          <span className="min-w-0">
            <span className="font-medium">Get betas</span>
            <span className="text-mist block text-sm text-pretty">
              New versions before they're finished. A server that has run a beta may not start on
              an older version.
            </span>
          </span>
        </label>
      ) : null}
    </section>
  );
}
