import Logo from "@/components/logo";

export function Wordmark({ product = "OS" }: { product?: string | null }) {
  return (
    <span className="font-display inline-block text-[1.75rem] leading-none whitespace-nowrap">
      <Logo
        seam={26}
        className="mr-[0.2em] inline-block h-[0.84em] w-auto align-[-0.06em] text-inndigo"
      />
      innatical
      {product ? (
        <>
          <span className="bg-inndigo mx-[0.3em] inline-block h-[0.84em] w-[0.075em] -skew-x-[16.8deg] rounded-full align-[-0.06em]" />
          <span className="font-medium">{product}</span>
        </>
      ) : null}
    </span>
  );
}
