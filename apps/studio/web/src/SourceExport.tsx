import { SettingsActions, SettingsSection } from './components/SettingsSection';
import {repositoryLabel} from './repository-label.mjs';
import {useEffect,useId,useRef,useState} from 'react';
import {Upload} from 'lucide-react';
import {request} from './api';
import {Field, formClass, reloadWarning} from './admin/AdminControls';
import {PanelAddAction} from './components/PanelAddAction';
import {Button} from './components/ui/button';
import {Input} from './components/ui/input';
import {PillPicker} from './components/PillPicker';
import {ConfirmInline} from './components/ConfirmInline';
import {DetailRow} from './components/DetailRow';
import {DividedList} from './components/DividedList';
import {runAction} from './run-action';
import {exportHost,linkedExport} from './source-export-prefill.mjs';
import {PRODUCT_NAME} from './product-name.mjs';

export type ExportKind = 'github'|'gitlab'|'bitbucket'|'gitea';
export type SourceExportState = {repositoryId:string;kind:ExportKind;remote:string;state:'pending'|'current'|'failed'|'diverged';detail:string|null;pullRequestDetail?:string|null;pushedSha:string|null;updatedAt:string};
type Refresh = (report?:(failure:unknown)=>void)=>Promise<boolean>;

export const kindLabel:Record<ExportKind,string> = {github:'GitHub',gitlab:'GitLab',bitbucket:'Bitbucket',gitea:'Gitea or Forgejo'};
export const kinds = Object.keys(kindLabel) as ExportKind[];
const POLL_MS = 4000;

/** Export of each selected Our Git repository to another Git host. Shows nothing without repositories. */
export function SourceExports({base,repositories,available,exports,refresh}:{base:string;repositories:{repositoryId:string;fullName:string}[];available:boolean;exports:SourceExportState[];refresh:Refresh}) {
 const pending = exports.some(item=>item.state==='pending');
 // Re-reads the status until no export is pending. A failed background read says nothing.
 // `refresh` is a new function on each render; the ref keeps one timer running across renders.
 const latest=useRef(refresh);latest.current=refresh;
 useEffect(()=>{if(!pending)return;const timer=setInterval(()=>void latest.current(),POLL_MS);return()=>clearInterval(timer)},[pending]);
 // A link from an agent fills the form for the first repository; the person still enters the token and saves.
 const [prefill]=useState(()=>linkedExport(base) as {kind:ExportKind;remote:string}|null);
 if(!repositories.length)return null;
 if(!available)return null;
 return <SettingsSection label="Remote repositories" description={<>When a managed thread submits a change for review, {PRODUCT_NAME} pushes its branch and opens a remote pull request. Review and merge in {PRODUCT_NAME}. After a merge in {PRODUCT_NAME}, the remote base branch fast-forwards to the same commit. Changes on the remote are not read back.</>}>
  <DividedList card>{repositories.map(repo=><ExportRow key={repo.repositoryId} path={`${base}/our-git/repositories/${repo.repositoryId}/export`} name={repositoryLabel(repo.fullName)} current={exports.find(item=>item.repositoryId===repo.repositoryId)} prefill={repo.repositoryId===repositories[0].repositoryId?prefill:null} refresh={refresh}/>)}</DividedList>
 </SettingsSection>;
}

function ExportRow({path,name,current,prefill,refresh}:{path:string;name:string;current?:SourceExportState;prefill:{kind:ExportKind;remote:string}|null;refresh:Refresh}) {
 const [form,setForm]=useState(!!prefill);const [removing,setRemoving]=useState(false);const [busy,setBusy]=useState(false);const [error,setError]=useState('');
 const [kind,setKind]=useState<ExportKind>(prefill?.kind??current?.kind??'github');const [remote,setRemote]=useState(prefill?.remote??current?.remote??'');const [token,setToken]=useState('');
 const errorId=useId();
 const showForm=form;
 async function connect(){
  setBusy(true);setError('');
  const outcome=await runAction(async()=>{await request(path,{method:'PUT',body:JSON.stringify({kind,remote:remote.trim(),token})})},{onFormError:setError,onUncertain:setError});
  if(outcome==='ok'){setToken('');setForm(false);await refresh(failure=>reloadWarning('remote repository settings','source:export-reload',failure))}
  setBusy(false);
 }
 async function remove(){
  setBusy(true);setError('');
  const outcome=await runAction(async()=>{await request(path,{method:'DELETE'})},{toastId:'source:export-remove',onUncertain:setError});
  if(outcome==='ok'){setRemoving(false);setRemote('');setKind('github');await refresh(failure=>reloadWarning('remote repository settings','source:export-reload',failure))}
  setBusy(false);
 }
 const meta=current&&<>
  <span className="block">{kindLabel[current.kind]}: {current.remote}</span>
  {current.state==='pending'&&<span role="status" className="block">First push in progress…</span>}
  {current.state==='current'&&<span className="block">Up to date{current.pushedSha&&<> ({current.pushedSha.slice(0,7)})</>}</span>}
  {(current.state==='failed'||current.state==='diverged')&&current.detail&&<span role="alert" className="block text-destructive">{current.detail}</span>}
  {current.pullRequestDetail&&<span role="alert" className="block text-destructive">{current.pullRequestDetail}</span>}
 </>;
 const actions=!current?<PanelAddAction label="Connect remote" open={form} disabled={busy} onToggle={()=>{setForm(!form);setToken('');setError('')}}/>:!form&&!removing&&<><Button variant="ghost" size="sm" disabled={busy} onClick={()=>{setError('');setKind(current.kind);setRemote(current.remote);setToken('');setForm(true)}}>Replace</Button><Button variant="ghost" size="sm" disabled={busy} onClick={()=>setRemoving(true)}>Disconnect</Button></>;
 return <DetailRow icon={<Upload size={16}/>} title={name} meta={meta||'Not connected'} actions={actions}
  panel={removing&&<ConfirmInline label="Disconnect remote" message={`${PRODUCT_NAME} stops pushing ${name} to this host. The repository there stays as it is.`} confirmLabel="Disconnect remote" busy={busy} onCancel={()=>{setRemoving(false);setError('')}} onConfirm={()=>void remove()}/>}>
  {error&&!showForm&&<p role="alert" className="text-sm text-destructive">{error}</p>}
  {showForm&&<form className={formClass} aria-describedby={error?errorId:undefined} onSubmit={e=>{e.preventDefault();void connect()}}>
   <Field label="Host"><PillPicker variant="field" ariaLabel="Git host" disabled={busy} value={kind} onChange={value=>setKind(value as ExportKind)} options={kinds.map(value=>({value,label:kindLabel[value]}))}/></Field>
   <Field label="Repository address"><Input required type="url" autoComplete="off" placeholder="https://gitlab.com/team/app.git" value={remote} onChange={e=>setRemote(e.target.value)} disabled={busy} aria-describedby={error?errorId:undefined}/></Field>
   <Field label="Access token"><Input required type="password" autoComplete="off" value={token} onChange={e=>setToken(e.target.value)} disabled={busy} aria-describedby={error?errorId:undefined}/></Field>
   {exportHost(remote)&&<p className="text-sm">{PRODUCT_NAME} sends this token to <strong>{exportHost(remote)}</strong>. Check that this is the host you expect. The repository there must be empty, with no README. The token needs to write repository contents and pull requests.</p>}
   <p className="text-sm text-muted-foreground">Protect the remote base branch so only this token can write.</p>
   {error&&<p id={errorId} role="alert" className="text-sm text-destructive">{error}</p>}
   <SettingsActions busy={busy} submitLabel={current?'Replace remote':'Connect'} busyLabel="Connecting…" onCancel={()=>{setForm(false);setError('');setToken('')}} />
  </form>}
 </DetailRow>;
}
