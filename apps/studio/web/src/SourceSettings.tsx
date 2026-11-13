import { Field, formClass } from './admin/AdminControls';
import {useEffect,useRef,useState} from 'react';
import {request} from './api';
import {GitHubProject} from './GitHubSettings';
import {Button} from './components/ui/button';
import {Input} from './components/ui/input';
import {PillPicker} from './components/PillPicker';
import {ProjectSettings, type ProjectSettingsProps} from './components/ProjectSettings';
import {DetailRow} from './components/DetailRow';
import {DividedList} from './components/DividedList';
import {SettingsStatus} from './components/SettingsSection';
import {LoadingPulse} from './components/LoadingPulse';
import {FolderGit2,GitBranch} from 'lucide-react';
import {RepositoryPicker,type PickedRepository} from './components/RepositoryPicker';
import { failedReadOutcome, userMessage } from "./api-errors.mjs";
import { toast } from './components/ui/sonner';

type Provider = 'github'|'our_git';
type Creation = {operationId:string;name:string;baseBranch:string};
type Connected = {repositoryId:string;fullName:string;displayName?:string;baseBranch:string};
type Source = {provider:Provider;ourGitAvailable:boolean;ourGitCreationAvailable?:boolean;ourGitEnrollmentAvailable?:boolean;ourGitCreations?:Creation[];ourGitRepositories:Connected[];repositories:{repositoryId:string;fullName:string;defaultBranch:string}[]};
type Available = {repositories:{fullName:string}[]};
const providerLabel:Record<Provider,string> = {github:'GitHub',our_git:'Our Git'};
const path=(org:string,project:string)=>`/api/v1/admin/organizations/${org}/projects/${project}/source`;
/** The reload after a change that took effect failed: the change shows, and this says the screen may be out of date. */
const reloadWarning=(e:unknown)=>toast.warning(userMessage(e,'Source settings could not be loaded. Refresh the page.'),{id:'source:reload'});

export function SourceSettings(props:ProjectSettingsProps) {
 return <ProjectSettings {...props} title="Source" empty="No project available">
  {projectId=><ProjectSource key={projectId} orgId={props.orgId} projectId={projectId}/>}
 </ProjectSettings>;
}

/** A project uses one source provider. Open on its current provider. */
function ProjectSource({orgId,projectId}:{orgId:string;projectId:string}) {
 const [source,setSource]=useState<Source|null>(null);const [error,setError]=useState('');
 const [view,setView]=useState<Provider|null>(null);
 /** Reloads the source on screen. `report`: how a reload the person caused says it failed; a refusal replaces the source. Resolves false when it failed. */
 const refresh=async(report?:(e:unknown)=>void)=>{try{setSource(await request<Source>(path(orgId,projectId)));return true}catch(e){const outcome=failedReadOutcome(e,{shown:true,started:!!report});if(outcome==='refused')setError(userMessage(e));else if(outcome==='toast')report?.(e);return false}};
 useEffect(()=>{const control=new AbortController();request<Source>(path(orgId,projectId),{signal:control.signal}).then(next=>{setSource(next);setView(next.provider)}).catch(e=>{if(!control.signal.aborted)setError(userMessage(e))});return()=>control.abort()},[orgId,projectId]);
 // GitHub settings load independently, so a failed source status still leaves them usable.
 if(error)return <div className="grid gap-5"><p role="alert" className="text-sm text-destructive">{error}</p><GitHubProject orgId={orgId} projectId={projectId}/></div>;
 if(!source||!view)return <LoadingPulse label="Loading source…" />;
 const active=source.provider;
 return <div className="grid gap-5">
  <div className={formClass}><Field label="Provider"><PillPicker variant="field" ariaLabel="Source provider settings" value={view} onChange={value=>setView(value as Provider)} options={(['github','our_git'] as const).map(value=>({value,label:providerLabel[value]}))} /></Field></div>
  {view!==active&&source.repositories.length>0&&<p role="note" className="text-sm">Saving {providerLabel[view]} repositories switches the project’s source provider from {providerLabel[active]}.</p>}
  {view==='github'?<GitHubProject orgId={orgId} projectId={projectId} onSaved={()=>refresh(reloadWarning)}/>:<OurGit org={orgId} project={projectId} source={source} refresh={refresh} apply={change=>setSource(current=>current&&change(current))}/>}
 </div>;
}

function OurGit({org,project,source:data,refresh,apply}:{org:string;project:string;source:Source;refresh:(report?:(e:unknown)=>void)=>Promise<boolean>;apply:(change:(source:Source)=>Source)=>void}) {
 const [error,setError]=useState('');const [notice,setNotice]=useState('');const [busy,setBusy]=useState(false);const [form,setForm]=useState<'connect'|'create'|null>(null);
 const [name,setName]=useState('');const [branch,setBranch]=useState('main');const [token,setToken]=useState('');const [operation,setOperation]=useState(()=>crypto.randomUUID());
 const [installationAccess,setInstallationAccess]=useState(false);
 const [available,setAvailable]=useState<string[]|null>(null);const [listError,setListError]=useState('');
 const [editing,setEditing]=useState(false);
 // A retried connection of the same repository and branch keeps its operation identity.
 const operations=useRef(new Map<string,string>());
 const enrollment=!!data.ourGitAvailable&&!!data.ourGitEnrollmentAvailable;
 useEffect(()=>{if(!enrollment)return;const control=new AbortController();
  request<Available>(path(org,project)+'/our-git/available',{signal:control.signal}).then(r=>setAvailable(r.repositories.map(x=>x.fullName))).catch(e=>{if(!control.signal.aborted)setListError(userMessage(e))});
  return()=>control.abort()},[org,project,enrollment]);
 // A form's own rejection (the picker's typed branches too) is said above it, as on main; a button's is a toast.
 async function act(run:()=>Promise<void>,atForm=false){setBusy(true);setError('');setNotice('');try{await run()}catch(e){if(atForm)setError(userMessage(e));else toast.error(userMessage(e),{id:'source:action'})}finally{setBusy(false)}}
 const selectionPath=path(org,project)+'/our-git/selection';
 async function choose(repositoryId:string){
  await request(selectionPath,{method:'PUT',body:JSON.stringify({repositoryId})});
  await refresh(reloadWarning);
  setNotice('Repository connected.');
 }
 async function enroll(fullName:string,baseBranch:string,installation:boolean,operationId:string){
  const result=await request<{repositoryId:string}>(path(org,project)+'/our-git'+(installation?'/installation':''),{method:'POST',body:JSON.stringify({operationId,fullName,baseBranch,...(!installation?{token}:{})})});
  return result.repositoryId;
 }
 async function save(chosen:PickedRepository[]){
  const repositoryIds:string[]=[];
  for(const pick of chosen){
   const connected=data.ourGitRepositories.find(repo=>repo.fullName===pick.key&&repo.baseBranch===pick.branch);
   if(connected){
    repositoryIds.push(connected.repositoryId);
   }else{
    if(!enrollment)throw new Error('Connect this repository and branch with a delivery access token.');
    const key=`${pick.key}@${pick.branch}`;
    const operationId=operations.current.get(key)??crypto.randomUUID();
    operations.current.set(key,operationId);
    repositoryIds.push(await enroll(pick.key,pick.branch,true,operationId));
   }
  }
  await request(selectionPath,{method:'PUT',body:JSON.stringify({repositoryIds})});
  // The selection saved even when the reload fails, so the row shows it.
  if(!await refresh(reloadWarning))apply(source=>({...source,provider:'our_git',repositories:chosen.map((pick,index)=>({repositoryId:repositoryIds[index],fullName:pick.key,defaultBranch:pick.branch}))}));
  setEditing(false);
 }
 async function connect(){await choose(await enroll(name,branch,installationAccess,operation));setToken('');setForm(null);setOperation(crypto.randomUUID());}
 async function createRepository(input:Creation){
  try{const result=await request<{repositoryId:string}>(path(org,project)+'/our-git/create',{method:'POST',body:JSON.stringify(input)});await choose(result.repositoryId);setForm(null);setOperation(crypto.randomUUID());setNotice('Repository created.');}
  catch(error){await refresh();throw error;}
 }
 function openForm(next:'connect'|'create',installation=false){setForm(next);setEditing(false);setInstallationAccess(installation);setName('');setBranch('main');setToken('');setOperation(crypto.randomUUID());}
 if(!data.ourGitAvailable)return <SettingsStatus label="Our Git" description="Not configured" />;
 const current=data.provider==='our_git'?data.repositories:[];
 // Connected repositories (by name, with the branch they were connected on) and the rest the installation can see.
 const names=[...new Set([...data.ourGitRepositories.map(repo=>repo.fullName),...(available??[])])].sort();
 const choices=names.map(fullName=>({key:fullName,fullName,defaultBranch:current.find(repo=>repo.fullName===fullName)?.defaultBranch??data.ourGitRepositories.find(repo=>repo.fullName===fullName)?.baseBranch??'main'}));
 const loading=enrollment&&available===null&&!listError;
 return <div className="grid gap-4" aria-busy={busy}>{error&&<p role="alert" className="text-sm text-destructive">{error}</p>}{notice&&<p role="status" className="text-sm">{notice}</p>}
  {listError&&<p role="alert" className="text-sm text-destructive">{listError}</p>}
  <DividedList card><DetailRow icon={<FolderGit2 size={16}/>} title="Repositories"
   meta={current.length?current.map(repo=>`${repo.fullName}: ${repo.defaultBranch}`).join(', '):loading?'Loading repositories…':choices.length?'No repositories selected':'No repositories available'}
   actions={!editing&&!loading&&(choices.length>0||current.length>0)&&<Button variant="ghost" size="sm" disabled={busy} onClick={()=>{setError('');setForm(null);setEditing(true)}}>Choose</Button>}>
   {editing&&<RepositoryPicker legend="Our Git repositories" busy={busy} repositories={choices}
    initial={current.filter(repo=>names.includes(repo.fullName)).map(repo=>({key:repo.fullName,branch:repo.defaultBranch}))}
    onSave={chosen=>void act(()=>save(chosen),true)} onCancel={()=>{setEditing(false);setError('')}}/>}
  </DetailRow></DividedList>
  {!!data.ourGitCreations?.length&&<section className="grid gap-2" aria-label="Unfinished repositories"><h3 className="text-sm font-medium">Finish creating a repository</h3><DividedList card>{data.ourGitCreations.map(item=><DetailRow key={item.operationId} icon={<GitBranch size={16}/>} title={item.name} meta={item.baseBranch} actions={<Button variant="outline" size="sm" disabled={busy||!data.ourGitCreationAvailable} onClick={()=>void act(()=>createRepository(item))}>Resume creation</Button>}/>)}</DividedList></section>}
  <div className="flex flex-wrap gap-2">{data.ourGitCreationAvailable&&<Button size="sm" disabled={busy} onClick={()=>openForm('create')}>Create repository</Button>}{enrollment&&<Button variant="outline" size="sm" disabled={busy} onClick={()=>openForm('connect',true)}>Connect by name</Button>}<Button variant="outline" size="sm" disabled={busy} onClick={()=>openForm('connect')}>Connect repository</Button></div>
  {form==='create'&&<form className={formClass} onSubmit={e=>{e.preventDefault();void act(()=>createRepository({operationId:operation,name,baseBranch:branch}),true)}}>
   <Field label="Repository name"><Input required autoFocus placeholder="my-project" maxLength={64} pattern={"[a-zA-Z0-9][a-zA-Z0-9_\\-]*"} value={name} onChange={e=>{setName(e.target.value);setOperation(crypto.randomUUID())}} disabled={busy}/></Field>
   <Field label="Base branch"><Input required value={branch} onChange={e=>{setBranch(e.target.value);setOperation(crypto.randomUUID())}} disabled={busy}/></Field>
   <div className="settings-form-actions"><Button size="sm" type="submit" disabled={busy}>Create and use repository</Button><Button variant="ghost" size="sm" type="button" disabled={busy} onClick={()=>setForm(null)}>Cancel</Button></div>
  </form>}
  {form==='connect'&&<form className={formClass} onSubmit={e=>{e.preventDefault();void act(connect,true)}}>
   <Field label="Repository"><Input required placeholder="owner/repository" value={name} onChange={e=>setName(e.target.value)} disabled={busy}/></Field>
   <Field label="Base branch"><Input required value={branch} onChange={e=>setBranch(e.target.value)} disabled={busy}/></Field>
   {!installationAccess&&<Field label="Delivery access token"><Input required type="password" autoComplete="new-password" value={token} onChange={e=>setToken(e.target.value)} disabled={busy}/></Field>}
   <div className="settings-form-actions"><Button size="sm" type="submit" disabled={busy}>Connect and use repository</Button></div>
  </form>}
 </div>;
}
