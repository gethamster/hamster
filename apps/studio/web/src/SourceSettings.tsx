import { Field, formClass } from './admin/AdminControls';
import {useEffect,useState} from 'react';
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
import {GitBranch} from 'lucide-react';

type Creation = {operationId:string;name:string;baseBranch:string};
type Source = {provider:string;ourGitAvailable:boolean;ourGitCreationAvailable?:boolean;ourGitEnrollmentAvailable?:boolean;ourGitCreations?:Creation[];ourGitRepositories:{repositoryId:string;fullName:string;displayName?:string;baseBranch:string}[];repositories:{repositoryId:string}[]};
const path=(org:string,project:string)=>`/api/v1/admin/organizations/${org}/projects/${project}/source`;
export function SourceSettings(props:ProjectSettingsProps) {
 return <ProjectSettings {...props} title="Source" empty="No project available">
  {projectId=><ProjectSource orgId={props.orgId} projectId={projectId}/>}
 </ProjectSettings>;
}
function ProjectSource({orgId,projectId}:{orgId:string;projectId:string}) {
 const [provider,setProvider]=useState('github');
 return <div className="grid gap-5">
  <div className={formClass}><Field label="Provider"><PillPicker variant="field" ariaLabel="Source provider settings" value={provider} onChange={setProvider} options={[{value:'github',label:'GitHub'},{value:'our_git',label:'Our Git'}]} /></Field></div>
  {provider==='github'?<GitHubProject orgId={orgId} projectId={projectId}/>:<OurGit org={orgId} project={projectId}/>}
 </div>;
}
function OurGit({org,project}:{org:string;project:string}) {
 const [data,setData]=useState<Source|null>(null);const [error,setError]=useState('');const [notice,setNotice]=useState('');const [busy,setBusy]=useState(false);const [form,setForm]=useState<'connect'|'create'|null>(null);
 const [name,setName]=useState('');const [branch,setBranch]=useState('main');const [token,setToken]=useState('');const [operation,setOperation]=useState(()=>crypto.randomUUID());
 const [installationAccess,setInstallationAccess]=useState(false);
 const refresh=async()=>setData(await request<Source>(path(org,project)));
 useEffect(()=>{const control=new AbortController();request<Source>(path(org,project),{signal:control.signal}).then(setData).catch(e=>{if(!control.signal.aborted)setError((e as Error).message)});return()=>control.abort()},[org,project]);
 async function act(run:()=>Promise<void>){setBusy(true);setError('');setNotice('');try{await run()}catch(e){setError((e as Error).message)}finally{setBusy(false)}}
 async function choose(id:string){await request(path(org,project)+'/our-git/selection',{method:'PUT',body:JSON.stringify({repositoryId:id})});await refresh();setNotice('Our Git source selected. New threads use this repository.');}
 async function connect(){const result=await request<{repositoryId:string}>(path(org,project)+'/our-git'+(installationAccess?'/installation':''),{method:'POST',body:JSON.stringify({operationId:operation,fullName:name,baseBranch:branch,...(!installationAccess?{token}:{})})});await choose(result.repositoryId);setToken('');setForm(null);setOperation(crypto.randomUUID());}
 async function createRepository(input:Creation){
  try{const result=await request<{repositoryId:string}>(path(org,project)+'/our-git/create',{method:'POST',body:JSON.stringify(input)});await choose(result.repositoryId);setForm(null);setOperation(crypto.randomUUID());setNotice('Repository created and selected. New delivery threads use it.');}
  catch(error){await refresh().catch(()=>{});throw error;}
 }
 function openForm(next:'connect'|'create',installation=false){setForm(next);setInstallationAccess(installation);setName('');setBranch('main');setToken('');setOperation(crypto.randomUUID());}
 return <div className="grid gap-4" aria-busy={busy}>{error&&<p role="alert" className="text-sm text-destructive">{error}</p>}{notice&&<p role="status" className="text-sm">{notice}</p>}
  {!data?(!error&&<LoadingPulse label="Loading source…" />):!data.ourGitAvailable?<SettingsStatus label="Our Git" description="Not configured" />:<>
   {!data.ourGitRepositories.length && !form && <SettingsStatus label="No repositories connected" />}
   <DividedList card>{data.ourGitRepositories.map(repo=><DetailRow key={repo.repositoryId} icon={<GitBranch size={16}/>} title={repo.displayName??repo.fullName} meta={repo.displayName&&repo.displayName!==repo.fullName?`${repo.fullName} · ${repo.baseBranch}`:repo.baseBranch} actions={<Button variant="ghost" size="sm" disabled={busy||data.repositories.some(r=>r.repositoryId===repo.repositoryId)} onClick={()=>void act(()=>choose(repo.repositoryId))}>{data.repositories.some(r=>r.repositoryId===repo.repositoryId)?'Selected':'Use repository'}</Button>}/>)}</DividedList>
   {!!data.ourGitCreations?.length&&<section className="grid gap-2" aria-label="Unfinished repositories"><h3 className="text-sm font-medium">Finish creating a repository</h3><DividedList card>{data.ourGitCreations.map(item=><DetailRow key={item.operationId} icon={<GitBranch size={16}/>} title={item.name} meta={item.baseBranch} actions={<Button variant="outline" size="sm" disabled={busy||!data.ourGitCreationAvailable} onClick={()=>void act(()=>createRepository(item))}>Resume creation</Button>}/>)}</DividedList></section>}
   <div className="flex flex-wrap gap-2">{data.ourGitCreationAvailable&&<Button size="sm" disabled={busy} onClick={()=>openForm('create')}>Create repository</Button>}{data.ourGitEnrollmentAvailable&&<Button variant="outline" size="sm" disabled={busy} onClick={()=>openForm('connect',true)}>Connect with installation access</Button>}<Button variant="outline" size="sm" disabled={busy} onClick={()=>openForm('connect')}>Connect repository</Button></div>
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
  </>}
 </div>;
}
