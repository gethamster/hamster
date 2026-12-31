import { useEffect, useId, useMemo, useRef, useState, type ReactNode } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Cloud, Plug, Terminal } from 'lucide-react';
import { useAuth } from './auth/AuthBoundary';
import { settingsQueryKey } from './workspace-query-keys.mjs';
import { Button } from './components/ui/button';
import { BackButton } from './components/BackButton';
import { CopyValue } from './components/CopyValue';
import { ListRow } from './components/ListRow';
import { Textarea } from './components/ui/textarea';
import { Input } from './components/ui/input';
import { PanelContentHeader } from './components/PanelContentHeader';
import { PanelAddAction } from './components/PanelAddAction';
import { PillPicker } from './components/PillPicker';
import { PageTabs } from './components/PageTabs';
import { SearchInput } from './components/SearchInput';
import { DetailRow } from './components/DetailRow';
import { ConfirmInline } from './components/ConfirmInline';
import { DividedList } from './components/DividedList';
import { SettingsRow, SettingsSection, SettingsStatus, SettingsActions } from './components/SettingsSection';
import { LoadingPulse } from './components/LoadingPulse';
import { Field, formClass, reloadWarning } from './admin/AdminControls';
import { cancelProviderSignIn, changeProvider, connectProvider, loadProviders, providerSignInStatus, startProviderSignIn, submitProviderSignInCode, type LibraryProvider, type ProviderConnection, type ProviderScope, type ProviderSignIn } from './provider-connections';
import { failedReadOutcome, isAccessRefusal, userMessage } from "./api-errors.mjs";
import { toast } from './components/ui/sonner';
import { runAction } from './run-action';
import { openAuthorizationWindow } from './authorization-window.mjs';
import { loadModelSettings } from './model-settings';

const icon = (category: string) => category === 'Subscription' ? <Terminal size={18}/> : category === 'Cloud' ? <Cloud size={18}/> : <Plug size={18}/>;
export type ProvidersHeader = { title: ReactNode; actions?: ReactNode };

export function Providers({ scope: fixedScope, embedded = false, onHeaderChange, onOpenInstance }: {
  scope?: ProviderScope;
  embedded?: boolean;
  onHeaderChange?: (header: ProvidersHeader | null) => void;
  onOpenInstance?: () => void;
} = {}) {
  const { session } = useAuth();
  const userId = session.user.id;
  const queryClient = useQueryClient();
  const providersKey = useMemo(() => settingsQueryKey('', '', userId, 'providers'), [userId]);
  const modelSettingsKey = useMemo(() => settingsQueryKey('', '', userId, 'models', 'settings'), [userId]);
  const [adding,setAdding] = useState(false);
  const [search,setSearch] = useState('');
  const [provider,setProvider] = useState<LibraryProvider|null>(null);
  const [existing,setExisting] = useState<ProviderConnection>();
  const [method,setMethod] = useState('');
  const [selectedScope,setScope] = useState<ProviderScope>(fixedScope ?? 'personal');
  // Legacy organization connections retain their existing explicit reconnect destination.
  const scope = existing?.scope === 'organization' ? selectedScope : fixedScope ?? selectedScope;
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
  const errorId=useId();
  const [code,setCode] = useState('');
  const signInWindow = useRef<Window|null>(null);
  const operation = useRef(crypto.randomUUID());
  const mounted = useRef(true);
  const busyRef = useRef(false);

  // A refusal drops the list and any open form until a good load; a later non-refusal failure leaves it on screen.
  function refuse(failure:unknown) {
    queryClient.setQueryData(providersKey, null);
    setRefusal(userMessage(failure));
    setLoadError('');
    close();
    setSignIn(undefined);
  }
  function readFailed(failure:unknown,started:boolean) {
    const shown = queryClient.getQueryData(providersKey) != null;
    const outcome=failedReadOutcome(failure,{shown,started});
    if(outcome==='refused')refuse(failure);
    else if(outcome==='in-place')setLoadError(userMessage(failure));
    else if(outcome==='toast')reloadWarning('providers','providers:reload',failure);
  }

  const providersQuery = useQuery<Awaited<ReturnType<typeof loadProviders>> | null>({
    queryKey: providersKey,
    staleTime: 30_000,
    retry: false,
    refetchOnWindowFocus: false,
    queryFn: async ({ signal }) => {
      try {
        const next = await loadProviders(signal);
        if (mounted.current && !signal.aborted) {
          setLoadError('');
          setRefusal('');
          setExisting(current => current ? next.connections.find(connection => connection.id === current.id) ?? current : undefined);
        }
        return next;
      } catch (failure) {
        if (mounted.current && !signal.aborted) {
          readFailed(failure, false);
        }
        throw failure;
      }
    },
  });
  const data = providersQuery.data ?? null;

  const modelSettingsQuery = useQuery({
    queryKey: modelSettingsKey,
    queryFn: ({ signal }) => loadModelSettings(signal),
    enabled: (providersQuery.data?.connections.length ?? 0) > 0,
    staleTime: 30_000,
    retry: false,
  });

  const transportNotices = useMemo(() => {
    const connections = modelSettingsQuery.data?.connections;
    if (modelSettingsQuery.isError || !data?.connections.length || !connections) return [];
    return [...new Set(
      connections
        .filter(connection => (!fixedScope || connection.scope === fixedScope) && connection.usable === false && connection.unusableReason === 'hosted_provider_transport_not_configured')
        .flatMap(connection => connection.unusableMessage ? [connection.unusableMessage] : []),
    )];
  }, [data?.connections.length, modelSettingsQuery.data?.connections, modelSettingsQuery.isError, fixedScope]);

  const providersQueryRef = useRef(providersQuery);
  providersQueryRef.current = providersQuery;
  const modelSettingsQueryRef = useRef(modelSettingsQuery);
  modelSettingsQueryRef.current = modelSettingsQuery;

  useEffect(() => {
    mounted.current = true;
    const onVisibilityChange = () => {
      if (!document.hidden && !busyRef.current) {
        void providersQueryRef.current.refetch({ throwOnError: true, cancelRefetch: false })
          .then(result => {
            if (result.data?.connections.length) {
              void modelSettingsQueryRef.current.refetch({ cancelRefetch: false });
            }
          })
          .catch(() => undefined);
      }
    };
    document.addEventListener('visibilitychange', onVisibilityChange);
    return () => {
      mounted.current = false;
      document.removeEventListener('visibilitychange', onVisibilityChange);
    };
  }, []);

  useEffect(() => {
    setLoadError('');
    setRefusal('');
  }, [providersKey]);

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
    return()=>{setSaving(false);controller.abort();clearTimeout(timer);signInWindow.current?.close();void cancelProviderSignIn(attemptId).catch(()=>{});};
  },[attemptId]);

  // The reload after a successful change: its failure is not the change's failure.
  async function reload() {
    void queryClient.invalidateQueries({ queryKey: settingsQueryKey('', '', userId, 'models') });
    await providersQuery.refetch({ throwOnError: true }).catch(failure=>{if(mounted.current)readFailed(failure,true);});
  }
  async function act(work:()=>Promise<void>,toastId?:string) {if(busyRef.current)return;busyRef.current=true;setBusy(true);setError('');setOversizedFile(undefined);try{await runAction(work,{toastId,onFormError:message=>{if(mounted.current)setError(message);},describe:async failure=>{let message=userMessage(failure);try{await providersQuery.refetch({ throwOnError: true });}catch(readFailure){if(isAccessRefusal(readFailure))refuse(readFailure);else message=`${message} Could not refresh provider status.`;}return message;}});}finally{busyRef.current=false;if(mounted.current)setBusy(false);}}
  // Shows only the server's answer for this one connection until the reload confirms it; a finished revoke comes back 'revoked', which the list omits.
  function applied({state,...changed}:Omit<ProviderConnection,'state'>&{state:ProviderConnection['state']|'revoked'}) {
    queryClient.setQueryData<Awaited<ReturnType<typeof loadProviders>> | null>(providersKey, current=>current&&{...current,connections:state==='revoked'?current.connections.filter(item=>item.id!==changed.id):current.connections.some(item=>item.id===changed.id)?current.connections.map(item=>item.id===changed.id?{...changed,state}:item):[...current.connections,{...changed,state}]});
  }
  async function disconnect(connection:ProviderConnection) { await act(async()=>{try{applied(await changeProvider(connection,'revoke'));}finally{setRemoving(undefined);}await reload();},'providers:disconnect'); }
  function close() {setProvider(null);setAdding(false);setExisting(undefined);setValues({});setRemoving(undefined);setError('');setOversizedFile(undefined);}
  function choose(item:LibraryProvider, connection?:ProviderConnection) {
    const selected=item.methods.find(method=>method.id===connection?.method)??item.methods[0];
    setProvider(item);setExisting(connection);setMethod(selected.id);setName(connection?.name??item.name);
    setScope(connection?.scope==='organization'?'personal':fixedScope??(connection?.scope==='instance'?'instance':'personal'));
    setValues(Object.fromEntries(selected.fields.map(field=>[field.id,connection?.configuration[field.id]??field.defaultValue])));
    operation.current=crypto.randomUUID();setError('');setOversizedFile(undefined);
  }
  const selectedMethod=provider?.methods.find(item=>item.id===method);
  const library = data?.library.filter(item => !item.capability || item.capability === 'inference') ?? [];
  const matches=library.filter(item=>`${item.name} ${item.category}`.toLowerCase().includes(search.toLowerCase()));
  const listed = data?.connections.filter(connection => (!connection.capability || connection.capability === 'inference') && (!fixedScope || connection.scope === fixedScope)) ?? [];
  const legacy = fixedScope === 'instance' ? data?.connections.filter(connection => connection.scope === 'organization') ?? [] : [];
  const hasInstanceProviders = data?.connections.some(connection => connection.scope === 'instance' && (!connection.capability || connection.capability === 'inference'));
  const signingIn=!!signIn;
  async function beginSignIn(){
    // A blocked popup keeps this page, which takes the code back; "Open sign-in" opens the link.
    const popup=openAuthorizationWindow();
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
  const canAdd = !!data && (fixedScope !== 'instance' || data.canManageInstance);
  const header: ProvidersHeader = {
    title: provider || adding ? <div className="flex min-w-0 items-center gap-2"><BackButton label={embedded ? 'Back to connections' : 'Back to providers'} disabled={busy || signingIn} onClick={close} /><h2 className="panel-title-typography">{provider ? `${existing ? (existing.reconnect || existing.state !== 'active' ? 'Reconnect' : 'Update') : 'Connect'} ${provider.name}` : 'Provider library'}</h2></div> : embedded ? 'Inference' : 'Providers',
    actions: !provider && !adding && <PanelAddAction label="Add provider" open={false} navigation disabled={busy || !canAdd} onToggle={() => { setAdding(true); setSearch(''); }} />,
  };
  useEffect(() => {
    if (embedded) onHeaderChange?.(header);
  }, [embedded, onHeaderChange, provider, adding, existing, busy, signingIn, canAdd]);
  useEffect(() => () => { if (embedded) onHeaderChange?.(null); }, [embedded, onHeaderChange]);
  const connectionRow = (connection: ProviderConnection) => {
      const item=library.find(item=>item.id===connection.libraryId);
      return <DetailRow key={connection.id} icon={icon(item?.category??'API')} title={connection.name} meta={<>{!connection.unused&&connection.name!==(item?.name??connection.libraryId)&&<>{item?.name??connection.libraryId} · </>}{!fixedScope&&<>{connection.scope==='personal'?'Just me':connection.scope==='instance'?'Entire instance':'Organization'} · </>}{connection.state==='active'?(connection.selected?'Connected':'Available'):connection.state==='revoking'?'Disconnect pending':connection.unused?'Not connected':'Reconnect required'}{connection.unused&&<> · {connection.unused}</>}</>} actions={connection.canManage&&removing!==connection.id&&<>
        {connection.state==='active'&&!connection.selected&&!connection.unused&&<Button variant="secondary" size="sm" disabled={busy} onClick={()=>void act(async()=>{applied(await changeProvider(connection,'select'));await reload();},'providers:use')}>Use provider</Button>}
        {connection.state!=='revoking'&&item&&<Button variant="secondary" size="sm" disabled={busy} onClick={()=>choose(item,connection)}>{connection.reconnect||connection.state!=='active'||item.methods.find(method=>method.id===connection.method)?.flow==='oauth'?'Reconnect':'Replace credentials'}</Button>}
        <Button variant="secondary" size="sm" disabled={busy} onClick={()=>connection.state==='revoking'?void disconnect(connection):setRemoving(connection.id)}>{connection.state==='revoking'?'Retry disconnect':'Disconnect'}</Button>
      </>} panel={removing===connection.id&&<ConfirmInline label={`Disconnect ${connection.name}`} message={`Disconnect ${connection.name}? You cannot undo this.`} confirmLabel={busy?'Disconnecting…':'Disconnect'} busy={busy}
        onConfirm={()=>void disconnect(connection)} onCancel={()=>setRemoving(undefined)}/>}/>;
  };
  return <section aria-label="Providers" className="grid gap-5" aria-busy={busy}>
    {!embedded && <PanelContentHeader {...header} />}
    {(refusal||loadError||(!provider&&error))&&<p role="alert" className="text-sm text-destructive">{refusal||loadError||error}</p>}
    {!adding&&!provider&&transportNotices.map(message=><SettingsStatus key={message} label="Provider transport unavailable" description={message} />)}
    {!data && !refusal && !loadError && <LoadingPulse label="Loading providers…" />}
    {!data && !refusal && loadError && <Button variant="secondary" size="sm" className="justify-self-start" onClick={()=>{setLoadError('');void providersQuery.refetch({ throwOnError: true }).catch(failure=>{if(mounted.current)readFailed(failure,true);});}}>Try again</Button>}
    {adding&&!provider&&<>
      {!!library.length && <SearchInput label="Search providers" value={search} autoFocus onChange={setSearch}/>}
      {data && !library.length && <SettingsStatus label="No providers available" />}
      {data && library.length > 0 && !matches.length && <SettingsStatus label="No matching providers" />}
      <DividedList as="div" card role="group" aria-label="Provider library">
        {matches.map(item=><ListRow key={item.id} icon={icon(item.category)} title={item.name} subtitle={item.category} onClick={()=>choose(item)}/>)}
      </DividedList>
    </>}
    {provider&&selectedMethod&&<form className={formClass} aria-describedby={error ? errorId : undefined} autoComplete="off" onSubmit={event=>{event.preventDefault();if(selectedMethod.flow==='oauth'){void (signIn?submitCode():beginSignIn());return;}void act(async()=>{applied(await connectProvider(provider,method,scope,name,values,operation.current,existing));close();await reload();});}}>
      {error&&<p id={errorId} role="alert" className="text-sm text-destructive">{error}</p>}
      {provider.methods.length>1&&!existing&&<PageTabs ariaLabel="Connection method" value={method} onChange={value=>{const next=provider.methods.find(item=>item.id===value)!;setMethod(value);setValues(Object.fromEntries(next.fields.map(field=>[field.id,field.defaultValue])));operation.current=crypto.randomUUID();}} items={provider.methods.map(item=>({value:item.id,label:item.name,disabled:busy||signingIn}))}/>}
      <Field label="Name"><Input value={name} maxLength={120} disabled={busy||signingIn} readOnly={!!existing} required onChange={event=>setName(event.target.value)}/></Field>
      {((!fixedScope&&(data?.canManageInstance||existing?.scope==='instance'))||existing?.scope==='organization')&&<SettingsRow label={existing?.scope==='organization'?'Reconnect access':'Access'} control={<PageTabs ariaLabel="Provider access" value={scope} onChange={setScope} items={[
        {value:'personal',label:'Just me',disabled:busy||signingIn||!!existing&&!existing.reconnect},
        {value:'instance',label:'Entire instance',disabled:busy||signingIn||!!existing&&!existing.reconnect||!data?.canManageInstance},
      ]}/>}/>}
      {selectedMethod.instruction&&<p className="text-sm text-muted-foreground">{selectedMethod.instruction}</p>}
      {selectedMethod.flow!=='oauth'&&selectedMethod.fields.map(field=><Field key={field.id} label={field.label}>{field.choices?.length ? <PillPicker variant="field" ariaLabel={field.label} value={values[field.id]??field.defaultValue} onChange={value=>setValues({...values,[field.id]:value})} options={field.choices} disabled={busy||!!existing&&!existing.reconnect}/> : field.multiline
        ? <div className="grid gap-2"><Textarea aria-label={field.label} value={values[field.id]??''} rows={5} spellCheck={false} autoComplete="off" required={field.required} disabled={busy} className="font-mono text-xs" onChange={event=>setValues({...values,[field.id]:event.target.value})}/><Input aria-label="Choose JSON file" type="file" accept=".json,application/json" disabled={busy} onChange={event=>{const file=event.target.files?.[0];if(file){if(file.size>65536){setOversizedFile(field.id);return;}void file.text().then(text=>setValues(current=>({...current,[field.id]:text})));}}}/>{oversizedFile===field.id&&<p role="alert" className="text-sm text-destructive">Choose a JSON file smaller than 64 KiB.</p>}</div>
        : <Input value={values[field.id]??''} type={field.secret?'password':'text'} required={field.required} disabled={busy} readOnly={!!existing&&!existing.reconnect&&!field.secret} maxLength={65536} autoComplete="off" spellCheck={false} onChange={event=>setValues({...values,[field.id]:event.target.value})}/>}</Field>)}
      {signIn&&(saving
        ? <p role="status" className="text-sm">Signed in with {provider.name}. Saving to your workspace…</p>
        : <div className="grid gap-2"><p role="status" className="text-sm">Finish signing in with {provider.name}.</p>{signIn.userCode&&<CopyValue value={signIn.userCode} label="Code" toastId="providers:copy-code"/>}<a href={signIn.authorizationUrl} target="_blank" rel="noopener noreferrer" className="w-fit text-sm underline underline-offset-4">Open sign-in</a></div>)}
      {signIn?.codeEntry&&<Field label={`Paste the code from ${provider.name}`}><Input value={code} required disabled={busy} maxLength={4096} autoComplete="off" spellCheck={false} onChange={event=>setCode(event.target.value)}/></Field>}
      <SettingsActions><Button type="button" size="sm" variant="ghost" disabled={busy||saving} onClick={()=>signingIn?void cancelSignIn().then(()=>toast.dismiss('providers:cancel-sign-in'),failure=>toast.error(userMessage(failure),{id:'providers:cancel-sign-in'})):close()}>Cancel</Button>{(!signingIn||signIn?.codeEntry&&!saving)&&<Button type="submit" size="sm" disabled={busy}>{busy?'Connecting…':signingIn?'Continue':selectedMethod.flow==='oauth'?`Sign in with ${provider.name}`:existing&&!existing.reconnect?'Save':'Connect'}</Button>}</SettingsActions>
    </form>}
    {!adding && !provider && data && !listed.length && !legacy.length && <SettingsStatus label="No providers connected" description={fixedScope === 'personal' && hasInstanceProviders && data.canManageInstance && onOpenInstance ? <>
      Personal connections override instance providers for your chats and threads.{' '}<a href="#settings/instance-inference" className="underline underline-offset-4" onClick={event => { event.preventDefault(); onOpenInstance(); }}>View instance providers</a>
    </> : undefined} />}
    {!adding && !provider && <>
      {listed.length > 0 && <SettingsSection><DividedList card>{listed.map(connectionRow)}</DividedList></SettingsSection>}
      {legacy.length > 0 && <SettingsSection label="Organization connections"><DividedList card>{legacy.map(connectionRow)}</DividedList></SettingsSection>}
    </>}
  </section>;
}
