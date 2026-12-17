import { useEffect, useRef, useState } from 'react';
import { SettingsRow } from './components/SettingsSection';
import { DividedList } from './components/DividedList';
import { StatusRegion } from './components/StatusRegion';
import { chooseSlackDirectMessages, loadSlackDirectMessages, type SlackDirectMessages as State } from './chat';
import { askProjectText, directMessagesHelp, HOME_ONLY, slackNotificationLevels } from './slack-direct-messages.mjs';
import { levelMeaning, NotificationLevel, type NotificationLevelInfo, type NotificationProfile } from './NotificationLevel';
import { userMessage } from './api-errors.mjs';

/** The member's own Slack notification profile: the setting `/hamster dm off|on` writes. Hidden when the organization has no Slack app that sends direct messages. */
export function SlackDirectMessages({ orgId, levels, projectName, onChanged }: { orgId: string; levels?: NotificationLevelInfo[]; projectName?: string | null; onChanged?: () => void }) {
  const [state, setState] = useState<State | null>(null);
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState('');
  const mounted = useRef(false);
  const generation = useRef(0);

  useEffect(() => {
    mounted.current = true;
    const current = ++generation.current;
    setState(null); setFailure(''); setBusy(false);
    const controller = new AbortController();
    loadSlackDirectMessages(orgId, controller.signal).then(next => { if (mounted.current && !controller.signal.aborted && current === generation.current) setState(next); }).catch(() => undefined);
    return () => { mounted.current = false; controller.abort(); };
  }, [orgId]);

  async function choose(profile: NotificationProfile) {
    const current = ++generation.current;
    setBusy(true); setFailure('');
    try {
      const next = await chooseSlackDirectMessages(orgId, profile);
      if (mounted.current && current === generation.current) { setState(next); onChanged?.(); }
    } catch (error) {
      if (mounted.current && current === generation.current) setFailure(userMessage(error));
    } finally { if (mounted.current && current === generation.current) setBusy(false); }
  }

  if (!state?.installed) return null;
  const profile = state.profile ?? 'balanced';
  const slackLevels = slackNotificationLevels(levels);
  const meaning = state.linked ? levelMeaning(slackLevels, profile) : directMessagesHelp(state);
  const askProject = state.projectName || projectName || '';
  const project = askProjectText(askProject);
  const description = <>
    {meaning && <span className="block">{meaning}</span>}
    {project && <span className="block">Asks run in {askProject}. An admin changes that project in <a className="underline underline-offset-2" href="#settings/organization-agents">Organization → Agents</a>.</span>}
  </>;
  return <DividedList card>
    <SettingsRow label="Slack direct messages" description={description} htmlFor={`slack-direct-messages-${orgId}`}
      control={<NotificationLevel id={`slack-direct-messages-${orgId}`} levels={slackLevels} noneLabel={HOME_ONLY} value={profile} disabled={busy || !state.linked} onChange={next => void choose(next)} />}>
      {failure && <StatusRegion className="text-destructive">{failure}</StatusRegion>}
    </SettingsRow>
  </DividedList>;
}
