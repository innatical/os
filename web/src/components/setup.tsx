import { type FormEvent, type ReactNode, useEffect, useRef, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Backdrop } from "@/components/backdrop";
import { Field } from "@/components/field";
import Logo from "@/components/logo";
import { Waiting } from "@/components/pairing";
import { Problem } from "@/components/problem";
import { Button, buttonVariants } from "@/components/ui/button";
import { Wordmark } from "@/components/wordmark";
import { ApiError, api } from "@/lib/api";
import { connectCode } from "@/lib/connect";
import { errorText } from "@/lib/errors";
import { useAction } from "@/lib/use-action";

const Command = ({ children }: { children: string }) => (
  <code className="text-foreground">{children}</code>
);

const Shell = (props: { title: string; intro?: ReactNode; children: ReactNode }) => (
  <div className="relative isolate flex min-h-svh flex-col">
    <Backdrop />
    <header className="mx-auto flex w-full max-w-5xl px-6 py-6">
      <Wordmark />
    </header>
    <main className="mx-auto grid w-full max-w-lg flex-1 content-center px-6 pb-20">
      <div className="bg-background flex flex-col gap-6 rounded-4xl border p-6 sm:p-8">
        <div className="flex flex-col gap-2">
          <h1 className="text-3xl text-balance">{props.title}</h1>
          {props.intro ? (
            <p className="text-mist text-pretty">{props.intro}</p>
          ) : null}
        </div>
        {props.children}
      </div>
    </main>
  </div>
);

const Local = () => {
  const url = `https://${window.location.host}`;
  if (connectCode) {
    return (
      <Shell
        title="Continue over HTTPS"
        intro="inn os connect checked this server's certificate and opened the next step in a new tab. Your browser will warn you there, because this server made its own certificate."
      >
        <a href={url} className={buttonVariants({ size: "lg" })}>
          Continue
        </a>
      </Shell>
    );
  }
  return (
    <Shell
      title="Continue over HTTPS"
      intro="Your browser will warn you, because this server made its own certificate."
    >
      <ol className="text-mist flex list-decimal flex-col gap-3 pl-5">
        <li>
          Run <Command>sudo inn os fingerprint</Command> and compare it with the
          SHA-256 fingerprint your browser shows.
        </li>
        <li>
          Run <Command>sudo inn os setup-code</Command> for a new code.
        </li>
      </ol>
      <a href={url} className={buttonVariants({ size: "lg" })}>
        Continue
      </a>
    </Shell>
  );
};

const STUCK_AFTER = 30_000;

const Stuck = (props: { pending: boolean; problem: string | null; onUnlink: () => void }) => {
  const [stuck, setStuck] = useState(false);
  useEffect(() => {
    const timer = setTimeout(() => setStuck(true), STUCK_AFTER);
    return () => clearTimeout(timer);
  }, []);
  if (!stuck) return null;
  return (
    <div className="flex flex-col gap-3 border-t pt-6">
      <Problem>{props.problem}</Problem>
      <p className="text-mist text-sm">
        Taking too long? Unlink this server from its innatical account and start over.
      </p>
      <Button variant="outline" size="lg" disabled={props.pending} onClick={props.onUnlink}>
        Unlink and start over
      </Button>
    </div>
  );
};

const Cloud = ({ code, onBack }: { code: string; onBack: () => void }) => {
  const queryClient = useQueryClient();
  const { pending, problem, run } = useAction();
  const [address, setAddress] = useState<string | null>(null);
  const { data, error } = useQuery({
    queryKey: ["setup-cloud"],
    queryFn: async () => {
      try {
        const view = await api.setupCloud(code);
        if (view.link) setAddress(view.link.address);
        return view;
      } catch (error) {
        if (error instanceof ApiError && error.code === "moved" && address) {
          window.location.assign(`https://${address}`);
        }
        throw error;
      }
    },
    refetchInterval: 2000,
    retry: false,
  });

  const act = (action: () => Promise<unknown>) =>
    run(async () => {
      await action();
      await queryClient.invalidateQueries({ queryKey: ["setup-cloud"] });
    });

  const moved = error instanceof ApiError && error.code === "moved";
  if (data?.link || moved) {
    return (
      <Shell
        title="Almost there"
        intro={
          data?.tunnel === "certificate"
            ? "Getting your certificate. This can take a few minutes."
            : "Connecting. You'll be taken to your server."
        }
      >
        <p className="font-medium break-all">{address}</p>
        <Stuck
          pending={pending}
          problem={problem}
          onUnlink={() =>
            act(async () => {
              await api.setupUnlink(code);
              setAddress(null);
              onBack();
            })
          }
        />
      </Shell>
    );
  }

  const pairing = data?.pairing;
  const account = pairing?.status === "approved" ? pairing.account : null;
  const stop = () =>
    act(async () => {
      await api.setupCancel(code);
      onBack();
    });
  const problemText =
    problem ?? (error && !moved ? errorText(error) : null);

  if (account) {
    return (
      <Shell
        title="Is this you?"
        intro={
          <>
            <strong className="text-foreground break-all">{account.email}</strong>{" "}
            will control this server at {pairing?.address}.
          </>
        }
      >
        <Problem>{problemText}</Problem>
        <div className="flex flex-wrap gap-3">
          <Button
            size="lg"
            disabled={pending}
            onClick={() => act(() => api.setupConfirm(code, account.id))}
          >
            Yes, that's me
          </Button>
          <Button variant="outline" size="lg" disabled={pending} onClick={stop}>
            Cancel
          </Button>
        </div>
      </Shell>
    );
  }

  if (pairing?.status === "pending") {
    return (
      <Shell title="Link to innatical Cloud">
        <Problem>{problemText}</Problem>
        <Waiting pairing={pairing} fingerprint={data?.fingerprint ?? null} />
        <div className="flex flex-wrap gap-3">
          <a
            href={pairing.url}
            target="_blank"
            rel="noreferrer"
            className={buttonVariants({ size: "lg" })}
          >
            Open innatical Cloud
          </a>
          <Button variant="outline" size="lg" disabled={pending} onClick={stop}>
            Cancel
          </Button>
        </div>
      </Shell>
    );
  }

  return (
    <Shell
      title="Link to innatical Cloud"
      intro={
        pairing?.status === "denied"
          ? "The code was refused."
          : pairing?.status === "expired"
            ? "The code expired."
            : undefined
      }
    >
      <Problem>{problemText}</Problem>
      <div className="flex flex-wrap gap-3">
        <Button
          size="lg"
          disabled={pending || !data}
          onClick={() => act(() => api.setupPair(code))}
        >
          Get a code
        </Button>
        <Button variant="outline" size="lg" onClick={onBack}>
          Back
        </Button>
      </div>
    </Shell>
  );
};

export function Member({ name, home }: { name: string; home: string | null }) {
  const elsewhere = home && new URL(home).origin !== window.location.origin;
  useEffect(() => {
    if (elsewhere) window.location.replace(home);
  }, [elsewhere, home]);
  return (
    <Shell
      title={`Part of ${name || "a cluster"}`}
      intro={
        home
          ? "This server is managed from its cluster, so there's nothing to set up here."
          : "This server is managed from its cluster. Open any server in the cluster to manage it."
      }
    >
      {home ? (
        <a href={home} className={buttonVariants({ size: "lg" })}>
          Open {name || "the cluster"}
        </a>
      ) : null}
    </Shell>
  );
}

export function Setup() {
  const [code, setCode] = useState(connectCode ?? "");
  const [step, setStep] = useState<
    "code" | "choose" | "cloud" | "local" | "join" | "joined"
  >("code");
  const [token, setToken] = useState("");
  const [joined, setJoined] = useState(false);
  const pro = useQuery({ queryKey: ["status"], queryFn: api.status }).data?.edition === "pro";
  const [linked, setLinked] = useState(false);
  const { pending, problem, run } = useAction();
  const checked = useRef(false);

  useEffect(() => {
    const code = connectCode;
    if (!code || checked.current) return;
    checked.current = true;
    run(async () => {
      await api.checkCode(code);
      setStep("choose");
    });
  }, [run]);

  if (step === "local") return <Local />;
  if (step === "joined") {
    return (
      <Shell
        title="Joined the cluster"
        intro="This server is part of the cluster now, and shows up in Settings › Servers on the others. You can still choose how to reach it."
      >
        <Button size="lg" onClick={() => setStep("choose")}>
          Choose how to reach it
        </Button>
      </Shell>
    );
  }
  if (step === "join") {
    return (
      <Shell
        title="Join a cluster"
        intro="Paste the join token from Settings › Servers on a server that's already in the cluster."
      >
        <form
          className="flex flex-col gap-5"
          onSubmit={(event) => {
            event.preventDefault();
            run(async () => {
              await api.setupJoinCluster(code, token.trim());
              setJoined(true);
              setStep("joined");
            });
          }}
        >
          <Problem>{problem}</Problem>
          <Field
            label="Join token"
            autoComplete="off"
            spellCheck={false}
            placeholder="INNOS1…"
            required
            value={token}
            onChange={(event) => setToken(event.target.value)}
          />
          <Button type="submit" size="lg" disabled={pending}>
            {pending ? "Joining…" : "Join"}
          </Button>
          <Button
            type="button"
            variant="ghost"
            disabled={pending}
            onClick={() => setStep("choose")}
          >
            Back
          </Button>
        </form>
      </Shell>
    );
  }
  if (step === "cloud") {
    return <Cloud code={code} onBack={() => setStep("choose")} />;
  }
  if (step === "choose") {
    const pair = async () => {
      try {
        await api.setupPair(code);
      } catch (error) {
        setLinked(error instanceof ApiError && error.code === "already_linked");
        throw error;
      }
      setLinked(false);
      setStep("cloud");
    };
    return (
      <Shell title="How will you reach it?">
        <Problem>{problem}</Problem>
        {linked ? (
          <Button
            variant="outline"
            size="lg"
            disabled={pending}
            onClick={() =>
              run(async () => {
                await api.setupUnlink(code);
                await pair();
              })
            }
          >
            Unlink and try again
          </Button>
        ) : null}
        <div className="flex flex-col gap-2">
          <h2 className="text-lg">innatical Cloud</h2>
          <p className="text-mist text-sm">
            Reach it from anywhere at your own address. Sign in with your innatical
            ID, no password.
          </p>
          <Button
            size="lg"
            className="mt-1"
            disabled={pending}
            onClick={() => run(pair)}
          >
            <Logo seam={26} className="h-5! w-auto!" />
            Use innatical Cloud
          </Button>
        </div>
        <div className="flex flex-col gap-2 border-t pt-6">
          <h2 className="text-lg">On your own</h2>
          <p className="text-mist text-sm">
            Only on your network, with a username and password over HTTPS.
          </p>
          <Button
            variant="outline"
            size="lg"
            className="mt-1"
            disabled={pending}
            onClick={() =>
              run(async () => {
                await api.setupLocal(code);
                setStep("local");
              })
            }
          >
            Set it up on your own
          </Button>
        </div>
        {joined || !pro ? null : (
          <div className="flex flex-col gap-2 border-t pt-6">
            <h2 className="text-lg">Join a cluster</h2>
            <p className="text-mist text-sm">
              Link it with servers you already run, using a join token from one
              of them.
            </p>
            <Button
              variant="outline"
              size="lg"
              className="mt-1"
              disabled={pending}
              onClick={() => setStep("join")}
            >
              Join a cluster
            </Button>
          </div>
        )}
      </Shell>
    );
  }

  const submit = (event: FormEvent) => {
    event.preventDefault();
    run(async () => {
      await api.checkCode(code);
      setStep("choose");
    });
  };

  return (
    <Shell
      title="Set up this server"
      intro={
        <>
          Run <Command>sudo inn os setup-code</Command> on the server to get your
          code.
        </>
      }
    >
      <form onSubmit={submit} className="flex flex-col gap-5">
        <Problem>{problem}</Problem>
        <Field
          label="Setup code"
          autoComplete="off"
          autoCapitalize="characters"
          spellCheck={false}
          placeholder="XXXX-XXXX-XXXX-XXXX"
          required
          value={code}
          onChange={(event) => setCode(event.target.value)}
        />
        <Button type="submit" size="lg" disabled={pending}>
          Continue
        </Button>
      </form>
    </Shell>
  );
}
