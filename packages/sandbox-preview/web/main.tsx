import {useEffect,useState,type FormEvent} from 'react';
import {createRoot} from 'react-dom/client';
import {PageContent} from '../../../apps/studio/web/src/components/PageContent';
import {PanelContentHeader} from '../../../apps/studio/web/src/components/PanelContentHeader';
import {Button} from '../../../apps/studio/web/src/components/ui/button';
import {Input} from '../../../apps/studio/web/src/components/ui/input';
import {Choice,Field} from '../../../apps/studio/web/src/admin/AdminControls';
import '../../../apps/studio/web/src/index.css';

type Named={id:string;name:string};
type Session={user:Named;csrfToken:string;organizations:Named[];previewHostPrefix:string;previewDomain:string};
const base='/sandbox-previews';
function Previews(){
  const [session,setSession]=useState<Session|null>(null);
  const [org,setOrg]=useState('');const [conversations,setConversations]=useState<Named[]>([]);const [conversation,setConversation]=useState('');
  const [sandbox,setSandbox]=useState('');const [port,setPort]=useState('8080');const [busy,setBusy]=useState(false);const [error,setError]=useState('');
  const [opened,setOpened]=useState<{host:string;url:string}|null>(null);
  async function request(path:string,body?:unknown){
    const response=await fetch(`${base}${path}`,{credentials:'same-origin',method:body?'POST':'GET',
      headers:body?{'Content-Type':'application/json','X-Studio-CSRF':session?.csrfToken||''}:{},body:body?JSON.stringify(body):undefined});
    if(!response.ok)throw new Error((await response.json().catch(()=>({}))).error||'Preview access is unavailable.');
    return response.status===204?null:response.json();
  }
  useEffect(()=>{let live=true;request('/session').then(value=>{if(live){setSession(value);setOrg(value.organizations[0]?.id||'');}}).catch(cause=>{if(live)setError(cause.message);});return()=>{live=false;};},[]);
  useEffect(()=>{let live=true;setConversation('');setConversations([]);if(org)request(`/conversations?org_id=${encodeURIComponent(org)}`).then(value=>{if(live){setConversations(value);setConversation(value[0]?.id||'');}}).catch(cause=>{if(live)setError(cause.message);});return()=>{live=false;};},[org]);
  async function open(event:FormEvent){
    event.preventDefault();if(busy||!session)return;setBusy(true);setError('');
    // Open during the gesture so browser popup rules do not discard the later form.
    const target=`preview-${crypto.randomUUID()}`;const popup=window.open('about:blank',target);
    if(popup)popup.opener=null;
    try{
      const launch=await request('/launch',{conversation_id:conversation,sandbox_name:sandbox.trim(),port:Number(port),operation_id:crypto.randomUUID()});
      const destination=new URL(launch.url);
      const prefix=session.previewHostPrefix;const suffix=`.${session.previewDomain}`;
      const nonce=destination.hostname.startsWith(`${prefix}-`)&&destination.hostname.endsWith(suffix)?destination.hostname.slice(prefix.length+1,-suffix.length):'';
      if(!/^(?:pv|pv-r[0-9a-f]{12})$/.test(prefix)||!/^[0-9a-f]{32}$/.test(nonce)||destination.port||destination.username||destination.password||destination.protocol!=='https:'||destination.pathname!=='/__preview/launch'||destination.search||destination.hash||!/^[0-9a-f]{64}$/.test(launch.ticket))throw new Error('Preview access is unavailable.');
      const form=document.createElement('form');form.method='POST';form.action=destination.toString();form.target=popup?target:'_blank';
      if(!popup)form.rel='noopener';
      const input=document.createElement('input');input.type='hidden';input.name='ticket';input.value=launch.ticket;form.append(input);document.body.append(form);form.submit();form.remove();
      setOpened({host:destination.hostname,url:destination.origin+'/'});
    }catch(cause){popup?.close();setError((cause as Error).message);}finally{setBusy(false);}
  }
  async function revoke(){if(!opened||busy)return;setBusy(true);setError('');try{await request('/revoke',{preview_host:opened.host});setOpened(null);}catch(cause){setError((cause as Error).message);}finally{setBusy(false);}}
  return <PageContent align="start" aria-label="Sandbox previews"><PanelContentHeader title="Sandbox previews" actions={<a href="/">Back to System</a>}/>
    {error&&<p role="alert" className="text-sm text-destructive">{error}</p>}
    {!session?<a href="/auth/login">Sign in</a>:<form className="grid max-w-lg gap-4" onSubmit={event=>void open(event)}>
      <Choice label="Organization" aria-label="Organization" items={session.organizations} value={org} disabled={busy} onChange={event=>setOrg(event.target.value)}/>
      <Choice label="Conversation" aria-label="Conversation" items={conversations} value={conversation} disabled={busy} onChange={event=>setConversation(event.target.value)}/>
      <Field label="Sandbox"><Input required maxLength={63} pattern="[a-z0-9](?:[a-z0-9]|-)*" value={sandbox} disabled={busy} onChange={event=>setSandbox(event.target.value)}/></Field>
      <Field label="Port"><Input required type="number" min={1} max={65535} value={port} disabled={busy} onChange={event=>setPort(event.target.value)}/></Field>
      <Button type="submit" disabled={busy||!conversation||!sandbox.trim()} className="justify-self-start">Open preview</Button>
    </form>}
    {opened&&<div className="flex items-center gap-3"><a href={opened.url} target="_blank" rel="noopener noreferrer">Open preview</a><Button variant="ghost" disabled={busy} onClick={()=>void revoke()}>Revoke preview</Button></div>}
  </PageContent>;
}
createRoot(document.getElementById('root')!).render(<Previews/>);
