import type { FormEvent } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { Backdrop } from "@/components/backdrop";
import { Field } from "@/components/field";
import { Problem } from "@/components/problem";
import { Button } from "@/components/ui/button";
import { Wordmark } from "@/components/wordmark";
import { api } from "@/lib/api";
import { connectCode } from "@/lib/connect";
import { useAction } from "@/lib/use-action";

export function SignIn({ setup }: { setup: boolean }) {
  const queryClient = useQueryClient();
  const { pending, problem, run } = useAction();

  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    const value = (name: string) => String(form.get(name) ?? "");
    const credentials = {
      username: value("username"),
      password: value("password"),
    };
    run(async () => {
      if (setup) await api.setup({ code: value("code"), ...credentials });
      else await api.login(credentials);
      await queryClient.invalidateQueries();
    });
  };

  return (
    <div className="relative isolate flex min-h-svh flex-col">
      <Backdrop />
      <header className="mx-auto flex w-full max-w-5xl px-6 py-6">
        <Wordmark />
      </header>
      <main className="mx-auto grid w-full max-w-md flex-1 content-center px-6 pb-20">
        <form
          onSubmit={submit}
          className="bg-background flex flex-col gap-6 rounded-4xl border p-6 sm:p-8"
        >
          <div className="flex flex-col gap-2">
            <h1 className="text-3xl">
              {setup ? "Set up this server" : "Sign in"}
            </h1>
            {setup ? (
              <p className="text-mist text-pretty">
                Run <code className="text-foreground">sudo inn os setup-code</code> on
                the server to get a new code.
              </p>
            ) : null}
          </div>
          <Problem>{problem}</Problem>
          {setup ? (
            <Field
              key="code"
              name="code"
              label="Setup code"
              autoComplete="off"
              autoCapitalize="characters"
              spellCheck={false}
              placeholder="XXXX-XXXX-XXXX-XXXX"
              defaultValue={connectCode ?? undefined}
              required
            />
          ) : null}
          <Field
            name="username"
            label="Username"
            autoComplete="username"
            autoCapitalize="none"
            spellCheck={false}
            maxLength={setup ? 32 : 64}
            hint={setup ? "Lowercase letters, numbers, - and _." : undefined}
            required
          />
          <Field
            name="password"
            label="Password"
            type="password"
            autoComplete={setup ? "new-password" : "current-password"}
            hint={setup ? "At least 12 characters." : undefined}
            minLength={setup ? 12 : undefined}
            required
          />
          <Button type="submit" size="lg" disabled={pending}>
            {setup ? "Create admin account" : "Sign in"}
          </Button>
        </form>
      </main>
    </div>
  );
}
