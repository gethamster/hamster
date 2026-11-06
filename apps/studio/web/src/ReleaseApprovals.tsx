import { Field, formClass } from './admin/AdminControls';
import {useEffect,useState} from 'react';
import {request} from './api';
import {Button} from './components/ui/button';
import {Input} from './components/ui/input';
import {PillPicker} from './components/PillPicker';
import {DetailRow} from './components/DetailRow';
import {DividedList} from './components/DividedList';
import {GitBranch} from 'lucide-react';


const path=(org:string,project:string)=>`/api/v1/admin/organizations/${org}/projects/${project}/source`;
export function ReleaseApprovals({org, project}: {org: string; project: string}) {
  const [source, setSource] = useState<{ourGitAvailable: boolean; provider?: string; repositories: unknown[]}>();
  const [error, setError] = useState('');
  useEffect(() => {
    const controller = new AbortController();
    request<{ourGitAvailable: boolean; provider?: string; repositories: unknown[]}>(path(org, project), {signal: controller.signal})
      .then(setSource)
      .catch(failure => { if (!controller.signal.aborted) setError((failure as Error).message); });
    return () => controller.abort();
  }, [org, project]);

  if (error) return <p role="alert" className="text-sm text-destructive">{error}</p>;
  if (!source?.ourGitAvailable) return null;
  return <section className="grid gap-4" aria-label="Release approvals">
    <h2 className="text-base font-semibold">Approvals</h2>
    <OurGitReview org={org} project={project} />
    {source.provider === 'our_git' && source.repositories.length > 0 && <ImportedSourceReview org={org} project={project} />}
  </section>;
}

type Submission = {id:string;thread_id:string;head_sha:string;state:string;merge_sha:string|null};
function OurGitReview({org,project}:{org:string;project:string}) {
 const [data,setData]=useState<{submissions:Submission[];threads:{id:string;title:string}[]}>({submissions:[],threads:[]});
 const [thread,setThread]=useState('');const [head,setHead]=useState('');const [error,setError]=useState('');const [busy,setBusy]=useState(false);const [operation,setOperation]=useState(()=>crypto.randomUUID());
 const [review,setReview]=useState<{id:string;headSha:string;diff:string}|null>(null);
 const url=path(org,project)+'/our-git/submissions';
 useEffect(()=>{let active=true;const refresh=()=>request<typeof data>(url).then(value=>{if(active)setData(value)}).catch(e=>{if(active)setError((e as Error).message)});void refresh();const timer=setInterval(()=>void refresh(),4000);return()=>{active=false;clearInterval(timer)}},[url]);
 async function act(run:()=>Promise<unknown>){setBusy(true);setError('');try{await run();setData(await request<typeof data>(url))}catch(e){setError((e as Error).message)}finally{setBusy(false)}}
 if(!data.threads.length&&!data.submissions.length&&!review)return error?<p role="alert" className="text-sm text-destructive">{error}</p>:null;
 return <section className="grid gap-3" aria-label="Our Git review"><h3 className="text-sm font-medium">Review and merge</h3>
  <p className="text-sm text-muted-foreground">Review the changes from a delivery thread before merging its commit into the source branch.</p>
  {error&&<p role="alert" className="text-sm text-destructive">{error}</p>}
  {data.threads.length>0&&<form className={formClass} onSubmit={e=>{e.preventDefault();void act(async()=>{await request(url,{method:'POST',body:JSON.stringify({operationId:operation,threadId:thread,headSha:head})});setHead('');setOperation(crypto.randomUUID())})}}>
   <Field label="Delivery thread"><PillPicker ariaLabel="Delivery thread" placeholder="Choose a delivery thread" variant="field" value={thread} onChange={setThread} disabled={busy} options={data.threads.map(t=>({value:t.id,label:t.title}))}/></Field>
   <Field label="Commit to review"><Input required value={head} onChange={e=>setHead(e.target.value)} placeholder="Full commit SHA" disabled={busy}/></Field>
   <div className="settings-form-actions"><Button type="submit" size="sm" disabled={busy||!thread}>Submit for review</Button></div>
  </form>}
  {data.submissions.length > 0 && <DividedList card>{data.submissions.map(s=><DetailRow key={s.id} icon={<GitBranch size={16}/>} title={data.threads.find(t => t.id === s.thread_id)?.title ?? s.head_sha.slice(0,12)} meta={s.state==='merged'?`Merged as ${s.merge_sha?.slice(0,12)}`:s.state==='held'?'Source changed. Reconcile the thread and submit again.':s.state==='pending'?'Awaiting approval':s.state} actions={s.state==='pending'?<Button size="sm" variant="outline" disabled={busy} onClick={()=>void act(async()=>setReview(await request(url+'/'+s.id)))}>Review changes</Button>:undefined}/>)}</DividedList>}
  {review&&<section aria-label="Review submitted commit" className="grid gap-3"><p className="text-sm break-all">Commit {review.headSha}</p><pre className="max-h-96 overflow-auto rounded-xl bg-muted p-3 text-xs whitespace-pre-wrap">{review.diff}</pre><div className="flex gap-2"><Button disabled={busy} onClick={()=>void act(async()=>{await request(url+'/'+review.id+'/approve',{method:'POST',body:JSON.stringify({headSha:review.headSha})});setReview(null)})}>Approve and merge</Button><Button variant="ghost" onClick={()=>setReview(null)}>Close review</Button></div></section>}
 </section>;
}


type ImportedRevision = {repositoryId:string;baseSha:string;commitSha:string;treeSha:string;diff:string};
function ImportedSourceReview({org,project}:{org:string;project:string}) {
 const [commit,setCommit]=useState('');const [review,setReview]=useState<ImportedRevision|null>(null);
 const [operation,setOperation]=useState(()=>crypto.randomUUID());const [busy,setBusy]=useState(false);
 const [error,setError]=useState('');const [notice,setNotice]=useState('');
 const [requested,setRequested]=useState(false);
 const url=path(org,project)+'/our-git/imports';
 async function inspect(){setBusy(true);setError('');setNotice('');setRequested(false);try{setReview(await request<ImportedRevision>(url+'/'+encodeURIComponent(commit.trim()||'current')));setOperation(crypto.randomUUID())}catch(e){setError((e as Error).message)}finally{setBusy(false)}}
 async function act(sendToAgent: boolean) {
  if (!review) return;
  setBusy(true);setError('');setNotice('');
  try {
   await request(sendToAgent ? url + '/requests' : url, {
    method: 'POST',
    body: JSON.stringify({operationId:operation,repositoryId:review.repositoryId,baseSha:review.baseSha,commitSha:review.commitSha,treeSha:review.treeSha}),
   });
   if (sendToAgent) {
    setRequested(true);
    setNotice('Approval requested. Agents subscribed to release approvals can review this revision.');
   } else {
    setNotice('Imported revision approved: '+review.commitSha);
    setReview(null);
   }
  } catch (failure) { setError((failure as Error).message); }
  finally { setBusy(false); }
 }

 return <section aria-label="Imported source review" className="grid gap-3"><h3 className="text-sm font-medium">Imported source</h3>
  <p className="text-sm text-muted-foreground">Approve an existing commit for release builds while keeping the source branch in place.</p>
  {error&&<p role="alert" className="text-sm text-destructive">{error}</p>}{notice&&<p role="status" className="text-sm">{notice}</p>}
  <form className={formClass} onSubmit={e=>{e.preventDefault();void inspect()}}><Field label="Imported commit"><Input placeholder="Current branch revision" value={commit} onChange={e=>{setCommit(e.target.value);setReview(null)}} disabled={busy}/></Field><div className="settings-form-actions"><Button type="submit" size="sm" variant="outline" disabled={busy}>Review imported revision</Button></div></form>
  {review&&<section aria-label="Review imported revision" className="grid gap-3"><p className="text-sm break-all">Commit {review.commitSha}</p><p className="text-xs text-muted-foreground break-all">Tree {review.treeSha}</p><pre className="max-h-96 overflow-auto rounded-xl bg-muted p-3 text-xs whitespace-pre-wrap">{review.diff}</pre><div className="flex flex-wrap gap-2"><Button disabled={busy || requested} onClick={()=>void act(true)}>{requested ? "Approval requested" : "Request agent approval"}</Button><Button variant="outline" disabled={busy} onClick={()=>void act(false)}>Approve imported revision</Button><Button variant="ghost" disabled={busy} onClick={()=>setReview(null)}>Close review</Button></div></section>}
 </section>;
}
