import { useEffect, useState } from 'react';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { PanelContentHeader } from './components/PanelContentHeader';
import { PageTabs } from './components/PageTabs';
import { PillPicker } from './components/PillPicker';
import { DividedList } from './components/DividedList';
import { SettingsRow, SettingsSection } from './components/SettingsSection';
import { loadModelCatalog, loadModelSettings, saveModelDefault, type AvailableModel, type ModelDefault, type ModelRole, type ModelSettings } from './model-settings';
import type { ProviderConnection, ProviderScope } from './provider-connections';

type Choice = { connectionId: string; modelId: string };
const roles: {id:ModelRole;name:string}[] = [{id:'system',name:'System'},{id:'discovery',name:'Discovery'},{id:'delivery',name:'Delivery'}];
const modelProviders = new Set(['openrouter','tuara','openai','anthropic','gcp']);
const emptyChoice: Choice = {connectionId:'',modelId:''};
const key = (scope:ProviderScope,role:ModelRole) => `${scope}:${role}`;
const choice = (defaults:ModelDefault[],scope:ProviderScope,role:ModelRole): Choice => defaults.find(item=>item.scope===scope&&item.role===role)??emptyChoice;

function inherited(settings:ModelSettings,scope:ProviderScope,role:ModelRole) {
  const candidate = (scope==='personal'?settings.defaults.find(item=>item.scope==='instance'&&item.role===role):undefined)
    ?? settings.defaults.find(item=>item.scope==='instance'&&item.role==='system');
  if(!candidate)return 'Installation default';
  const provider = settings.connections.find(item=>item.id===candidate.connectionId);
  return `${provider?.name??'Unavailable provider'} · ${candidate.modelId}`;
}

export function Models() {
  const [settings,setSettings] = useState<ModelSettings>();
  const [scope,setScope] = useState<ProviderScope>('personal');
  const [drafts,setDrafts] = useState<Record<string,Choice>>({});
  const [error,setError] = useState('');
  const [busy,setBusy] = useState<ModelRole>();
  const [saved,setSaved] = useState<ModelRole>();
  const [loading,setLoading] = useState(true);
  useEffect(()=>{
    const controller = new AbortController();
    void loadModelSettings(controller.signal).then(value=>{
      setSettings(value);
      setDrafts(Object.fromEntries(value.defaults.map(item=>[key(item.scope,item.role),{connectionId:item.connectionId,modelId:item.modelId}])));
    }).catch(failure=>{if(!controller.signal.aborted)setError((failure as Error).message);})
      .finally(()=>{if(!controller.signal.aborted)setLoading(false);});
    return()=>controller.abort();
  },[]);

  async function save(role:ModelRole) {
    if(!settings||busy)return;
    const selected=drafts[key(scope,role)]??emptyChoice;
    setBusy(role);setError('');setSaved(undefined);
    try {
      await saveModelDefault(scope,role,selected.connectionId,selected.modelId.trim());
      setSettings(current=>current?{...current,defaults:[
        ...current.defaults.filter(item=>item.scope!==scope||item.role!==role),
        ...(selected.connectionId?[{...selected,modelId:selected.modelId.trim(),scope,role}]:[]),
      ]}:current);
      setDrafts(current=>({...current,[key(scope,role)]:{...selected,modelId:selected.modelId.trim()}}));
      setSaved(role);
    } catch(failure) {setError((failure as Error).message);}
    finally {setBusy(undefined);}
  }

  return <section aria-label="Models" className="grid gap-5" aria-busy={loading||!!busy}>
    <PanelContentHeader title="Models"/>
    {error&&<p role="alert" className="text-sm text-destructive">{error}</p>}
    {loading&&<p role="status" className="text-sm text-muted-foreground">Loading models…</p>}
    {settings&&<>
      <SettingsSection><DividedList as="div" card><SettingsRow label="Access" description={scope==='personal'?'Personal choices apply to private work. Shared work uses instance defaults.':undefined} control={<PageTabs ariaLabel="Model defaults access" value={scope} onChange={value=>{setScope(value);setSaved(undefined);setError('');}} items={[
        {value:'personal',label:'Just me',disabled:!!busy},
        {value:'instance',label:'Entire instance',disabled:!!busy||!settings.canManageInstance},
      ]}/>}/></DividedList></SettingsSection>
      <div className="grid gap-6">
        {roles.map(role=>{
          const selected=drafts[key(scope,role.id)]??emptyChoice;
          const original=choice(settings.defaults,scope,role.id);
          const connections=settings.connections.filter(item=>item.state==='active'&&item.selected&&modelProviders.has(item.libraryId)&&(scope==='personal'?item.scope==='personal'||item.scope==='instance':item.scope==='instance'));
          return <ModelChoice key={`${scope}:${role.id}`} role={role.id} name={role.name} scope={scope} selected={selected}
            connections={connections} inherited={inherited(settings,scope,role.id)} busy={!!busy} saving={busy===role.id} saved={saved===role.id}
            changed={selected.connectionId!==original.connectionId||selected.modelId.trim()!==original.modelId}
            onChange={value=>{setDrafts(current=>({...current,[key(scope,role.id)]:value}));setSaved(undefined);}}
            onSave={()=>void save(role.id)}/>;
        })}
      </div>
    </>}
  </section>;
}

function ModelChoice({role,name,scope,selected,connections,inherited,busy,saving,saved,changed,onChange,onSave}: {
  role:ModelRole;name:string;scope:ProviderScope;selected:Choice;connections:ProviderConnection[];inherited:string;
  busy:boolean;saving:boolean;saved:boolean;changed:boolean;onChange:(choice:Choice)=>void;onSave:()=>void;
}) {
  const [models,setModels] = useState<AvailableModel[]>([]);
  const [loading,setLoading] = useState(false);
  const [error,setError] = useState('');
  const disabled=busy||(scope==='personal'&&role==='system');
  const provider=connections.find(item=>item.id===selected.connectionId);
  useEffect(()=>{
    setModels([]);setError('');
    if(!selected.connectionId)return;
    const controller = new AbortController();
    setLoading(true);
    void loadModelCatalog(selected.connectionId,controller.signal)
      .then(value=>setModels(value.models))
      .catch(failure=>{if(!controller.signal.aborted)setError((failure as Error).message);})
      .finally(()=>{if(!controller.signal.aborted)setLoading(false);});
    return()=>controller.abort();
  },[selected.connectionId]);
  const options=models.map(model=>({value:model.id,label:`${model.name} · ${model.id}`}));
  if(selected.modelId&&!options.some(item=>item.value===selected.modelId))options.unshift({value:selected.modelId,label:selected.modelId});
  const defaultLabel=scope==='personal'?'Use instance default':role==='system'?'Use installation default':'Use System default';
  const providerOptions=[{value:'',label:defaultLabel},...connections.map(item=>({value:item.id,label:item.name}))];
  if(selected.connectionId&&!provider)providerOptions.push({value:selected.connectionId,label:'Unavailable provider'});
  const sharedSystem=scope==='personal'&&role==='system';
  return <form className="grid gap-2" onSubmit={event=>{event.preventDefault();onSave();}} aria-label={`${name} model`}>
    <SettingsSection label={name} actions={!sharedSystem&&<>{saved&&<span role="status" className="text-sm text-muted-foreground">Saved</span>}<Button type="submit" size="sm" disabled={disabled||!changed||!!selected.connectionId&&(!provider||!selected.modelId.trim()||loading)}>{saving?'Saving…':'Save'}</Button></>}>
      <DividedList as="div" card>
        {sharedSystem?<SettingsRow label={inherited} description="System uses instance defaults."/>:<>
          <SettingsRow label="Provider" control={<div className="w-72 max-w-full"><PillPicker variant="field" value={selected.connectionId} options={providerOptions} ariaLabel={`${name} provider`} disabled={disabled}
            onChange={connectionId=>onChange({connectionId,modelId:''})}/></div>}/>
          {!selected.connectionId?<SettingsRow label="Model" description={inherited}/>:<SettingsRow label="Model" control={<div className="w-72 max-w-full">{loading?<p role="status" className="text-sm text-muted-foreground">Loading models…</p>:models.length>0?
            <PillPicker variant="field" searchable value={selected.modelId} options={options} ariaLabel={`${name} model`} placeholder="Choose model" disabled={disabled}
              onChange={modelId=>onChange({...selected,modelId})}/>
            :<Input value={selected.modelId} aria-label={`${name} model ID`} placeholder="Model ID" required maxLength={256} disabled={disabled}
              onChange={event=>onChange({...selected,modelId:event.target.value})}/>}</div>}/>}
        </>}
      </DividedList>
    </SettingsSection>
    {error&&<p role="alert" className="text-sm text-destructive">{error}</p>}
  </form>;
}
