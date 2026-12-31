import { useContext } from "react";
import { Button } from "./components/ui/button";
import type { Handoff } from "./SignalsHandoff";
import { SignalScope, useSignalRead } from "./signals-requests";

/** Investigations run through the project's incident hand-off. While that is off or has stopped, `notice` says so and
 * takes the place of the button that asks for one. When the hand-off cannot be read there is none, and the server answers. */
export function useInvestigateNotice(base: string | null) {
  const { projectId } = useContext(SignalScope);
  const handoff = useSignalRead<Handoff>(base && `${base}/handoff`);
  return { notice: investigateNotice(handoff.data, projectId), loading: handoff.loading };
}

function investigateNotice(handoff: Handoff | null, projectId: string) {
  const settings = <a className="underline underline-offset-4" href={`#settings/projects/${encodeURIComponent(projectId)}/telemetry`}>Telemetry settings</a>;
  if (handoff?.on === false) {
    return <p className="m-0 text-meta text-muted-foreground">Investigate is off for this project. {handoff.canManage
      ? <>Turn on “Analyze new incidents” in {settings}.</>
      : <>A member who manages this project’s access can turn on “Analyze new incidents” in {settings}.</>}</p>;
  }
  // Signals and cursor stops don't require restarting the hand-off; these two do.
  if (handoff?.on && (handoff.stopped === "connection" || handoff.stopped === "access")) {
    return <p className="m-0 text-meta text-muted-foreground">Investigate has stopped for this project. {handoff.operator
      ? <>See why in {settings}.</> : handoff.canManage
      ? <>If you can create work and run agents here, press Restart beside “Analyze new incidents” in {settings}.</>
      : <>A member who can manage access, create work and run agents here can press Restart beside “Analyze new incidents” in {settings}.</>}</p>;
  }
  return null;
}

/** Investigate on a trace or metric. */
export function SignalInvestigate({ base, onInvestigate }: { base: string; onInvestigate: () => void }) {
  const { notice, loading } = useInvestigateNotice(base);
  return notice ?? <Button className="self-start" size="sm" variant="outline" disabled={loading} onClick={onInvestigate}>Investigate</Button>;
}
