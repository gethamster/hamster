import {useEffect,useState} from 'react';
import {useAuth} from './auth/AuthBoundary';
import {request} from './api';
import {GitHubOrganization} from './GitHubSettings';
import {Button} from './components/ui/button';
import {Input} from './components/ui/input';
import {PillPicker} from './components/PillPicker';
import {PanelContentHeader} from './components/PanelContentHeader';
import {DetailRow} from './components/DetailRow';
import {DividedList} from './components/DividedList';
import {GitBranch} from 'lucide-react';

type Source = {provider:string;ourGitAvailable:boolean;ourGitRepositories:{repositoryId:string;fullName:string;baseBranch:string}[];repositories:{repositoryId:string}[]};
const path=(org:string,project:string)=>`/api/v1/admin/organizations/${org}/projects/${project}/source`;
export function SourceSettings({orgId}:{orgId:string}) {
 const {session}=useAuth();const projects=session.projects.filter(p=>p.orgId===orgId);
 const [provider,setProvider]=useState('github');const [project,setProject]=useState(projects[0]?.id??'');
 return <section className="grid gap-5" aria-label="Source"><PanelContentHeader title="Source" />
  <PillPicker ariaLabel="Source provider settings" value={provider} onChange={setProvider} options={[{value:'github',label:'GitHub'},{value:'our_git',label:'Our Git'}]} />
  {provider==='github'?<GitHubOrganization orgId={orgId} hideHeader />:<>
   {projects.length>0?<><PillPicker ariaLabel="Project" variant="field" value={project} onChange={setProject} options={projects.map(p=>({value:p.id,label:p.name}))} /><OurGit key={project} org={orgId} project={project}/></>:<p>Create a project to configure its source.</p>}
  </>}
 </section>;
}
function OurGit({org,project}:{org:string;project:string}) {
 const [data,setData]=useState<Source|null>(null);const [error,setError]=useState('');const [notice,setNotice]=useState('');const [busy,setBusy]=useState(false);const [form,setForm]=useState(false);
 const [name,setName]=useState('');const [branch,setBranch]=useState('main');const [token,setToken]=useState('');const [operation,setOperation]=useState(()=>crypto.randomUUID());
 const refresh=async()=>setData(await request<Source>(path(org,project)));
 useEffect(()=>{const control=new AbortController();request<Source>(path(org,project),{signal:control.signal}).then(setData).catch(e=>{if(!control.signal.aborted)setError((e as Error).message)});return()=>control.abort()},[org,project]);
 async function act(run:()=>Promise<void>){setBusy(true);setError('');setNotice('');try{await run()}catch(e){setError((e as Error).message)}finally{setBusy(false)}}
 async function choose(id:string){await request(path(org,project)+'/our-git/selection',{method:'PUT',body:JSON.stringify({repositoryId:id})});await refresh();setNotice('Our Git source selected. New threads use this repository.');}
 async function connect(){const result=await request<{repositoryId:string}>(path(org,project)+'/our-git',{method:'POST',body:JSON.stringify({operationId:operation,fullName:name,baseBranch:branch,token})});await choose(result.repositoryId);setToken('');setForm(false);setOperation(crypto.randomUUID());}
 return <div className="grid gap-4" aria-busy={busy}>{error&&<p role="alert" className="text-sm text-destructive">{error}</p>}{notice&&<p role="status" className="text-sm">{notice}</p>}
  {!data?<p>Loading source…</p>:!data.ourGitAvailable?<p className="text-sm text-muted-foreground">Our Git is not configured for this installation.</p>:<>
   <p className="text-sm text-muted-foreground">Our Git works without a GitHub connection or managed Releases.</p>
   <DividedList>{data.ourGitRepositories.map(repo=><DetailRow key={repo.repositoryId} icon={<GitBranch size={16}/>} title={repo.fullName} meta={repo.baseBranch} actions={<Button variant="ghost" size="sm" disabled={busy||data.repositories.some(r=>r.repositoryId===repo.repositoryId)} onClick={()=>void act(()=>choose(repo.repositoryId))}>{data.repositories.some(r=>r.repositoryId===repo.repositoryId)?'Selected':'Use repository'}</Button>}/>)}</DividedList>
   <div><Button variant="outline" size="sm" disabled={busy} onClick={()=>setForm(!form)}>Connect repository</Button></div>
   {form&&<form className="grid gap-3" onSubmit={e=>{e.preventDefault();void act(connect)}}>
    <label className="grid gap-1 text-sm">Repository<Input required placeholder="owner/repository" value={name} onChange={e=>setName(e.target.value)} disabled={busy}/></label>
    <label className="grid gap-1 text-sm">Base branch<Input required value={branch} onChange={e=>setBranch(e.target.value)} disabled={busy}/></label>
    <label className="grid gap-1 text-sm">Delivery access token<Input required type="password" autoComplete="new-password" value={token} onChange={e=>setToken(e.target.value)} disabled={busy}/></label>
    <div><Button size="sm" type="submit" disabled={busy}>Connect and use repository</Button></div>
   </form>}
  </>}
 </div>;
}
