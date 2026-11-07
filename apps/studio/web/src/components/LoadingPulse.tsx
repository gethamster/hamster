import { HamsterLogo } from "./HamsterLogo";
import { StatusRegion } from "./StatusRegion";

/**
 * A page's or region's cold load: the Hamster mark, pulsing (static under reduced motion).
 * It fills and centres in a flex parent. `label` is what screen readers hear.
 * Action and inline busy states keep their own text.
 */
export function LoadingPulse({ label }: { label: string }) {
  return <div className="flex flex-1 items-center justify-center py-12">
    <span className="flex size-10 items-center justify-center text-muted-foreground/40 animate-pulse motion-reduce:animate-none">
      <HamsterLogo />
    </span>
    <StatusRegion className="sr-only">{label}</StatusRegion>
  </div>;
}
