import type { BuildRequest, BuildChoices } from "../knowledge-types";
import { Button } from "./ui/button";

export function DecisionBuildActions({ choices, disabled, onBuild }: {
  choices: BuildChoices;
  disabled: boolean;
  onBuild: (request: BuildRequest) => void;
}) {
  return <div className="flex w-full flex-wrap items-center justify-end gap-2">
    <Button variant="outline" disabled={disabled} onClick={() => onBuild({ threadId: choices.threadId, destination: "cloud" })}>Accept &amp; build</Button>
    {choices.local
      ? <Button variant="outline" disabled={disabled} onClick={() => onBuild({ threadId: choices.threadId, destination: "local" })}>Accept &amp; build locally</Button>
      : <p className="w-full text-end text-xs text-muted-foreground">No local agent is connected. Connect an agent in Settings to build locally.</p>}
  </div>;
}
