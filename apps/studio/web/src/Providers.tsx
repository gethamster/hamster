import { useEffect, useRef, useState } from 'react';
import { ArrowLeft, Cloud, Copy, Plug, Terminal } from 'lucide-react';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { PanelContentHeader } from './components/PanelContentHeader';
import { PanelAddAction } from './components/PanelAddAction';
import { PageTabs } from './components/PageTabs';
import { SearchInput } from './components/SearchInput';
import { DetailRow } from './components/DetailRow';
import { ConfirmInline } from './components/ConfirmInline';
import { DividedList } from './components/DividedList';
import { SettingsRow, SettingsSection, SettingsStatus } from './components/SettingsSection';
import { LoadingPulse } from './components/LoadingPulse';
import { Field, formClass } from './admin/AdminControls';
import { cancelProviderSignIn, changeProvider, connectProvider, loadProviders, providerSignInStatus, startProviderSignIn, submitProviderSignInCode, type LibraryProvider, type ProviderConnection, type ProviderScope, type ProviderSignIn } from './provider-connections';
import { singleFlight } from './single-flight.mjs';
import { failedReadOutcome, userMessage } from "./api-errors.mjs";
import { toast } from './components/ui/sonner';
import { loadModelSettings } from './model-settings';

const icon = (category: string) => category === 'Subscription' ? <Terminal size={18}/> : category === 'Cloud' ? <Cloud size={18}/> : <Plug size={18}/>;
export function Providers() {
  const [data,setData] = useState<Awaited<ReturnType<typeof loadProviders>>|null>(null);
  const [transportNotices,setTransportNotices] = useState<string[]>([]);
  const [adding,setAdding] = useState(false);
  const [search,setSearch] = useState('');
  const [provider,setProvider] = useState<LibraryProvider|null>(null);
  const [existing,setExisting] = useState<ProviderConnection>();
  const [method,setMethod] = useState('');
  const [scope,setScope] = useState<ProviderScope>('personal');
  const [name,setName] = useState('');
  const [values,setValues] = useState<Record<string,string>>({});
  const [busy,setBusy] = useState(false);
  // The connect/update form's rejection, shown at the form.
  const [error,setError] = useState('');
  // Why no providers are shown: the first load failed (Try again), or a read was refused and the list was dropped (no retry can pass).
  const [loadError,setLoadError] = useState('');
  const [refusal,setRefusal] = useState('');
  const [oversizedFile,setOversizedFile] = useState<string>();
  const [removing,setRemoving] = useState<string>();
  const [signIn,setSignIn] = useState<ProviderSignIn>();
  // Sign-in finished and the credentials are being saved to the workspace.
  const [saving,setSaving] = useState(false);
  const [copied,setCopied] = useState(false);
  const [code,setCode] = useState('');
  const signInWindow = useRef<Window|null>(null);
  const operation = useRef(crypto.randomUUID());
  const mounted = useRef(true);
  const busyRef = useRef(false);
  const loadGeneration = useRef(0);
  // The poll's closure can't read `data`; this says whether providers are on screen.
  const shown = useRef(false);
  useEffect(()=>{ const controller=new AbortController(); mounted.current=true;
    const poll=singleFlight(()=>refresh(controller.signal).catch(failure=>{if(!controller.signal.aborted)readFailed(failure,false);}));
    const load=()=>{if(!document.hidden && !busyRef.current)void poll();};
    void poll();
    const timer=window.setInterval(load,10000); document.addEventListener('visibilitychange',load);
    return()=>{mounted.current=false;controller.abort();window.clearInterval(timer);document.removeEventListener('visibilitychange',load);};},[]);
  // Keyed by the attempt, not the object: a retry's new link keeps the same attempt.
  const attemptId=signIn?.attemptId;
  useEffect(()=>{
    if(!attemptId)return;
    const controller=new AbortController();
    let timer:ReturnType<typeof setTimeout>|undefined;
    async function poll(){
      try {
        const result=await providerSignInStatus(attemptId!,controller.signal);
        if(controller.signal.aborted)return;
        if(result.status==='connected') {signInWindow.current?.close();setSignIn(undefined);close();await reload();return;}
        if(result.status==='cancelled') {signInWindow.current?.close();setSignIn(undefined);return;}
        setSaving(result.status==='saving');
        if(result.status==='error')throw new Error(result.message||'Sign-in didn’t finish. Try again.');
        timer=setTimeout(()=>void poll(),1000);
      }catch(failure){if(!controller.signal.aborted){setSignIn(undefined);signInWindow.current?.close();setError(userMessage(failure));}}
    }
    void poll();
    return()=>{setSaving(false);setCopied(false);controller.abort();clearTimeout(timer);signInWindow.current?.close();void cancelProviderSignIn(attemptId).catch(()=>{});};
  },[attemptId]);
  async function refresh(signal?: AbortSignal) {
    const generation=++loadGeneration.current;
    const next=await loadProviders(signal);
    if(mounted.current&&!signal?.aborted&&generation===loadGeneration.current){
      shown.current=true;setData(next);setLoadError('');setRefusal('');
      setExisting(current=>current?next.connections.find(connection=>connection.id===current.id)??current:undefined);
    }
    const settings=next.connections.length?await loadModelSettings(signal).catch(()=>undefined):undefined;
    const connections=settings?.connections;
    if(mounted.current&&!signal?.aborted&&generation===loadGeneration.current){
      setTransportNotices([...new Set(connections?.filter(connection=>connection.usable===false&&connection.unusableReason==='hosted_provider_transport_not_configured').flatMap(connection=>connection.unusableMessage?[connection.unusableMessage]:[])??[])]);
    }
  }
  // A refusal drops the list and any open form until a good load; a later non-refusal failure leaves it on screen.
  function refuse(failure:unknown) {shown.current=false;setData(null);setTransportNotices([]);setRefusal(userMessage(failure));close();setSignIn(undefined);}
  function readFailed(failure:unknown,started:boolean) {
    const outcome=failedReadOutcome(failure,{shown:shown.current,started});
    if(outcome==='refused')refuse(failure);
    else if(outcome==='in-place')setLoadError(userMessage(failure));
    else if(outcome==='toast')toast.warning(userMessage(failure),{id:'providers:reload'});
  }
  // The reload after a successful change: its failure is not the change's failure.
  async function reload() {await refresh().catch(failure=>{if(mounted.current)readFailed(failure,true);});}
  // Without a toast id the failure belongs to the connect/update form and shows there.
  async function act(work:()=>Promise<void>,toastId?:string) {if(busyRef.current)return;busyRef.current=true;setBusy(true);setError('');setOversizedFile(undefined);try{await work();}catch(failure){let message=userMessage(failure);try{await refresh();}catch(readFailure){if(failedReadOutcome(readFailure,{shown:shown.current,started:true})==='refused')refuse(readFailure);else message=`${message} Could not refresh provider status.`;}if(toastId)toast.error(message,{id:toastId});else if(mounted.current)setError(message);}finally{busyRef.current=false;if(mounted.current)setBusy(false);}}
  // Shows the server's changed connection before the reload confirms it. A finished revoke comes back 'revoked', which the list omits; one connection is selected per slot and scope.
  function applied({state,...changed}:Omit<ProviderConnection,'state'>&{state:ProviderConnection['state']|'revoked'}) {
    if(state==='revoked'){setData(current=>current&&{...current,connections:current.connections.filter(item=>item.id!==changed.id)});return;}
    const updated={...changed,state};
    setData(current=>{
      if(!current)return current;
      const slot=(item:ProviderConnection)=>current.library.find(entry=>entry.id===item.libraryId)?.slot;
      const connections=current.connections.map(item=>item.id===updated.id?updated:updated.selected&&item.selected&&item.scope===updated.scope&&slot(item)===slot(updated)?{...item,selected:false}:item);
      return {...current,connections:current.connections.some(item=>item.id===updated.id)?connections:[...connections,updated]};
    });
  }
  async function disconnect(connection:ProviderConnection) { await act(async()=>{try{applied(await changeProvider(connection,'revoke'));}finally{setRemoving(undefined);}await reload();},'providers:action'); }
  function close() {setProvider(null);setAdding(false);setExisting(undefined);setValues({});setRemoving(undefined);setError('');setOversizedFile(undefined);}
  function choose(item:LibraryProvider, connection?:ProviderConnection) {
    const selected=item.methods.find(method=>method.id===connection?.method)??item.methods[0];
    setProvider(item);setExisting(connection);setMethod(selected.id);setName(connection?.name??item.name);
    setScope(connection?.scope==='instance'?'instance':'personal');
    setValues(Object.fromEntries(selected.fields.map(field=>[field.id,connection?.configuration[field.id]??field.defaultValue])));
    operation.current=crypto.randomUUID();setError('');setOversizedFile(undefined);
  }
  const selectedMethod=provider?.methods.find(item=>item.id===method);
  const signingIn=!!signIn;
  async function beginSignIn(){
    const popup=window.open('about:blank','_blank');
    if(popup)popup.opener=null;
    signInWindow.current=popup;
    await act(async()=>{try{
      const attempt=await startProviderSignIn(provider!,method,scope,name,operation.current,existing);
      if(popup)popup.location.href=attempt.authorizationUrl;
      setCode('');
      setSignIn(attempt);
    }catch(failure){popup?.close();throw failure;}});
  }
  async function submitCode(){
    if(!signIn)return;
    await act(async()=>{
      const result=await submitProviderSignInCode(signIn.attemptId,code);
      setCode('');
      if(result.status==='retry'){setSignIn(current=>current&&{...current,authorizationUrl:result.authorizationUrl});setError(result.message);}
    });
  }
  async function cancelSignIn(){if(signIn)await cancelProviderSignIn(signIn.attemptId);signInWindow.current?.close();setSignIn(undefined);}
  return <section aria-label="Providers" className="grid gap-5" aria-busy={busy}>
    <PanelContentHeader title={provider ? `${existing?(existing.reconnect||existing.state!=='active'?'Reconnect':'Update'):'Connect'} ${provider.name}` : adding?'Provider library':'Providers'} actions={provider||adding
      ? <Button variant="ghost" size="icon-sm" aria-label="Back to providers" disabled={busy||signingIn} onClick={close}><ArrowLeft size={16}/></Button>
      : <PanelAddAction label="Add provider" open={false} navigation disabled={busy||!data} onToggle={()=>{setAdding(true);setSearch('');}} />}/>
    {(refusal||error||loadError)&&<p role="alert" className="text-sm text-destructive">{refusal||error||loadError}</p>}
    {!adding&&!provider&&transportNotices.map(message=><SettingsStatus key={message} label="Provider transport unavailable" description={message} />)}
    {!data && !refusal && !loadError && <LoadingPulse label="Loading providers…" />}
    {!data && !refusal && loadError && <Button variant="secondary" size="sm" className="justify-self-start" onClick={()=>{setLoadError('');void refresh().catch(failure=>readFailed(failure,true));}}>Try again</Button>}
    {adding&&!provider&&<>
      <SearchInput label="Search providers" value={search} autoFocus onChange={setSearch}/>
      {data && !data.library.length && <SettingsStatus label="No providers available" />}
      {data && data.library.length > 0 && !data.library.some(item=>`${item.name} ${item.category}`.toLowerCase().includes(search.toLowerCase())) && <SettingsStatus label="No matching providers" />}
      <div role="group" className="grid grid-cols-1 gap-2 sm:grid-cols-2" aria-label="Provider library">
        {data?.library.filter(item=>`${item.name} ${item.category}`.toLowerCase().includes(search.toLowerCase())).map(item=><Button key={item.id} variant="outline" className="h-auto justify-start gap-3 rounded-xl px-4 py-3 text-left" onClick={()=>choose(item)}>
          {icon(item.category)}<span className="grid gap-0.5"><span>{item.name}</span><span className="text-xs font-normal text-muted-foreground">{item.category}</span></span>
        </Button>)}
      </div>
    </>}
    {provider&&selectedMethod&&<form className={formClass} autoComplete="off" onSubmit={event=>{event.preventDefault();if(selectedMethod.flow==='oauth'){void (signIn?submitCode():beginSignIn());return;}void act(async()=>{applied(await connectProvider(provider,method,scope,name,values,operation.current,existing));close();await reload();});}}>
      {provider.methods.length>1&&!existing&&<PageTabs ariaLabel="Connection method" value={method} onChange={value=>{const next=provider.methods.find(item=>item.id===value)!;setMethod(value);setValues(Object.fromEntries(next.fields.map(field=>[field.id,field.defaultValue])));operation.current=crypto.randomUUID();}} items={provider.methods.map(item=>({value:item.id,label:item.name,disabled:busy||signingIn}))}/>}
      <Field label="Name"><Input value={name} maxLength={120} disabled={busy||signingIn} readOnly={!!existing} required onChange={event=>setName(event.target.value)}/></Field>
      <SettingsRow label="Access" control={<PageTabs ariaLabel="Provider access" value={scope} onChange={setScope} items={[
        {value:'personal',label:'Just me',disabled:busy||signingIn||!!existing&&!existing.reconnect},
        {value:'instance',label:'Entire instance',disabled:busy||signingIn||!!existing&&!existing.reconnect||!data?.canManageInstance},
      ]}/>}/>
      {selectedMethod.instruction&&<p className="text-sm text-muted-foreground">{selectedMethod.instruction}</p>}
      {selectedMethod.flow!=='oauth'&&selectedMethod.fields.map(field=><Field key={field.id} label={field.label}>{field.multiline
        ? <div className="grid gap-2"><textarea aria-label={field.label} value={values[field.id]??''} rows={5} spellCheck={false} autoComplete="off" required={field.required} disabled={busy} className="w-full resize-y rounded-lg border border-input bg-transparent px-3 py-2 font-mono text-xs outline-none" onChange={event=>setValues({...values,[field.id]:event.target.value})}/><label className="justify-self-start text-sm"><span className="cursor-pointer underline underline-offset-4">Choose JSON file</span><input type="file" accept=".json,application/json" className="sr-only" disabled={busy} onChange={event=>{const file=event.target.files?.[0];if(file){if(file.size>65536){setOversizedFile(field.id);return;}void file.text().then(text=>setValues(current=>({...current,[field.id]:text})));}}}/></label>{oversizedFile===field.id&&<p role="alert" className="text-sm text-destructive">Choose a JSON file smaller than 64 KiB.</p>}</div>
        : <Input value={values[field.id]??''} type={field.secret?'password':'text'} required={field.required} disabled={busy} readOnly={!!existing&&!existing.reconnect&&!field.secret} maxLength={65536} autoComplete="off" spellCheck={false} onChange={event=>setValues({...values,[field.id]:event.target.value})}/>}</Field>)}
      {signIn&&(saving
        ? <p role="status" className="text-sm">Signed in with {provider.name}. Saving to your workspace…</p>
        : <div className="grid gap-2"><p role="status" className="text-sm">Finish signing in with {provider.name}.</p>{signIn.userCode&&<div className="flex items-center gap-2"><code className="text-sm">{signIn.userCode}</code><Button type="button" size="sm" variant="ghost" onClick={()=>void navigator.clipboard.writeText(signIn.userCode!).then(()=>setCopied(true),()=>{setCopied(false);toast.error('Copy failed. Select the code and copy it.',{id:'providers:copy-code'});})}><Copy size={14}/>{copied?'Copied':'Copy code'}</Button></div>}<a href={signIn.authorizationUrl} target="_blank" rel="noopener noreferrer" className="w-fit text-sm underline underline-offset-4">Open sign-in</a></div>)}
      {signIn?.codeEntry&&<Field label={`Paste the code from ${provider.name}`}><Input value={code} required disabled={busy} maxLength={4096} autoComplete="off" spellCheck={false} onChange={event=>setCode(event.target.value)}/></Field>}
      <div className="settings-form-actions">{(!signingIn||signIn?.codeEntry&&!saving)&&<Button type="submit" size="sm" disabled={busy}>{busy?'Connecting…':signingIn?'Continue':selectedMethod.flow==='oauth'?`Sign in with ${provider.name}`:existing&&!existing.reconnect?'Save':'Connect'}</Button>}<Button type="button" size="sm" variant="ghost" disabled={busy||saving} onClick={()=>signingIn?void cancelSignIn().catch(failure=>toast.error(userMessage(failure),{id:'providers:sign-in'})):close()}>Cancel</Button></div>
    </form>}
    {!adding&&!provider&&data&&!data.connections.length&&<SettingsStatus label="No providers connected" />}
    {!adding&&!provider&&<SettingsSection><DividedList card>{data?.connections.map(connection=>{
      const item=data.library.find(item=>item.id===connection.libraryId);
      return <DetailRow key={connection.id} icon={icon(item?.category??'API')} title={connection.name} meta={<>{item?.name??connection.libraryId} · {connection.scope==='personal'?'Just me':connection.scope==='instance'?'Entire instance':'Team'} · {connection.state==='active'?(connection.selected?'Connected':'Available'):connection.state==='revoking'?'Disconnect pending':'Reconnect required'}</>} actions={connection.canManage&&removing!==connection.id&&<>
        {connection.state==='active'&&!connection.selected&&<Button variant="secondary" size="sm" disabled={busy} onClick={()=>void act(async()=>{applied(await changeProvider(connection,'select'));await reload();},'providers:action')}>Use provider</Button>}
        {connection.state!=='revoking'&&item&&<Button variant="secondary" size="sm" disabled={busy} onClick={()=>choose(item,connection)}>{connection.reconnect||connection.state!=='active'||item.methods.find(method=>method.id===connection.method)?.flow==='oauth'?'Reconnect':'Replace credentials'}</Button>}
        <Button variant="secondary" size="sm" disabled={busy} onClick={()=>connection.state==='revoking'?void disconnect(connection):setRemoving(connection.id)}>{connection.state==='revoking'?'Retry disconnect':'Disconnect'}</Button>
      </>} panel={removing===connection.id&&<ConfirmInline label={`Disconnect ${connection.name}`} message={`Disconnect ${connection.name}? You cannot undo this.`} confirmLabel={busy?'Disconnecting…':'Disconnect'} busy={busy}
        onConfirm={()=>void disconnect(connection)} onCancel={()=>setRemoving(undefined)}/>}/>;
    })}</DividedList></SettingsSection>}
  </section>;
}
