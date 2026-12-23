import { useContext } from "react";
import { Button } from "./components/ui/button";
import type { Handoff } from "./SignalsHandoff";
import { SignalScope, useSignalRead } from "./signals-requests";

/** Investigate on a trace or metric. It runs through the project's incident hand-off, so while that is off this says
 * so in its place. When the hand-off cannot be read, Investigate stays and the server answers. */
export function SignalInvestigate({ base, onInvestigate }: { base: string; onInvestigate: () => void }) {
  const { projectId } = useContext(SignalScope);
  const handoff = useSignalRead<Handoff>(`${base}/handoff`);
  if (handoff.data?.on === false) {
    const settings = <a className="underline underline-offset-4" href={`#settings/projects/${encodeURIComponent(projectId)}/telemetry`}>Telemetry settings</a>;
    return <p className="m-0 text-meta text-muted-foreground">Investigate is off for this project. {handoff.data.canManage
      ? <>Turn on “Analyze new incidents” in {settings}.</>
      : <>A member who manages this project’s access can turn on “Analyze new incidents” in {settings}.</>}</p>;
  }
  return <Button className="self-start" size="sm" variant="outline" disabled={handoff.loading} onClick={onInvestigate}>Investigate</Button>;
}
