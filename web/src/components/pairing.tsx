import type { Remote } from "@/lib/api";

export const Waiting = (props: {
  pairing: NonNullable<Remote["pairing"]>;
  fingerprint: string | null;
}) => (
  <div className="flex flex-col gap-5">
    <p className="text-mist text-pretty">
      Open innatical Cloud and approve this code. Check that the fingerprint matches.
    </p>
    <div className="flex flex-wrap gap-x-14 gap-y-5">
      <div className="flex flex-col gap-1">
        <p className="text-mist text-sm">Code</p>
        <p className="font-display text-4xl">{props.pairing.code}</p>
      </div>
      <div className="flex flex-col gap-1">
        <p className="text-mist text-sm">Fingerprint</p>
        <p className="font-mono text-lg leading-10">{props.fingerprint}</p>
      </div>
    </div>
  </div>
);
