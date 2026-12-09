import { SettingsActions, SettingsSection } from './components/SettingsSection';
import {repositoryLabel} from './repository-label.mjs';
import {useEffect,useId,useRef,useState} from 'react';
import {AlertTriangle,Upload} from 'lucide-react';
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
import {listConflictPaths,syncModeHelp,syncModeLabel} from './source-export-helpers.mjs';
import {PRODUCT_NAME} from './product-name.mjs';

export type ExportKind = 'github'|'gitlab'|'bitbucket'|'gitea';
export type ExportSyncMode = 'mirror_only'|'two_way';
export type ExportReason = 'remote_ahead'|'conflict'|'remote_rewritten'|'unrelated'|'linear_history';
export type SourceExportState = {
 repositoryId:string;
 kind:ExportKind;
 remote:string;
 syncMode?:ExportSyncMode;
 state:'pending'|'current'|'failed'|'diverged';
 reason?:ExportReason|null;
 detail:string|null;
 pullRequestDetail?:string|null;
 pushedSha:string|null;
 remoteSha?:string|null;
 conflicts?:string[]|null;
 reconcileBranch?:string|null;
 updatedAt:string;
};
type Refresh = (report?:(failure:unknown)=>void)=>Promise<boolean>;
type ImportResponse = SourceExportState & {import?:{outcome:'up_to_date'|'fast_forwarded'|'merged'|'conflict';importedSha?:string|null;conflicts?:string[]|null;branch?:string|null}};

export const kindLabel:Record<ExportKind,string> = {github:'GitHub',gitlab:'GitLab',bitbucket:'Bitbucket',gitea:'Gitea or Forgejo'};
export const kinds = Object.keys(kindLabel) as ExportKind[];
const syncModes:{value:ExportSyncMode;label:string}[] = [{value:'mirror_only',label:'Mirror only'},{value:'two_way',label:'Two-way'}];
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
 return <SettingsSection label="Remote repositories" description={<>When a change is raised or submitted for review, {PRODUCT_NAME} pushes its branch and opens a remote pull request. After a merge in {PRODUCT_NAME}, the remote base branch fast-forwards to the same commit and the mirrored branch is removed. In Mirror only mode, commits made on the remote are not read back. In Two-way mode, {PRODUCT_NAME} brings them into Our Git.</>}>
  <DividedList card>{repositories.map(repo=><ExportRow key={repo.repositoryId} path={`${base}/our-git/repositories/${repo.repositoryId}/export`} name={repositoryLabel(repo.fullName)} current={exports.find(item=>item.repositoryId===repo.repositoryId)} prefill={repo.repositoryId===repositories[0].repositoryId?prefill:null} refresh={refresh}/>)}</DividedList>
 </SettingsSection>;
}

function ExportRow({path,name,current,prefill,refresh}:{path:string;name:string;current?:SourceExportState;prefill:{kind:ExportKind;remote:string}|null;refresh:Refresh}) {
 const [form,setForm]=useState(!!prefill);
 const [removing,setRemoving]=useState(false);
 const [confirmForceSync,setConfirmForceSync]=useState(false);
 const [confirmRewrittenImport,setConfirmRewrittenImport]=useState(false);
 const [editingMode,setEditingMode]=useState(false);
 const [pendingMode,setPendingMode]=useState<ExportSyncMode>(current?.syncMode??'mirror_only');
 const [busy,setBusy]=useState(false);
 const [error,setError]=useState('');
 const [notice,setNotice]=useState('');
 const [kind,setKind]=useState<ExportKind>(prefill?.kind??current?.kind??'github');
 const [remote,setRemote]=useState(prefill?.remote??current?.remote??'');
 const [token,setToken]=useState('');
 const [syncMode,setSyncMode]=useState<ExportSyncMode>(current?.syncMode??'mirror_only');
 const errorId=useId();
 const showForm=form;

 async function connect(){
  setBusy(true);setError('');setNotice('');
  const outcome=await runAction(async()=>{await request(path,{method:'PUT',body:JSON.stringify({kind,remote:remote.trim(),token,syncMode})})},{onFormError:setError,onUncertain:setError});
  if(outcome==='ok'){setToken('');setForm(false);await refresh(failure=>reloadWarning('remote repository settings','source:export-reload',failure))}
  setBusy(false);
 }
 async function remove(){
  setBusy(true);setError('');setNotice('');
  const outcome=await runAction(async()=>{await request(path,{method:'DELETE'})},{toastId:'source:export-remove',onUncertain:setError});
  if(outcome==='ok'){setRemoving(false);setRemote('');setKind('github');setSyncMode('mirror_only');await refresh(failure=>reloadWarning('remote repository settings','source:export-reload',failure))}
  setBusy(false);
 }
 async function saveSyncMode(){
  if(!current)return;
  setBusy(true);setError('');setNotice('');
  const outcome=await runAction(async()=>{await request(path,{method:'PATCH',body:JSON.stringify({syncMode:pendingMode})})},{onFormError:setError,onUncertain:setError});
  if(outcome==='ok'){setEditingMode(false);setNotice(`Sync mode set to ${syncModeLabel(pendingMode)}.`);await refresh(failure=>reloadWarning('remote repository settings','source:export-reload',failure))}
  setBusy(false);
 }
 async function importFromRemote(){
  if(!current)return;
  setBusy(true);setError('');setNotice('');
  let impOutcome:string|undefined;
  const outcome=await runAction(async()=>{const res=await request<ImportResponse>(`${path}/import`,{method:'POST'});impOutcome=res?.import?.outcome},{onFormError:setError,onUncertain:setError});
  if(outcome==='ok'){
   setConfirmRewrittenImport(false);
   if(impOutcome==='fast_forwarded'||impOutcome==='merged'){
    setNotice(`Imported commits from ${kindLabel[current.kind]}. The export is up to date.`);
   }else if(impOutcome==='up_to_date'){
    setNotice('Nothing to import.');
   }
   await refresh(failure=>reloadWarning('remote repository settings','source:export-reload',failure));
  }
  setBusy(false);
 }
 async function forceSync(){
  setBusy(true);setError('');setNotice('');
  const outcome=await runAction(async()=>{await request(`${path}/force-sync`,{method:'POST'})},{onFormError:setError,onUncertain:setError});
  if(outcome==='ok'){setConfirmForceSync(false);setNotice(`Remote branch synced from ${PRODUCT_NAME}.`);await refresh(failure=>reloadWarning('remote repository settings','source:export-reload',failure))}
  setBusy(false);
 }

 const isDiverged=current?.state==='diverged';
 const isConflict=isDiverged&&current?.reason==='conflict';
 const hostName=current?kindLabel[current.kind]:kindLabel[kind];
 const exportError=current&&(current.state==='failed'||isDiverged)?current.detail:null;
 const prError=current?.pullRequestDetail??null;
 const currentMode:ExportSyncMode=current?.syncMode??'mirror_only';
 const openReplace=()=>{if(!current)return;setError('');setNotice('');setRemoving(false);setConfirmForceSync(false);setConfirmRewrittenImport(false);setEditingMode(false);setKind(current.kind);setRemote(current.remote);setSyncMode(currentMode);setToken('');setForm(true)};
 const openModeEditor=()=>{if(!current)return;setError('');setNotice('');setRemoving(false);setConfirmForceSync(false);setConfirmRewrittenImport(false);setPendingMode(currentMode);setEditingMode(true)};

 const meta=current&&<>
  <span className="block">{kindLabel[current.kind]}: {current.remote} · {syncModeLabel(current.syncMode)}</span>
  {current.state==='pending'&&<span role="status" className="block">{current.pushedSha?'Sync in progress…':'First push in progress…'}</span>}
  {current.state==='current'&&<span className="block">Up to date{current.pushedSha&&<> ({current.pushedSha.slice(0,7)})</>}</span>}
  {isDiverged&&<span className="block text-destructive">{isConflict?'Import needs a conflict resolved':'Remote branch diverged'}</span>}
  {current.state==='failed'&&<span className="block text-destructive">Export failed</span>}
 </>;

 const anyInlinePanel=removing||confirmForceSync||confirmRewrittenImport||editingMode;
 const actions=!current?<PanelAddAction label="Connect remote" open={form} disabled={busy} onToggle={()=>{setForm(!form);setToken('');setError('');setNotice('')}}/>:!form&&!anyInlinePanel&&<>
  <Button variant="ghost" size="sm" disabled={busy} onClick={openModeEditor}>Sync mode</Button>
  <Button variant="ghost" size="sm" disabled={busy} onClick={openReplace}>Replace</Button>
  <Button variant="ghost" size="sm" disabled={busy} onClick={()=>{setConfirmForceSync(false);setConfirmRewrittenImport(false);setEditingMode(false);setError('');setNotice('');setRemoving(true)}}>Disconnect</Button>
 </>;

 const panel=removing?<ConfirmInline label="Disconnect remote" message={`${PRODUCT_NAME} stops pushing ${name} to this host. The repository there stays as it is.`} confirmLabel="Disconnect remote" busy={busy} onCancel={()=>{setRemoving(false);setError('')}} onConfirm={()=>void remove()}/>
  :confirmForceSync&&isDiverged&&current?<ConfirmInline label={`Force-sync ${name}`} message={`Overwrite the base branch of ${name} on ${kindLabel[current.kind]} with ${PRODUCT_NAME}'s current base branch? Commits that exist only on ${kindLabel[current.kind]} will be replaced.`} confirmLabel={busy?'Force-syncing…':`Force-sync from ${PRODUCT_NAME}`} busy={busy} onCancel={()=>{setConfirmForceSync(false);setError('')}} onConfirm={()=>void forceSync()}/>
  :confirmRewrittenImport&&isDiverged&&current?<ConfirmInline label={`Import commits from ${kindLabel[current.kind]}`} message={`The base branch on ${kindLabel[current.kind]} was rewritten. Importing merges it with Our Git and brings back commits that were removed there.`} confirmLabel={busy?'Importing…':`Import commits from ${kindLabel[current.kind]}`} busy={busy} onCancel={()=>{setConfirmRewrittenImport(false);setError('')}} onConfirm={()=>void importFromRemote()}/>
  :editingMode&&current?<div className="mt-2 space-y-2 rounded-md border bg-muted/30 p-3 text-sm">
   <Field label="Sync"><PillPicker variant="field" ariaLabel="Sync mode" disabled={busy} value={pendingMode} onChange={value=>setPendingMode(value as ExportSyncMode)} options={syncModes}/></Field>
   <p className="text-muted-foreground">{syncModeHelp(pendingMode,kindLabel[current.kind])}</p>
   <div className="flex items-center gap-2 pt-1">
    <Button type="button" size="sm" disabled={busy||pendingMode===currentMode} onClick={()=>void saveSyncMode()}>{busy?'Saving…':pendingMode==='two_way'?'Enable Two-way':'Save Mirror only'}</Button>
    <Button type="button" size="sm" variant="ghost" disabled={busy} onClick={()=>{setEditingMode(false);setError('')}}>Cancel</Button>
   </div>
  </div>
  :null;

 const conflicts=current?.conflicts??[];
 const conflictCount=conflicts.length;

 return <DetailRow icon={<Upload size={16}/>} title={name} meta={meta||'Not connected'} actions={actions} panel={panel}>
  {!showForm&&(exportError||prError)&&<div role="alert" className="mt-2 space-y-2 rounded-md border border-destructive/30 bg-destructive/5 px-3 py-2 text-sm text-destructive">
   {exportError&&<div className="flex items-start gap-2">
    <AlertTriangle className="mt-0.5 size-4 shrink-0" aria-hidden="true"/>
    <div className="min-w-0 space-y-2">
     {isConflict&&current?<>
      <p className="font-medium">Import needs a conflict resolved</p>
      {conflictCount>0&&<p className="text-destructive/90">{conflictCount} {conflictCount===1?'file':'files'} changed both in {PRODUCT_NAME} and on {hostName}: {listConflictPaths(conflicts)}</p>}
      {current.reconcileBranch&&<p className="text-destructive/90">The commits from {hostName} are on the branch <code className="rounded bg-destructive/10 px-1 py-0.5 text-xs">{current.reconcileBranch}</code> in Our Git. Merge the base branch into it, resolve the conflicts, push, then raise it as a change. After that change merges, the export continues.</p>}
      {!confirmForceSync&&<div className="space-y-1 pt-1">
       <Button type="button" size="sm" variant="destructive" disabled={busy} onClick={()=>{setError('');setNotice('');setRemoving(false);setEditingMode(false);setConfirmForceSync(true)}}>Force-sync from {PRODUCT_NAME}</Button>
       <p className="text-xs text-destructive/80">Overwrites the base branch on {hostName}. Commits that are only on {hostName} are replaced.</p>
      </div>}
     </>:<>
      <p className="font-medium">{isDiverged?'Remote branch diverged':'Repository export failed'}</p>
      <p className="text-destructive/90">{exportError}</p>
      {isDiverged&&current&&!confirmForceSync&&!confirmRewrittenImport&&<div className="space-y-2 pt-1">
       {current.reason!=='unrelated'&&<div className="space-y-1">
        <Button type="button" size="sm" disabled={busy} onClick={()=>{
         setError('');setNotice('');setRemoving(false);setEditingMode(false);setConfirmForceSync(false);
         if(current.reason==='remote_rewritten'){setConfirmRewrittenImport(true)}else{void importFromRemote()}
        }}>{busy?'Importing…':`Import commits from ${hostName}`}</Button>
        <p className="text-xs text-destructive/80">Brings the commits on {hostName} into Our Git. Nothing is overwritten.</p>
       </div>}
       <div className="space-y-1">
        <Button type="button" size="sm" variant="destructive" disabled={busy} onClick={()=>{setError('');setNotice('');setRemoving(false);setEditingMode(false);setConfirmRewrittenImport(false);setConfirmForceSync(true)}}>Force-sync from {PRODUCT_NAME}</Button>
        <p className="text-xs text-destructive/80">Overwrites the base branch on {hostName}. Commits that are only on {hostName} are replaced.</p>
       </div>
      </div>}
     </>}
    </div>
   </div>}
   {prError&&<div className="flex items-start gap-2">
    <AlertTriangle className="mt-0.5 size-4 shrink-0" aria-hidden="true"/>
    <div className="min-w-0 space-y-0.5">
     <p className="font-medium">Pull request mirroring failed</p>
     <p className="text-destructive/90">{prError}</p>
    </div>
   </div>}
  </div>}
  {notice&&!showForm&&<p role="status" className="mt-2 text-sm text-emerald-700 dark:text-emerald-400">{notice}</p>}
  {error&&!showForm&&<p role="alert" className="mt-2 text-sm text-destructive">{error}</p>}
  {showForm&&<form className={formClass} aria-describedby={error?errorId:undefined} onSubmit={e=>{e.preventDefault();void connect()}}>
   <Field label="Host"><PillPicker variant="field" ariaLabel="Git host" disabled={busy} value={kind} onChange={value=>setKind(value as ExportKind)} options={kinds.map(value=>({value,label:kindLabel[value]}))}/></Field>
   <Field label="Repository address"><Input required type="url" autoComplete="off" placeholder="https://gitlab.com/team/app.git" value={remote} onChange={e=>setRemote(e.target.value)} disabled={busy} aria-describedby={error?errorId:undefined}/></Field>
   <Field label="Access token"><Input required type="password" autoComplete="off" value={token} onChange={e=>setToken(e.target.value)} disabled={busy} aria-describedby={error?errorId:undefined}/></Field>
   <Field label="Sync"><PillPicker variant="field" ariaLabel="Sync mode" disabled={busy} value={syncMode} onChange={value=>setSyncMode(value as ExportSyncMode)} options={syncModes}/></Field>
   <p className="text-sm text-muted-foreground">{syncModeHelp(syncMode,kindLabel[kind])}</p>
   {exportHost(remote)&&<p className="text-sm">{PRODUCT_NAME} sends this token to <strong>{exportHost(remote)}</strong>. Check that this is the host you expect. The repository there must be empty, with no README. The token needs to write repository contents and pull requests.</p>}
   {syncMode==='mirror_only'&&<p className="text-sm text-muted-foreground">Protect the base branch on {kindLabel[kind]} so only this token can update it. Do not require linear history or pull requests for this token: {PRODUCT_NAME} pushes merge commits directly.</p>}
   {error&&<p id={errorId} role="alert" className="text-sm text-destructive">{error}</p>}
   <SettingsActions busy={busy} submitLabel={current?'Replace remote':'Connect'} busyLabel="Connecting…" onCancel={()=>{setForm(false);setError('');setToken('')}} />
  </form>}
 </DetailRow>;
}
