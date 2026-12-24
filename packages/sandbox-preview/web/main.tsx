import {useEffect,useState,type FormEvent} from 'react';
import {createRoot} from 'react-dom/client';
import {PageContent} from '../../../apps/studio/web/src/components/PageContent';
import {PanelContentHeader} from '../../../apps/studio/web/src/components/PanelContentHeader';
import {StatusRegion} from '../../../apps/studio/web/src/components/StatusRegion';
import {Button} from '../../../apps/studio/web/src/components/ui/button';
import {Input} from '../../../apps/studio/web/src/components/ui/input';
import {Choice} from '../../../apps/studio/web/src/components/Choice';
import {SettingsField as Field} from '../../../apps/studio/web/src/components/SettingsSection';
import '../../../apps/studio/web/src/index.css';

type Named={id:string;name:string};
/** `wakeWithinMs` is the runtime's own wake bound (PREVIEW_WAKE_WITHIN in system-identity). */
type Session={user:Named;csrfToken:string;organizations:Named[];previewHostPrefix:string;previewDomain:string;wakeWithinMs:number};
type Launch={url:string;ticket:string};
const base='/sandbox-previews';
const unavailable='Preview access is unavailable.';
const POLL_MS=5_000;

/** A refused call; `code` is the stable code from Error in src/lib.rs, when it has one. */
class Refused extends Error{constructor(message:string,readonly status:number,readonly code?:string){super(message);}}
async function call(path:string,csrf?:string,body?:unknown){
  const response=await fetch(`${base}${path}`,{credentials:'same-origin',method:body?'POST':'GET',
    headers:body?{'Content-Type':'application/json','X-Studio-CSRF':csrf||''}:{},body:body?JSON.stringify(body):undefined});
  if(!response.ok){const refusal=await response.json().catch(()=>({}));throw new Refused(refusal.error||unavailable,response.status,refusal.code);}
  return response.status===204?null:response.json();
}

/** Posts a launch ticket to its preview host; the ticket never enters a URL. */
function handOff(session:Session,launch:Launch,target:string){
  const destination=new URL(launch.url);
  const prefix=session.previewHostPrefix;const suffix=`.${session.previewDomain}`;
  const nonce=destination.hostname.startsWith(`${prefix}-`)&&destination.hostname.endsWith(suffix)?destination.hostname.slice(prefix.length+1,-suffix.length):'';
  if(!/^pv(?:-[a-z0-9](?:[a-z0-9-]{0,25}[a-z0-9])?)?$/.test(prefix)||!/^[0-9a-f]{32}$/.test(nonce)||destination.port||destination.username||destination.password||destination.protocol!=='https:'||destination.pathname!=='/__preview/launch'||destination.search||destination.hash||!/^[0-9a-f]{64}$/.test(launch.ticket))throw new Error(unavailable);
  const form=document.createElement('form');form.method='POST';form.action=destination.toString();form.target=target;
  if(target==='_blank')form.rel='noopener';
  const input=document.createElement('input');input.type='hidden';input.name='ticket';input.value=launch.ticket;form.append(input);document.body.append(form);form.submit();form.remove();
  return destination;
}

function Previews(){
  const [session,setSession]=useState<Session|null>(null);
  const [org,setOrg]=useState('');const [conversations,setConversations]=useState<Named[]>([]);const [conversation,setConversation]=useState('');
  const [sandbox,setSandbox]=useState('');const [port,setPort]=useState('8080');const [busy,setBusy]=useState(false);const [error,setError]=useState('');
  const [opened,setOpened]=useState<{host:string;url:string}|null>(null);
  useEffect(()=>{let live=true;call('/session').then(value=>{if(live){setSession(value);setOrg(value.organizations[0]?.id||'');}}).catch(cause=>{if(live)setError(cause.message);});return()=>{live=false;};},[]);
  useEffect(()=>{let live=true;setConversation('');setConversations([]);if(org)call(`/conversations?org_id=${encodeURIComponent(org)}`).then(value=>{if(live){setConversations(value);setConversation(value[0]?.id||'');}}).catch(cause=>{if(live)setError(cause.message);});return()=>{live=false;};},[org]);
  async function open(event:FormEvent){
    event.preventDefault();if(busy||!session)return;setBusy(true);setError('');
    // Open during the gesture so browser popup rules do not discard the later form.
    const target=`preview-${crypto.randomUUID()}`;const popup=window.open('about:blank',target);
    if(popup)popup.opener=null;
    try{
      const launch=await call('/launch',session.csrfToken,{conversation_id:conversation,sandbox_name:sandbox.trim(),port:Number(port),operation_id:crypto.randomUUID()});
      const destination=handOff(session,launch,popup?target:'_blank');
      setOpened({host:destination.hostname,url:destination.origin+'/'});
    }catch(cause){popup?.close();setError((cause as Error).message);}finally{setBusy(false);}
  }
  async function revoke(){if(!opened||busy||!session)return;setBusy(true);setError('');try{await call('/revoke',session.csrfToken,{preview_host:opened.host});setOpened(null);}catch(cause){setError((cause as Error).message);}finally{setBusy(false);}}
  return <PageContent align="start" aria-label="Sandbox previews"><PanelContentHeader title="Sandbox previews" actions={<a href="/">Back to System</a>}/>
    {error&&<p role="alert" className="text-sm text-destructive">{error}</p>}
    {!session?<a href="/auth/login">Sign in</a>:<form className="grid max-w-lg gap-4" onSubmit={event=>void open(event)}>
      <Choice label="Organization" items={session.organizations} value={org} disabled={busy} onValueChange={setOrg}/>
      <Choice label="Conversation" items={conversations} value={conversation} disabled={busy} onValueChange={setConversation}/>
      <Field label="Sandbox"><Input required maxLength={63} pattern="[a-z0-9](?:[a-z0-9]|-)*" value={sandbox} disabled={busy} onChange={event=>setSandbox(event.target.value)}/></Field>
      <Field label="Port"><Input required type="number" min={1} max={65535} value={port} disabled={busy} onChange={event=>setPort(event.target.value)}/></Field>
      <Button type="submit" disabled={busy||!conversation||!sandbox.trim()} className="justify-self-start">Open preview</Button>
    </form>}
    {opened&&<div className="flex items-center gap-3"><a href={opened.url} target="_blank" rel="noopener noreferrer">Open preview</a><Button variant="ghost" disabled={busy} onClick={()=>void revoke()}>Revoke preview</Button></div>}
  </PageContent>;
}

type Opening={phase:'starting'|'opening'}|{phase:'stalled'}|{phase:'failed';message:string};
/** A thread preview's stable link: wake the app, then open it in this tab. */
function OpenPreview({thread,port}:{thread:string;port:number}){
  const [opening,setOpening]=useState<Opening>({phase:'starting'});
  const [attempt,setAttempt]=useState(0);
  useEffect(()=>{
    let live=true;let timer=0;const started=Date.now();
    async function poll(session:Session){
      try{
        const {ready}=await call('/resolve',session.csrfToken,{thread_id:thread,port});
        if(!live)return;
        if(ready){
          setOpening({phase:'opening'});
          const launch=await call('/launch',session.csrfToken,{thread_id:thread,port,operation_id:crypto.randomUUID()});
          if(live)handOff(session,launch,'_self');
          return;
        }
      }catch(cause){
        // A busy Studio or preview service, or a sandbox that is not ready yet, is part of
        // waking. The session cap is not: waiting out the wake does not lift it.
        if(!(cause instanceof Refused&&(cause.status===429||cause.status===503)&&cause.code!=='sessions_full'))throw cause;
      }
      if(!live)return;
      if(Date.now()-started>=session.wakeWithinMs){setOpening({phase:'stalled'});return;}
      setOpening({phase:'starting'});
      timer=window.setTimeout(()=>void poll(session).catch(fail),POLL_MS);
    }
    function fail(cause:unknown){
      if(live)setOpening({phase:'failed',message:(cause as Error).message||unavailable});
    }
    call('/session').then(session=>poll(session),cause=>{
      // The session ended after the page loaded: sign in and come back here.
      if(cause instanceof Refused&&cause.status===403){window.location.assign(`/auth/login?next=${window.location.pathname}`);return;}
      throw cause;
    }).catch(fail);
    return()=>{live=false;window.clearTimeout(timer);};
  },[thread,port,attempt]);
  const retry=()=>{setOpening({phase:'starting'});setAttempt(value=>value+1);};
  return <PageContent width="conversation" className="grid gap-3" aria-label="Open preview">
    {opening.phase==='starting'&&<><PanelContentHeader title="Starting the app"/><StatusRegion className="text-sm text-muted-foreground">The thread's sandbox is waking. It takes longer when it must wait for a free machine.</StatusRegion></>}
    {opening.phase==='opening'&&<><PanelContentHeader title="Opening the app"/><StatusRegion className="text-sm text-muted-foreground">The app is ready.</StatusRegion></>}
    {opening.phase==='stalled'&&<><PanelContentHeader title="The app did not start" actions={<a href="/">Back to System</a>}/><p className="text-sm text-muted-foreground">The app has not started yet. The sandbox may be waiting for a free machine. Try again later.</p><Button className="justify-self-start" onClick={retry}>Try again</Button></>}
    {opening.phase==='failed'&&<><PanelContentHeader title="The preview could not open" actions={<a href="/">Back to System</a>}/><p role="alert" className="text-sm text-destructive">{opening.message}</p><Button variant="ghost" className="justify-self-start" onClick={retry}>Try again</Button></>}
  </PageContent>;
}

const openLink=/^\/sandbox-previews\/open\/([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})\/([1-9][0-9]{0,4})$/.exec(window.location.pathname);
createRoot(document.getElementById('root')!).render(<div className="p-8">{openLink?<OpenPreview thread={openLink[1]} port={Number(openLink[2])}/>:<Previews/>}</div>);
