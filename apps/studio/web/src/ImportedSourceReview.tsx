import {useState} from 'react';
import {request} from './api';
import {Field,formClass} from './admin/AdminControls';
import {Input} from './components/ui/input';
import {Button} from './components/ui/button';
const path=(org:string,project:string)=>`/api/v1/admin/organizations/${encodeURIComponent(org)}/projects/${encodeURIComponent(project)}/source`;
type ImportedRevision = {repositoryId:string;baseSha:string;commitSha:string;treeSha:string;diff:string};
export function ImportedSourceReview({org,project}:{org:string;project:string}) {
 const [commit,setCommit]=useState('');const [review,setReview]=useState<ImportedRevision|null>(null);
 const [operation,setOperation]=useState(()=>crypto.randomUUID());const [busy,setBusy]=useState(false);
 const [error,setError]=useState('');const [notice,setNotice]=useState('');
 const url=path(org,project)+'/our-git/imports';
 async function inspect(){setBusy(true);setError('');setNotice('');try{setReview(await request<ImportedRevision>(url+'/'+encodeURIComponent(commit.trim()||'current')));setOperation(crypto.randomUUID())}catch(e){setError((e as Error).message)}finally{setBusy(false)}}
 async function approve(){if(!review)return;setBusy(true);setError('');try{await request(url,{method:'POST',body:JSON.stringify({operationId:operation,repositoryId:review.repositoryId,baseSha:review.baseSha,commitSha:review.commitSha,treeSha:review.treeSha})});setNotice('Imported revision approved: '+review.commitSha);setReview(null)}catch(e){setError((e as Error).message)}finally{setBusy(false)}}
 return <section aria-label="Imported source review" className="grid gap-3"><h3 className="text-sm font-medium">Imported source</h3>
  <p className="text-sm text-muted-foreground">Review existing history before allowing it into release builds. Approval preserves the commit and does not move the source branch.</p>
  {error&&<p role="alert" className="text-sm text-destructive">{error}</p>}{notice&&<p role="status" className="text-sm">{notice}</p>}
  <form className={formClass} onSubmit={e=>{e.preventDefault();void inspect()}}><Field label="Imported commit"><Input placeholder="Current branch revision" value={commit} onChange={e=>{setCommit(e.target.value);setReview(null)}} disabled={busy}/></Field><div><Button type="submit" size="sm" variant="outline" disabled={busy}>Review imported revision</Button></div></form>
  {review&&<section aria-label="Review imported revision" className="grid gap-3"><p className="text-sm break-all">Commit {review.commitSha}</p><p className="text-xs text-muted-foreground break-all">Tree {review.treeSha}</p><pre className="max-h-96 overflow-auto rounded-xl bg-muted p-3 text-xs whitespace-pre-wrap">{review.diff}</pre><div className="flex gap-2"><Button disabled={busy} onClick={()=>void approve()}>Approve imported revision</Button><Button variant="ghost" disabled={busy} onClick={()=>setReview(null)}>Close review</Button></div></section>}
 </section>;
}
