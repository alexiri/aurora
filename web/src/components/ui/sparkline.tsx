import { cn } from "@/lib/utils";

const BAR = 2;
const GAP = 1;
const HEIGHT = 20;

/**
 * (P6-FRIC-3, `14 §Page patterns`) A small inline bar graph of daily counts, oldest first, in tokens (both themes). It
 * is an image whose name is the text alternative: `label`, then every value ("Reports per day, last 30 days: 0, 2, …").
 * A day with nothing keeps a 1 px mark, so the span of days stays visible.
 */
export function Sparkline({ values, label, className }: { values: readonly number[]; label: string; className?: string }) {
  const max = Math.max(1, ...values);
  const width = Math.max(1, values.length * (BAR + GAP) - GAP);
  return (
    <svg
      role="img"
      aria-label={`${label}: ${values.join(", ")}`}
      viewBox={`0 0 ${width} ${HEIGHT}`}
      width={width}
      height={HEIGHT}
      className={cn("inline-block max-w-full align-middle", className)}
    >
      {values.map((v, i) => {
        const h = v > 0 ? Math.max(2, (v / max) * HEIGHT) : 1;
        return <rect key={i} x={i * (BAR + GAP)} y={HEIGHT - h} width={BAR} height={h} className={v > 0 ? "fill-accent" : "fill-line-strong"} />;
      })}
    </svg>
  );
}
