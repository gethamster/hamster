import { useId, useMemo, useRef, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { usableModelConnection } from './first-model.mjs';
import { useAuth } from './auth/AuthBoundary';
import { settingsQueryKey } from './workspace-query-keys.mjs';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { PanelContentHeader } from './components/PanelContentHeader';
import { PageTabs } from './components/PageTabs';
import { PillPicker } from './components/PillPicker';
import { DividedList } from './components/DividedList';
import { SettingsActions, SettingsRow, SettingsSection, SettingsStatus } from './components/SettingsSection';
import { LoadingPulse } from './components/LoadingPulse';
import { effectiveModel, loadConnectedCodingAgents, loadModelCatalog, loadModelSettings, reasoningLabels, saveCodingAgent, saveModelDefault, saveReasoning, type CodingAgent, type DecisionOptions, type EffectiveModel, type ModelDefault, type ModelRole, type ModelSettings, type ModelSettingsConnection, type ReasoningEffort, type ReasoningOptions, type UnusableConnection } from './model-settings';
import type { ProviderConnection, ProviderScope } from './provider-connections';
import { isTransientError, userMessage } from "./api-errors.mjs";

type Choice = { connectionId: string; modelId: string };
const roles: {id:ModelRole;name:string}[] = [{id:'system',name:'Default'},{id:'discovery',name:'Discovery'},{id:'delivery',name:'Delivery agent'}];
// The Personal tab also offers instance providers; the Instance tab offers only instance providers.
const visibleIn = (tab:ProviderScope,itemScope:ProviderConnection['scope']) => tab==='personal'?itemScope==='personal'||itemScope==='instance':itemScope==='instance';

/** Explain missing providers only when the picker has no selectable connection. */
function unusableNotice(items:UnusableConnection[],tab:ProviderScope) {
  const shown=items.filter(item=>visibleIn(tab,item.scope));
  if(!shown.length)return '';
  const list=new Intl.ListFormat('en',{type:'conjunction'});
  const subscriptions=[...new Set(shown.filter(item=>item.category==='Subscription').map(item=>item.name))];
  const others=[...new Set(shown.filter(item=>item.category!=='Subscription').map(item=>item.name))];
  return [
    subscriptions.length?`${list.format(subscriptions)} ${subscriptions.length>1?'run':'runs'} only as a coding tool in threads.`:'',
    others.length?`${list.format(others)} can’t serve models here yet.`:'',
    'Connect an API key provider to choose models here.',
  ].filter(Boolean).join(' ');
}
const codingAgentNames: Record<CodingAgent,string> = {claude:'Claude Code',codex:'Codex',cursor:'Cursor'};
const emptyChoice: Choice = {connectionId:'',modelId:''};
const key = (scope:ProviderScope,role:ModelRole) => `${scope}:${role}`;
const choice = (defaults:ModelDefault[],scope:ProviderScope,role:ModelRole): Choice => defaults.find(item=>item.scope===scope&&item.role===role)??emptyChoice;

/** `onSaved` receives the settings as saved after each model change, for a page that shows their effect. `roleNames`
 * renames a role's group for a page that speaks plainer words than Settings. */
export function Models({onOpenProviders, scope: fixedScope, embedded = false, onSaved, roleNames}: {onOpenProviders:()=>void; scope?:ProviderScope; embedded?:boolean; onSaved?:(settings:ModelSettings)=>void; roleNames?:Partial<Record<ModelRole,string>>}) {
  const { session } = useAuth();
  const userId = session.user.id;
  const queryClient = useQueryClient();
  const settingsKey = useMemo(() => settingsQueryKey('', '', userId, 'models', 'settings'), [userId]);
  const codingAgentsKey = useMemo(() => settingsQueryKey('', '', userId, 'models', 'coding-agents'), [userId]);
  const [selectedScope,setScope] = useState<ProviderScope>('personal');
  const scope = fixedScope ?? selectedScope;
  // Sparse map of unsaved user edits only; absent entries read from settings.defaults.
  const [drafts,setDrafts] = useState<Record<string,Choice>>({});
  const [error,setError] = useState('');
  const [errorRole,setErrorRole] = useState<ModelRole>();
  const [busy,setBusy] = useState<ModelRole>();
  const applying = useRef(false);

  const settingsQuery = useQuery({
    queryKey: settingsKey,
    queryFn: ({ signal }) => loadModelSettings(signal),
    staleTime: 30_000,
    retry: false,
  });
  const settings = settingsQuery.data;

  const codingAgentsQuery = useQuery({
    queryKey: codingAgentsKey,
    // Without the list, only Automatic is offered.
    queryFn: ({ signal }) => loadConnectedCodingAgents(signal),
    staleTime: 60_000,
    retry: false,
  });
  const connectedAgents = codingAgentsQuery.data ?? [];

  const loading = settingsQuery.isPending || (!settings && settingsQuery.isFetching);
  const loadError = !settings && !settingsQuery.isFetching && settingsQuery.error ? userMessage(settingsQuery.error) : '';
  const retryable = !settings && !settingsQuery.isFetching && settingsQuery.error ? isTransientError(settingsQuery.error) : false;

  async function apply(role:ModelRole, value:Choice) {
    const selected={...value,modelId:value.modelId.trim()};
    if(!settings||applying.current||(selected.connectionId&&(!selected.modelId||settings.connections.find(item=>item.id===selected.connectionId)?.usable===false)))return;
    const previous=choice(settings.defaults,scope,role);
    if(selected.connectionId===previous.connectionId&&selected.modelId===previous.modelId)return;
    const roleKey = key(scope, role);
    applying.current=true;setBusy(role);setError('');setErrorRole(role);
    try {
      await saveModelDefault(scope,role,selected.connectionId,selected.modelId);
      queryClient.setQueryData<ModelSettings>(settingsKey, current => current ? {
        ...current,
        defaults: [
          ...current.defaults.filter(item=>item.scope!==scope||item.role!==role),
          ...(selected.connectionId?[{...selected,scope,role}]:[]),
        ],
      } : current);
      setDrafts(({ [roleKey]: _, ...rest }) => rest);
      // The reasoning levels on offer follow the Discovery model, which this may have changed.
      const fresh=await loadModelSettings().catch(()=>undefined);
      if(fresh){
        queryClient.setQueryData<ModelSettings>(settingsKey, current => current ? {
          ...current,
          reasoning: fresh.reasoning,
          reasoningOptions: fresh.reasoningOptions,
          chiefHasModel: fresh.chiefHasModel,
          administrators: fresh.administrators,
        } : fresh);
        onSaved?.(fresh);
      }
    } catch(failure) {
      setError(userMessage(failure));
      setDrafts(({ [roleKey]: _, ...rest }) => rest);
    } finally {applying.current=false;setBusy(undefined);}
  }
  async function applyReasoning(effort:ReasoningEffort|'') {
    if(!settings||applying.current)return;
    const previous=settings.reasoning.find(item=>item.scope===scope)?.effort??'';
    if(effort===previous)return;
    applying.current=true;setBusy('discovery');setError('');setErrorRole('discovery');
    try {
      await saveReasoning(scope,effort);
      queryClient.setQueryData<ModelSettings>(settingsKey, current => current ? {
        ...current,
        reasoning: [
          ...current.reasoning.filter(item=>item.scope!==scope),
          ...(effort?[{scope,role:'discovery' as const,effort}]:[]),
        ],
      } : current);
    } catch(failure) {
      setError(userMessage(failure));
    } finally {applying.current=false;setBusy(undefined);}
  }
  async function applyCodingAgent(value:string) {
    if(!settings||applying.current)return;
    const codingAgent=(value||null) as CodingAgent|null;
    if(codingAgent===settings.codingAgent)return;
    applying.current=true;setBusy('delivery');setError('');
    try {
      await saveCodingAgent(codingAgent);
      queryClient.setQueryData<ModelSettings>(settingsKey, current => current ? {...current, codingAgent} : current);
    } catch(failure) {
      setError(userMessage(failure));
    } finally {applying.current=false;setBusy(undefined);}
  }
  const connections=settings?.connections.filter(item=>visibleIn(scope,item.scope))??[];
  const notice=settings&&!connections.some(usableModelConnection)?unusableNotice(settings.unusable,scope):'';
  const openProvidersLabel = embedded ? 'Open connections' : 'Open Connections';

  const content = settings && <>
      {scope==='instance'&&!settings.canManageInstance&&<SettingsStatus label="Instance defaults" description="Only an instance administrator can change these defaults." />}
      {/* Personal providers only power the member's own chats and threads; shared work uses instance providers or the installation default. */}
      {scope==='instance'&&settings.canManageInstance&&!notice&&!settings.connections.some(item=>item.scope==='instance'&&item.state==='active'&&item.selected)&&(settings.installationDefault
        ? <SettingsStatus label="Using the installation default" description={`Team chats and other members use ${settings.installationDefault.modelId}. Personal providers apply only to their owner's chats and threads.`} action={<Button variant="secondary" size="sm" onClick={onOpenProviders}>{openProvidersLabel}</Button>} />
        : <SettingsStatus label="No instance model providers" description="Personal providers apply only to their owner's chats and threads. Connect a provider with Entire instance access so team chats and other members have a model." action={<Button variant="secondary" size="sm" onClick={onOpenProviders}>{openProvidersLabel}</Button>} />)}
      {notice&&<SettingsStatus label="Model providers unavailable" description={notice} action={(scope==='personal'||settings.canManageInstance)?<Button variant="secondary" size="sm" onClick={onOpenProviders}>{openProvidersLabel}</Button>:undefined} />}
      <div className="grid gap-6">
        {roles.map(role=>{
          const selected=drafts[key(scope,role.id)]??choice(settings.defaults,scope,role.id);
          const inheritedSettings={...settings,defaults:settings.defaults.filter(item=>item.scope!==scope||item.role!==role.id)};
          const effective=effectiveModel(settings,scope,role.id);
          const effectiveDefault=settings.defaults.find(item=>item.scope===effective?.source&&item.role===role.id)??settings.defaults.find(item=>item.scope===effective?.source&&item.role==='system');
          const effectiveConnection=settings.connections.find(item=>item.id===effectiveDefault?.connectionId);
          return <ModelChoice key={`${scope}:${role.id}`} userId={userId} role={role.id} name={roleNames?.[role.id]??role.name} scope={scope} selected={selected}
            saveError={errorRole===role.id?error:undefined}
            connections={connections} effective={effective} inherited={effectiveModel(inheritedSettings,scope,role.id)} inheritedUnavailable={effectiveConnection?.usable===false} inheritedUnusableMessage={effectiveConnection?.unusableMessage} busy={!!busy||(scope==='instance'&&!settings.canManageInstance)} saving={busy===role.id}
            reasoning={role.id==='discovery'?{value:settings.reasoning.find(item=>item.scope===scope)?.effort??'',options:settings.reasoningOptions[scope],onApply:effort=>void applyReasoning(effort)}:undefined}
            onChange={value=>setDrafts(current=>({...current,[key(scope,role.id)]:value}))}
            onApply={value=>void apply(role.id,value)}/>;
        })}
        {scope==='instance'&&<DecisionsChoice options={settings.decisions} selected={drafts[key('instance','decisions')]??choice(settings.defaults,'instance','decisions')}
          saveError={errorRole==='decisions'?error:undefined}
          busy={!!busy||!settings.canManageInstance} saving={busy==='decisions'}
          onApply={value=>{setDrafts(current=>({...current,[key('instance','decisions')]:value}));void apply('decisions',value);}}/>}
        {scope==='personal'&&<SettingsRow label="Coding agent" description="Threads use this coding agent unless a request names another."
          control={<div className="w-72 max-w-full"><PillPicker variant="field" value={settings.codingAgent??''} ariaLabel="Coding agent" disabled={!!busy}
            options={[{value:'',label:'Automatic'},...connectedAgents.map(agent=>({value:agent.id,label:agent.name})),
              // A saved choice whose subscription was disconnected stays visible.
              ...(settings.codingAgent&&!connectedAgents.some(agent=>agent.id===settings.codingAgent)?[{value:settings.codingAgent,label:`${codingAgentNames[settings.codingAgent]} · not connected`}]:[])]}
            onChange={value=>void applyCodingAgent(value)}/></div>}/>}
      </div>
  </>;

  return <section aria-label="Models" className="grid gap-5" aria-busy={loading||!!busy}>
    {!settings&&!embedded&&<PanelContentHeader title="Models"/>}
    {!settings&&loadError&&<SettingsStatus label={<span role="alert" className="text-destructive">{loadError}</span>} action={retryable&&<Button size="sm" variant="secondary" onClick={()=>void settingsQuery.refetch()}>Try again</Button>}/>}
    {loading&&<LoadingPulse label="Loading models…" />}
    {settings&&(fixedScope ? <>
      {!embedded&&<PanelContentHeader title="Models"/>}
      {content}
    </> : <PageTabs renderHeader={tabs=><PanelContentHeader title="Models" tabs={tabs}/>}
        variant="tabs" ariaLabel="Model settings scope" value={scope} onChange={value=>{setScope(value);setError('');}} items={[
        {value:'personal',label:'Personal',disabled:!!busy},
        {value:'instance',label:'Instance',disabled:!!busy},
      ]}>
      {content}
      </PageTabs>)}
  </section>;
}

function ModelChoice({userId,role,name,scope,selected,connections,effective,inherited,inheritedUnavailable,inheritedUnusableMessage,busy,saving,reasoning,onChange,onApply,saveError}: {
  userId:string;role:ModelRole;name:string;scope:ProviderScope;selected:Choice;connections:ModelSettingsConnection[];effective:EffectiveModel|null;inherited:EffectiveModel|null;inheritedUnavailable:boolean;inheritedUnusableMessage?:string;
  busy:boolean;saving:boolean;saveError?:string;reasoning?:{value:ReasoningEffort|'';options:ReasoningOptions;onApply:(effort:ReasoningEffort|'')=>void};onChange:(choice:Choice)=>void;onApply:(choice:Choice)=>void;
}) {
  const errorId = useId();
  const disabled=busy;
  const provider=connections.find(item=>item.id===selected.connectionId);
  const unavailable=provider?.usable===false;
  const unavailableMessage=unavailable?provider.unusableMessage:!selected.connectionId?inheritedUnusableMessage:undefined;
  const catalogQuery = useQuery({
    queryKey: settingsQueryKey('', '', userId, 'models', 'catalog', selected.connectionId),
    queryFn: ({ signal }) => loadModelCatalog(selected.connectionId, signal),
    enabled: !!selected.connectionId && !unavailable,
    staleTime: 5 * 60_000,
    retry: false,
  });
  const models = catalogQuery.data?.models ?? [];
  const loading = catalogQuery.isLoading || (!catalogQuery.data && catalogQuery.isFetching);
  const catalogError = !catalogQuery.isFetching && catalogQuery.error && !catalogQuery.data ? userMessage(catalogQuery.error) : '';
  const retryable = !catalogQuery.isFetching && catalogQuery.error && !catalogQuery.data ? isTransientError(catalogQuery.error) : false;
  // The trigger shows the model's name; the list adds its ID under it, and search matches either.
  const options:{value:string;label:string;description?:string}[]=models.map(model=>({value:model.id,label:model.name,description:model.name===model.id?undefined:model.id}));
  if(selected.modelId&&!options.some(item=>item.value===selected.modelId))options.unshift({value:selected.modelId,label:selected.modelId});
  const defaultLabel=role!=='system'?'Use default':scope==='personal'?'Use instance default':'Use installation default';
  const fallbackProvider=inherited?.provider==='vertex'?'Vertex AI':inherited?.provider;
  const providerOptions=[{value:'',label:fallbackProvider?`${defaultLabel} · ${fallbackProvider}`:defaultLabel},...connections.map(item=>({value:item.id,label:item.state!=='active'?`${item.name} — Reconnect required`:!item.selected?`${item.name} — Select in Connections`:item.usable===false?`${item.name} — Unavailable`:item.name,disabled:!usableModelConnection(item)}))];
  const sourceLabel=unavailable||(!selected.connectionId&&inheritedUnavailable)?'Unavailable':effective?.source==='personal'?'Personal':effective?.source==='instance'?'Instance':effective?.source==='installation'?'Installation configuration':'Unavailable';
  if(selected.connectionId&&!provider)providerOptions.push({value:selected.connectionId,label:'Unavailable provider',disabled:true});
  return <section className="grid gap-2" aria-label={`${name} model`} aria-describedby={saveError ? errorId : undefined}>
    <SettingsSection label={name} description={role==='delivery'?'Oversees the thread and its coding agent. It does not write the code.':undefined} actions={saving&&<span role="status" className="text-sm text-muted-foreground">Applying…</span>}>
      <DividedList as="div" card>
        <SettingsRow label="Provider" control={<div className="w-72 max-w-full"><PillPicker variant="field" value={selected.connectionId} options={providerOptions} ariaLabel={`${name} provider`} disabled={disabled}
          onChange={connectionId=>{const next={connectionId,modelId:''};onChange(next);if(!connectionId)onApply(next);}}/></div>}/>
        {!selected.connectionId?<SettingsRow label="Model" description={effective ? inheritedUnavailable ? 'Provider unavailable' : `Inherited from ${sourceLabel.toLowerCase()}` : undefined} control={<span className="break-all text-sm">{effective?.modelId??'Installation default unavailable'}</span>}/>:<SettingsRow label="Model" control={<div className="w-72 max-w-full">{loading?<p role="status" className="text-sm text-muted-foreground">Loading models…</p>:models.length>0?
          <PillPicker variant="field" searchable value={selected.modelId} options={options} ariaLabel={`${name} model`} placeholder="Choose model" disabled={disabled||unavailable}
            onChange={modelId=>{const next={...selected,modelId};onChange(next);onApply(next);}}/>
          :<form className="grid gap-2" aria-describedby={saveError ? errorId : undefined} onSubmit={event=>{event.preventDefault();onApply(selected);}}>
            <Input value={selected.modelId} aria-label={`${name} model ID`} placeholder="Model ID" required maxLength={256} disabled={disabled||unavailable}
              onChange={event=>onChange({...selected,modelId:event.target.value})}/>
            <SettingsActions busy={saving} disabled={disabled||unavailable||!selected.modelId.trim()} />
          </form>}</div>}/>}
        {reasoning&&<ReasoningRow name={name} disabled={disabled} {...reasoning}/>}
      </DividedList>
    </SettingsSection>
    {saveError&&<p id={errorId} role="alert" className="text-sm text-destructive">{saveError}</p>}
    {unavailableMessage&&<p role="status" className="text-sm text-muted-foreground">{unavailableMessage}</p>}
    {catalogError&&<div role="alert" className="flex flex-wrap items-center gap-2 text-sm text-destructive"><span>{catalogError}</span>{retryable&&<Button size="sm" variant="secondary" onClick={()=>void catalogQuery.refetch()}>Try again</Button>}</div>}
  </section>;
}

/** Whose OpenRouter key Jev decisions use. The choice is for the whole instance: a channel's decision has no acting person. */
function DecisionsChoice({options,selected,busy,saving,onApply,saveError}: {options:DecisionOptions;selected:Choice;busy:boolean;saving:boolean;saveError?:string;onApply:(choice:Choice)=>void}) {
  const errorId = useId();
  const provider=options.connections.find(item=>item.id===selected.connectionId);
  const platform=selected.connectionId===options.platformConnectionId;
  const models=options.models.filter(model=>platform||model.libraryId===provider?.libraryId);
  const providerOptions=[{value:'',label:'Automatic'},...options.connections.map(item=>({value:item.id,label:item.id===options.platformConnectionId?'Hamster (platform)':item.state!=='active'?`${item.name} — Reconnect required`:!item.selected?`${item.name} — Select in Connections`:item.usable===false?`${item.name} — Unavailable`:item.name,disabled:item.state!=='active'||!item.selected||item.usable===false}))];
  if(selected.connectionId&&!provider)providerOptions.push({value:selected.connectionId,label:'Unavailable provider',disabled:true});
  const source=!selected.connectionId?'Uses the OpenRouter key saved for the organization, else for the instance, else Hamster (platform).'
    :platform?'The model broker’s own OpenRouter key. Hosted instances pay from credits. Standalone and local installs use their own key.'
    :'Your OpenRouter key. You pay OpenRouter. Credits are not used.';
  return <section className="grid gap-2" aria-label="Decisions model" aria-describedby={saveError ? errorId : undefined}>
    <SettingsSection label="Decisions" actions={saving&&<span role="status" className="text-sm text-muted-foreground">Applying…</span>}>
      <DividedList as="div" card>
        <SettingsRow label="Provider" description="Which key Jev decisions use, such as whether the Slack bot speaks." control={<div className="w-72 max-w-full"><PillPicker variant="field" value={selected.connectionId} options={providerOptions} ariaLabel="Decisions provider" disabled={busy}
          onChange={connectionId=>{
            const next={connectionId,modelId:connectionId?(options.models.find(model=>connectionId===options.platformConnectionId||model.libraryId===options.connections.find(item=>item.id===connectionId)?.libraryId)?.id??''):''};
            onApply(next);
          }}/></div>}/>
        {selected.connectionId?<SettingsRow label="Model" control={<div className="w-72 max-w-full"><PillPicker variant="field" value={selected.modelId} options={models.map(model=>({value:model.id,label:model.name,description:model.name===model.id?undefined:model.id}))} ariaLabel="Decisions model" disabled={busy}
          onChange={modelId=>onApply({...selected,modelId})}/></div>}/>
          :<SettingsRow label="Model" description={options.models[0]?`${options.models[0].name} · ${options.models[0].id}`:'No decision model'}/>}
        <SettingsRow label="Billing" description={source}/>
      </DividedList>
    </SettingsSection>
    {saveError&&<p id={errorId} role="alert" className="text-sm text-destructive">{saveError}</p>}
  </section>;
}

/** How much the Discovery model reasons. The levels are the ones the model itself advertises. */
function ReasoningRow({name,value,options,disabled,onApply}: {name:string;value:ReasoningEffort|'';options:ReasoningOptions;disabled:boolean;onApply:(effort:ReasoningEffort|'')=>void}) {
  if(!options.adjustable)return <SettingsRow label="Reasoning" description="Choose a provider and model above to set how much the model reasons."/>;
  if(!options.supported.length)return <SettingsRow label="Reasoning" description="This model does not offer reasoning levels."/>;
  const choices=[{value:'',label:options.default?`Model default · ${reasoningLabels[options.default]}`:'Model default'},
    ...options.supported.map(effort=>({value:effort,label:reasoningLabels[effort]}))];
  // A level saved for an earlier model stays visible, so the person can see it no longer applies.
  if(value&&!options.supported.includes(value))choices.push({value,label:`${reasoningLabels[value]} · not offered by this model`});
  return <SettingsRow label="Reasoning" description="Higher effort gives more thorough answers. It takes longer and uses more of the model budget."
    control={<div className="w-72 max-w-full"><PillPicker variant="field" value={value} options={choices} ariaLabel={`${name} reasoning`} disabled={disabled}
      onChange={effort=>onApply(effort as ReasoningEffort|'')}/></div>}/>;
}
