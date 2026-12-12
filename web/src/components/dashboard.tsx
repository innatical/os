import { useQuery, useQueryClient } from "@tanstack/react-query";
import { LogOutIcon } from "lucide-react";
import { Apps } from "@/components/apps";
import { Lines } from "@/components/backdrop";
import { Cloud } from "@/components/cloud";
import { Problem } from "@/components/problem";
import { Update } from "@/components/update";
import { Button } from "@/components/ui/button";
import { Wordmark } from "@/components/wordmark";
import { api, type User } from "@/lib/api";
import { errorText } from "@/lib/errors";
import { bytes, uptime } from "@/lib/format";
import { useAction } from "@/lib/use-action";

const Stat = (props: {
  name: string;
  percent?: number;
  detail?: string;
}) => {
  const percent = Math.min(100, Math.max(0, props.percent ?? 0));
  return (
    <div className="flex flex-col gap-2">
      <p className="text-mist font-medium">{props.name}</p>
      <p className="font-display min-h-12 text-5xl tabular-nums">
        {props.percent === undefined ? null : `${Math.round(percent)}%`}
      </p>
      <svg
        aria-hidden="true"
        viewBox="0 0 100 2"
        preserveAspectRatio="none"
        className="h-1.5 w-full overflow-hidden rounded-full"
      >
        <rect width="100" height="2" className="fill-line" />
        <rect width={percent} height="2" className="fill-inndigo" />
      </svg>
      <p className="text-mist min-h-5 text-sm">{props.detail}</p>
    </div>
  );
};

export function Dashboard(props: {
  user: User;
  cloud: boolean;
  cloudUrl: string | null;
}) {
  const { user, cloud } = props;
  const queryClient = useQueryClient();
  const leave = useAction();
  const { data, error } = useQuery({
    queryKey: ["system"],
    queryFn: api.system,
    refetchInterval: 5000,
    retry: false,
  });

  return (
    <div className="min-h-svh">
      <header className="bg-background relative isolate overflow-hidden">
        <Lines
          viewBox="640 60 760 320"
          className="absolute inset-y-0 right-0 -z-10 h-full w-full max-sm:mask-[linear-gradient(#000_25%,rgb(0_0_0/0.4))] sm:w-[54%]"
        />
        <div className="mx-auto flex w-full max-w-5xl flex-col px-6">
          <div className="flex items-center justify-between py-5">
            <Wordmark />
            <Button
              variant="outline"
              className="bg-background"
              disabled={leave.pending}
              onClick={() =>
                leave.run(async () => {
                  if (cloud) {
                    await api.cloudLogout();
                    window.location.assign(props.cloudUrl ?? "/");
                    return;
                  }
                  await api.logout();
                  queryClient.removeQueries({ queryKey: ["apps"] });
                  queryClient.removeQueries({ queryKey: ["system"] });
                  await queryClient.invalidateQueries({ queryKey: ["status"] });
                })
              }
            >
              <LogOutIcon />
              Sign out
            </Button>
          </div>
          <div className="flex min-h-40 flex-col justify-end gap-2 pb-10 sm:max-w-[60%]">
            <h1 className="text-3xl break-words lg:text-4xl">
              {data?.hostname ?? "Your server"}
            </h1>
            <p className="text-mist">
              {data
                ? [data.os, data.arch, `up ${uptime(data.uptime)}`]
                    .filter(Boolean)
                    .join(", ")
                : `Signed in as ${user.username}`}
            </p>
          </div>
        </div>
      </header>
      <main className="mx-auto flex w-full max-w-5xl flex-col gap-14 px-6 py-12">
        <Problem>{leave.problem ?? (error ? errorText(error) : null)}</Problem>
        <div className="grid gap-x-12 gap-y-8 sm:grid-cols-3">
          <Stat
            name="CPU"
            percent={data?.cpu_percent}
            detail={data && `${data.cpu_cores} cores`}
          />
          <Stat
            name="Memory"
            percent={data && (data.memory.used / data.memory.total) * 100}
            detail={
              data && `${bytes(data.memory.used)} of ${bytes(data.memory.total)}`
            }
          />
          <Stat
            name="Disk"
            percent={data?.disk ? (data.disk.used / data.disk.total) * 100 : undefined}
            detail={
              data?.disk
                ? `${bytes(data.disk.used)} of ${bytes(data.disk.total)}`
                : undefined
            }
          />
        </div>
        <Apps closed={cloud} />
        <Cloud only={cloud} />
        {user.role === "admin" ? <Update /> : null}
      </main>
    </div>
  );
}
