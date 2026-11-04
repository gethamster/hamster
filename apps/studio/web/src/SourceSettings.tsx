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

type Creation = {operationId:string;name:string;baseBranch:string};
type Source = {provider:string;ourGitAvailable:boolean;ourGitCreationAvailable?:boolean;ourGitCreations?:Creation[];ourGitRepositories:{repositoryId:string;fullName:string;displayName?:string;baseBranch:string}[];repositories:{repositoryId:string}[]};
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
 const [data,setData]=useState<Source|null>(null);const [error,setError]=useState('');const [notice,setNotice]=useState('');const [busy,setBusy]=useState(false);const [form,setForm]=useState<'connect'|'create'|null>(null);
 const [name,setName]=useState('');const [branch,setBranch]=useState('main');const [token,setToken]=useState('');const [operation,setOperation]=useState(()=>crypto.randomUUID());
 const refresh=async()=>setData(await request<Source>(path(org,project)));
 useEffect(()=>{const control=new AbortController();request<Source>(path(org,project),{signal:control.signal}).then(setData).catch(e=>{if(!control.signal.aborted)setError((e as Error).message)});return()=>control.abort()},[org,project]);
 async function act(run:()=>Promise<void>){setBusy(true);setError('');setNotice('');try{await run()}catch(e){setError((e as Error).message)}finally{setBusy(false)}}
 async function choose(id:string){await request(path(org,project)+'/our-git/selection',{method:'PUT',body:JSON.stringify({repositoryId:id})});await refresh();setNotice('Our Git source selected. New threads use this repository.');}
 async function connect(){const result=await request<{repositoryId:string}>(path(org,project)+'/our-git',{method:'POST',body:JSON.stringify({operationId:operation,fullName:name,baseBranch:branch,token})});await choose(result.repositoryId);setToken('');setForm(null);setOperation(crypto.randomUUID());}
 async function createRepository(input:Creation){
  try{const result=await request<{repositoryId:string}>(path(org,project)+'/our-git/create',{method:'POST',body:JSON.stringify(input)});await choose(result.repositoryId);setForm(null);setOperation(crypto.randomUUID());setNotice('Repository created and selected. New delivery threads use it.');}
  catch(error){await refresh().catch(()=>{});throw error;}
 }
 function openForm(next:'connect'|'create'){setForm(next);setName('');setBranch('main');setToken('');setOperation(crypto.randomUUID());}
 return <div className="grid gap-4" aria-busy={busy}>{error&&<p role="alert" className="text-sm text-destructive">{error}</p>}{notice&&<p role="status" className="text-sm">{notice}</p>}
  {!data?<p>Loading source…</p>:!data.ourGitAvailable?<p className="text-sm text-muted-foreground">Our Git is not configured for this installation.</p>:<>
   <p className="text-sm text-muted-foreground">Our Git works without a GitHub connection or managed Releases.</p>
   <DividedList>{data.ourGitRepositories.map(repo=><DetailRow key={repo.repositoryId} icon={<GitBranch size={16}/>} title={repo.displayName??repo.fullName} meta={repo.displayName&&repo.displayName!==repo.fullName?`${repo.fullName} · ${repo.baseBranch}`:repo.baseBranch} actions={<Button variant="ghost" size="sm" disabled={busy||data.repositories.some(r=>r.repositoryId===repo.repositoryId)} onClick={()=>void act(()=>choose(repo.repositoryId))}>{data.repositories.some(r=>r.repositoryId===repo.repositoryId)?'Selected':'Use repository'}</Button>}/>)}</DividedList>
   <OurGitReview org={org} project={project}/>
   {!!data.ourGitCreations?.length&&<section className="grid gap-2" aria-label="Unfinished repositories"><h3 className="text-sm font-medium">Finish creating a repository</h3><DividedList>{data.ourGitCreations.map(item=><DetailRow key={item.operationId} icon={<GitBranch size={16}/>} title={item.name} meta={item.baseBranch} actions={<Button variant="outline" size="sm" disabled={busy||!data.ourGitCreationAvailable} onClick={()=>void act(()=>createRepository(item))}>Resume creation</Button>}/>)}</DividedList></section>}
   <div className="flex flex-wrap gap-2">{data.ourGitCreationAvailable&&<Button size="sm" disabled={busy} onClick={()=>openForm('create')}>Create repository</Button>}<Button variant="outline" size="sm" disabled={busy} onClick={()=>openForm('connect')}>Connect repository</Button></div>
   {form==='create'&&<form className="grid gap-3" onSubmit={e=>{e.preventDefault();void act(()=>createRepository({operationId:operation,name,baseBranch:branch}))}}>
    <label className="grid gap-1 text-sm">Repository name<Input required autoFocus placeholder="my-project" maxLength={64} pattern={"[a-zA-Z0-9][a-zA-Z0-9_\\-]*"} value={name} onChange={e=>{setName(e.target.value);setOperation(crypto.randomUUID())}} disabled={busy}/></label>
    <label className="grid gap-1 text-sm">Base branch<Input required value={branch} onChange={e=>{setBranch(e.target.value);setOperation(crypto.randomUUID())}} disabled={busy}/></label>
    <div className="flex gap-2"><Button size="sm" type="submit" disabled={busy}>Create and use repository</Button><Button variant="ghost" size="sm" type="button" disabled={busy} onClick={()=>setForm(null)}>Cancel</Button></div>
   </form>}
   {form==='connect'&&<form className="grid gap-3" onSubmit={e=>{e.preventDefault();void act(connect)}}>
    <label className="grid gap-1 text-sm">Repository<Input required placeholder="owner/repository" value={name} onChange={e=>setName(e.target.value)} disabled={busy}/></label>
    <label className="grid gap-1 text-sm">Base branch<Input required value={branch} onChange={e=>setBranch(e.target.value)} disabled={busy}/></label>
    <label className="grid gap-1 text-sm">Delivery access token<Input required type="password" autoComplete="new-password" value={token} onChange={e=>setToken(e.target.value)} disabled={busy}/></label>
    <div><Button size="sm" type="submit" disabled={busy}>Connect and use repository</Button></div>
   </form>}
  </>}
 </div>;
}

type Submission = {id:string;thread_id:string;head_sha:string;state:string;merge_sha:string|null};
function OurGitReview({org,project}:{org:string;project:string}) {
 const [data,setData]=useState<{submissions:Submission[];threads:{id:string;title:string}[]}>({submissions:[],threads:[]});
 const [thread,setThread]=useState('');const [head,setHead]=useState('');const [error,setError]=useState('');const [busy,setBusy]=useState(false);const [operation,setOperation]=useState(()=>crypto.randomUUID());
 const [review,setReview]=useState<{id:string;headSha:string;diff:string}|null>(null);
 const url=path(org,project)+'/our-git/submissions';
 useEffect(()=>{let active=true;const refresh=()=>request<typeof data>(url).then(value=>{if(active)setData(value)}).catch(e=>{if(active)setError((e as Error).message)});void refresh();const timer=setInterval(()=>void refresh(),4000);return()=>{active=false;clearInterval(timer)}},[url]);
 async function act(run:()=>Promise<unknown>){setBusy(true);setError('');try{await run();setData(await request<typeof data>(url))}catch(e){setError((e as Error).message)}finally{setBusy(false)}}
 return <section className="grid gap-3" aria-label="Our Git review"><h3 className="text-sm font-medium">Review and merge</h3>
  <p className="text-sm text-muted-foreground">Delivery pushes to threads/&lt;thread ID&gt;. Submit its exact commit for approval. Approved merges run independently of Releases.</p>
  {error&&<p role="alert" className="text-sm text-destructive">{error}</p>}
  {data.threads.length>0&&<form className="grid gap-3" onSubmit={e=>{e.preventDefault();void act(async()=>{await request(url,{method:'POST',body:JSON.stringify({operationId:operation,threadId:thread,headSha:head})});setHead('');setOperation(crypto.randomUUID())})}}>
   <PillPicker ariaLabel="Delivery thread" placeholder="Choose a delivery thread" variant="field" value={thread} onChange={setThread} options={data.threads.map(t=>({value:t.id,label:t.title}))}/>
   <label className="grid gap-1 text-sm">Commit to review<Input required value={head} onChange={e=>setHead(e.target.value)} placeholder="Full commit SHA" disabled={busy}/></label>
   <div><Button size="sm" disabled={busy||!thread}>Submit for review</Button></div>
  </form>}
  <DividedList>{data.submissions.map(s=><DetailRow key={s.id} icon={<GitBranch size={16}/>} title={s.head_sha.slice(0,12)} meta={s.state==='merged'?`Merged as ${s.merge_sha?.slice(0,12)}`:s.state==='held'?'Source changed. Reconcile the thread and submit again.':s.state} actions={s.state==='pending'?<Button size="sm" variant="outline" disabled={busy} onClick={()=>void act(async()=>setReview(await request(url+'/'+s.id)))}>Review changes</Button>:undefined}/>)}</DividedList>
  {review&&<section aria-label="Review submitted commit" className="grid gap-3"><p className="text-sm break-all">Commit {review.headSha}</p><pre className="max-h-96 overflow-auto rounded-xl bg-muted p-3 text-xs whitespace-pre-wrap">{review.diff}</pre><div className="flex gap-2"><Button disabled={busy} onClick={()=>void act(async()=>{await request(url+'/'+review.id+'/approve',{method:'POST',body:JSON.stringify({headSha:review.headSha})});setReview(null)})}>Approve and merge</Button><Button variant="ghost" onClick={()=>setReview(null)}>Close review</Button></div></section>}
 </section>;
}
