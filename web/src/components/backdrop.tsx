import { cn } from "@/lib/utils";

const LINES = 14;
const SLOPE =
  "M-30 685 L132.9 145.8 C141.2 118.9 160.5 95.7 186 83.7 L900 -247";

export function Lines(props: { viewBox: string; className?: string }) {
  return (
    <svg
      aria-hidden="true"
      viewBox={props.viewBox}
      preserveAspectRatio="xMidYMid slice"
      className={cn("pointer-events-none", props.className)}
      fill="none"
      strokeWidth="1.6"
      shapeRendering="geometricPrecision"
    >
      <g transform="translate(580 46) scale(1.775)">
        {Array.from({ length: LINES }, (_, index) => (
          <path
            key={index}
            d={SLOPE}
            transform={`translate(${index * 24.8} ${index * 9})`}
            stroke={`color-mix(in oklch, var(--color-inndigo) ${Math.max(8, 100 - index * 6.8)}%, var(--background))`}
          />
        ))}
      </g>
    </svg>
  );
}

export const Backdrop = () => (
  <Lines
    viewBox="0 0 1600 1000"
    className="bg-background fixed inset-0 -z-10 size-full"
  />
);
