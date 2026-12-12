import { type FormEvent, useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { PlusIcon } from "lucide-react";
import { Field } from "@/components/field";
import { Problem } from "@/components/problem";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Label } from "@/components/ui/label";
import { api } from "@/lib/api";
import { useAction } from "@/lib/use-action";

const EXAMPLE = `services:
  web:
    image: nginx
    ports:
      - "8080:80"`;

export function Install({ closed }: { closed: boolean }) {
  const [open, setOpen] = useState(false);
  const queryClient = useQueryClient();
  const { pending, problem, run } = useAction();

  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    run(async () => {
      await api.install({
        name: String(form.get("name")),
        compose: String(form.get("compose")),
        local: form.get("local") === "on",
      });
      await queryClient.invalidateQueries({ queryKey: ["apps"] });
      setOpen(false);
    });
  };

  return (
    <>
      <Button onClick={() => setOpen(true)}>
        <PlusIcon />
        Install app
      </Button>
      <Dialog open={open} onOpenChange={(next) => !pending && setOpen(next)}>
        <DialogContent className="max-h-[90svh] overflow-y-auto sm:max-w-lg">
          <DialogHeader>
            <DialogTitle>Install app</DialogTitle>
            <DialogDescription>From a Docker Compose file.</DialogDescription>
          </DialogHeader>
          <form onSubmit={submit} className="flex min-w-0 flex-col gap-5">
            <Problem>{problem}</Problem>
            <Field
              name="name"
              label="Name"
              placeholder="jellyfin"
              autoComplete="off"
              autoCapitalize="none"
              spellCheck={false}
              pattern="[a-z0-9][a-z0-9\-]{0,62}"
              title="Lowercase letters, numbers and hyphens"
              required
            />
            <div className="flex flex-col gap-2">
              <Label htmlFor="compose">Compose file</Label>
              <textarea
                id="compose"
                name="compose"
                rows={10}
                placeholder={EXAMPLE}
                spellCheck={false}
                required
                className="border-input placeholder:text-mist/60 focus-visible:border-ring focus-visible:ring-ring/50 rounded-3xl border bg-transparent px-4 py-3 font-mono text-sm outline-none focus-visible:ring-[3px]"
              />
            </div>
            {closed ? (
              <label className="flex cursor-pointer items-center gap-3 text-sm font-medium">
                <input
                  type="checkbox"
                  name="local"
                  className="accent-inndigo size-4"
                />
                Allow on my home network
              </label>
            ) : null}
            <Button type="submit" size="lg" disabled={pending}>
              {pending ? "Installing…" : "Install"}
            </Button>
          </form>
        </DialogContent>
      </Dialog>
    </>
  );
}
