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

type Provider = 'github'|'our_git';
type Creation = {operationId:string;name:string;baseBranch:string};
type Connected = {repositoryId:string;fullName:string;displayName?:string;baseBranch:string};
type Source = {provider:Provider;ourGitAvailable:boolean;ourGitCreationAvailable?:boolean;ourGitEnrollmentAvailable?:boolean;ourGitCreations?:Creation[];ourGitRepositories:Connected[];repositories:{repositoryId:string;fullName:string}[]};
type Available = {repositories:{fullName:string}[]};
const providerLabel:Record<Provider,string> = {github:'GitHub',our_git:'Our Git'};
const path=(org:string,project:string)=>`/api/v1/admin/organizations/${org}/projects/${project}/source`;

export function SourceSettings(props:ProjectSettingsProps) {
 return <ProjectSettings {...props} title="Source" empty="No project available">
  {projectId=><ProjectSource key={projectId} orgId={props.orgId} projectId={projectId}/>}
 </ProjectSettings>;
}

/** A project uses one source provider. The view opens on the one new threads use. */
function ProjectSource({orgId,projectId}:{orgId:string;projectId:string}) {
 const [source,setSource]=useState<Source|null>(null);const [error,setError]=useState('');
 const [view,setView]=useState<Provider|null>(null);
 const refresh=async()=>{const next=await request<Source>(path(orgId,projectId));setSource(next);return next;};
 useEffect(()=>{const control=new AbortController();request<Source>(path(orgId,projectId),{signal:control.signal}).then(next=>{setSource(next);setView(next.provider)}).catch(e=>{if(!control.signal.aborted)setError((e as Error).message)});return()=>control.abort()},[orgId,projectId]);
 // GitHub settings load independently, so a failed source status still leaves them usable.
 if(error)return <div className="grid gap-5"><p role="alert" className="text-sm text-destructive">{error}</p><GitHubProject orgId={orgId} projectId={projectId}/></div>;
 if(!source||!view)return <LoadingPulse label="Loading source…" />;
 const active=source.provider;
 const inUse=source.repositories.map(r=>r.fullName).join(', ');
 return <div className="grid gap-5">
  <div className={formClass}><Field label="Provider"><PillPicker variant="field" ariaLabel="Source provider settings" value={view} onChange={value=>setView(value as Provider)} options={(['github','our_git'] as const).map(value=>({value,label:providerLabel[value]}))} /></Field></div>
  <p className="text-sm text-muted-foreground">{inUse?`In use: ${providerLabel[active]}. New threads use ${inUse}.`:'Choose a repository to start delivery: Chief starts threads only once this project has one.'} Existing threads keep the repositories they started with.</p>
  {view!==active&&inUse&&<p role="note" className="text-sm">Choosing a {providerLabel[view]} repository switches this project away from {providerLabel[active]}.</p>}
  {view==='github'?<GitHubProject orgId={orgId} projectId={projectId} onSaved={refresh}/>:<OurGit org={orgId} project={projectId} source={source} refresh={refresh}/>}
 </div>;
}

function OurGit({org,project,source:data,refresh}:{org:string;project:string;source:Source;refresh:()=>Promise<Source>}) {
 const [error,setError]=useState('');const [notice,setNotice]=useState('');const [busy,setBusy]=useState(false);const [form,setForm]=useState<'connect'|'create'|null>(null);
 const [name,setName]=useState('');const [branch,setBranch]=useState('main');const [token,setToken]=useState('');const [operation,setOperation]=useState(()=>crypto.randomUUID());
 const [installationAccess,setInstallationAccess]=useState(false);
 const [available,setAvailable]=useState<string[]|null>(null);const [listError,setListError]=useState('');
 const [editing,setEditing]=useState(false);
 // A retried connection of the same repository and branch keeps its operation identity.
 const operations=useRef(new Map<string,string>());
 const enrollment=!!data.ourGitAvailable&&!!data.ourGitEnrollmentAvailable;
 useEffect(()=>{if(!enrollment)return;const control=new AbortController();
  request<Available>(path(org,project)+'/our-git/available',{signal:control.signal}).then(r=>setAvailable(r.repositories.map(x=>x.fullName))).catch(e=>{if(!control.signal.aborted)setListError((e as Error).message)});
  return()=>control.abort()},[org,project,enrollment]);
 async function act(run:()=>Promise<void>){setBusy(true);setError('');setNotice('');try{await run()}catch(e){setError((e as Error).message)}finally{setBusy(false)}}
 async function choose(id:string){await request(path(org,project)+'/our-git/selection',{method:'PUT',body:JSON.stringify({repositoryId:id})});await refresh();setNotice('Our Git source selected. New threads use this repository.');}
 async function enroll(fullName:string,baseBranch:string,installation:boolean,operationId:string){
  const result=await request<{repositoryId:string}>(path(org,project)+'/our-git'+(installation?'/installation':''),{method:'POST',body:JSON.stringify({operationId,fullName,baseBranch,...(!installation?{token}:{})})});
  await choose(result.repositoryId);
 }
 async function save(chosen:PickedRepository[]){
  const [pick]=chosen;if(!pick)return;
  const connected=data.ourGitRepositories.find(repo=>repo.fullName===pick.key&&repo.baseBranch===pick.branch);
  if(connected){await choose(connected.repositoryId);}
  else{
   if(!enrollment)throw new Error('Connect this repository and branch with a delivery access token.');
   const key=`${pick.key}@${pick.branch}`;
   const operationId=operations.current.get(key)??crypto.randomUUID();operations.current.set(key,operationId);
   await enroll(pick.key,pick.branch,true,operationId);
  }
  setEditing(false);
 }
 async function connect(){await enroll(name,branch,installationAccess,operation);setToken('');setForm(null);setOperation(crypto.randomUUID());}
 async function createRepository(input:Creation){
  try{const result=await request<{repositoryId:string}>(path(org,project)+'/our-git/create',{method:'POST',body:JSON.stringify(input)});await choose(result.repositoryId);setForm(null);setOperation(crypto.randomUUID());setNotice('Repository created and selected. New delivery threads use it.');}
  catch(error){await refresh().catch(()=>{});throw error;}
 }
 function openForm(next:'connect'|'create',installation=false){setForm(next);setEditing(false);setInstallationAccess(installation);setName('');setBranch('main');setToken('');setOperation(crypto.randomUUID());}
 if(!data.ourGitAvailable)return <SettingsStatus label="Our Git" description="Not configured" />;
 const current=data.provider==='our_git'?data.ourGitRepositories.find(repo=>data.repositories.some(r=>r.repositoryId===repo.repositoryId)):undefined;
 // Connected repositories (by name, with the branch they were connected on) and the rest the installation can see.
 const names=[...new Set([...data.ourGitRepositories.map(repo=>repo.fullName),...(available??[])])].sort();
 const choices=names.map(fullName=>({key:fullName,fullName,defaultBranch:(current?.fullName===fullName?current.baseBranch:data.ourGitRepositories.find(repo=>repo.fullName===fullName)?.baseBranch)??'main'}));
 const loading=enrollment&&available===null&&!listError;
 return <div className="grid gap-4" aria-busy={busy}>{error&&<p role="alert" className="text-sm text-destructive">{error}</p>}{notice&&<p role="status" className="text-sm">{notice}</p>}
  {listError&&<p role="alert" className="text-sm text-destructive">{listError}</p>}
  <DividedList card><DetailRow icon={<FolderGit2 size={16}/>} title="Repository"
   meta={current?`${current.displayName&&current.displayName!==current.fullName?`${current.displayName} · `:''}${current.fullName}: ${current.baseBranch}`:loading?'Loading repositories…':choices.length?'No repository selected':'No repositories available'}
   actions={!editing&&!loading&&choices.length>0&&<Button variant="ghost" size="sm" disabled={busy} onClick={()=>{setError('');setForm(null);setEditing(true)}}>Choose</Button>}>
   {editing&&<RepositoryPicker legend="Our Git repository" multiple={false} busy={busy} repositories={choices}
    initial={current?[{key:current.fullName,branch:current.baseBranch}]:[]}
    notes={<p className="text-xs text-muted-foreground">An Our Git project works on one repository.</p>}
    onSave={chosen=>void act(()=>save(chosen))} onCancel={()=>{setEditing(false);setError('')}}/>}
  </DetailRow></DividedList>
  {!!data.ourGitCreations?.length&&<section className="grid gap-2" aria-label="Unfinished repositories"><h3 className="text-sm font-medium">Finish creating a repository</h3><DividedList card>{data.ourGitCreations.map(item=><DetailRow key={item.operationId} icon={<GitBranch size={16}/>} title={item.name} meta={item.baseBranch} actions={<Button variant="outline" size="sm" disabled={busy||!data.ourGitCreationAvailable} onClick={()=>void act(()=>createRepository(item))}>Resume creation</Button>}/>)}</DividedList></section>}
  <div className="flex flex-wrap gap-2">{data.ourGitCreationAvailable&&<Button size="sm" disabled={busy} onClick={()=>openForm('create')}>Create repository</Button>}{enrollment&&<Button variant="outline" size="sm" disabled={busy} onClick={()=>openForm('connect',true)}>Connect by name</Button>}<Button variant="outline" size="sm" disabled={busy} onClick={()=>openForm('connect')}>Connect repository</Button></div>
  {form==='create'&&<form className={formClass} onSubmit={e=>{e.preventDefault();void act(()=>createRepository({operationId:operation,name,baseBranch:branch}))}}>
   <Field label="Repository name"><Input required autoFocus placeholder="my-project" maxLength={64} pattern={"[a-zA-Z0-9][a-zA-Z0-9_\\-]*"} value={name} onChange={e=>{setName(e.target.value);setOperation(crypto.randomUUID())}} disabled={busy}/></Field>
   <Field label="Base branch"><Input required value={branch} onChange={e=>{setBranch(e.target.value);setOperation(crypto.randomUUID())}} disabled={busy}/></Field>
   <div className="settings-form-actions"><Button size="sm" type="submit" disabled={busy}>Create and use repository</Button><Button variant="ghost" size="sm" type="button" disabled={busy} onClick={()=>setForm(null)}>Cancel</Button></div>
  </form>}
  {form==='connect'&&<form className={formClass} onSubmit={e=>{e.preventDefault();void act(connect)}}>
   <Field label="Repository"><Input required placeholder="owner/repository" value={name} onChange={e=>setName(e.target.value)} disabled={busy}/></Field>
   <Field label="Base branch"><Input required value={branch} onChange={e=>setBranch(e.target.value)} disabled={busy}/></Field>
   {!installationAccess&&<Field label="Delivery access token"><Input required type="password" autoComplete="new-password" value={token} onChange={e=>setToken(e.target.value)} disabled={busy}/></Field>}
   <div className="settings-form-actions"><Button size="sm" type="submit" disabled={busy}>Connect and use repository</Button></div>
  </form>}
 </div>;
}
