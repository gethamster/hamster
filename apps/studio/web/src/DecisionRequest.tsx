import { useEffect, useRef, useState } from 'react';
import { ApiError, operationId, post, request } from './api';
import { useAuth } from './auth/AuthBoundary';
import { PageShell } from './components/PageShell';
import { PageContent } from './components/PageContent';
import { PanelContentHeader } from './components/PanelContentHeader';
import { Button } from './components/ui/button';
import { LoadingPulse } from './components/LoadingPulse';
import { toast } from './components/ui/sonner';
import { applyOptimisticDecision } from './optimistic-ui.mjs';
import { resumeResponse, validResponseOperation, approvalEvidence, approvalLabel, reconcileResponse, responseFinished, decisionDetails, mayRespond, parseDecisionRequest, responseIdentity, validDecisionId, type DecisionResponse, type DecisionView } from './decision-request.mjs';

export function DecisionRequest({ decisionId }: { decisionId: string }) {
  const { session } = useAuth();
  const [view, setView] = useState<DecisionView|null>(null);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const [pollTick, setPollTick] = useState(0);
  const [pending, setPending] = useState<DecisionResponse|null>(null);
  const generation = useRef(0);
  const locked = useRef(false);
  const storageBlocked = useRef(false);
  const storageKey = `studio:${session.user.id}:decision:${decisionId}`;
  const path = `/api/v1/decision-requests/${encodeURIComponent(decisionId)}`;
  useEffect(() => {
    const current = ++generation.current;
    const controller = new AbortController();
    setView(null); setError(''); setBusy(false); locked.current=false; storageBlocked.current=false; setPending(null);
    if (!validDecisionId(decisionId)) { setError('This decision link is broken or incomplete. Ask the sender for a new link.'); return () => { ++generation.current; }; }
    try {
      const saved=sessionStorage.getItem(storageKey);
      if (saved) setPending(responseIdentity(JSON.parse(saved), 'approve', operationId));
    } catch { storageBlocked.current=true; setError('The saved response could not be read. Restore browser storage before answering.'); }
    void request(path, { signal: controller.signal }).then(value => {
      if (generation.current !== current) return;
      const next=parseDecisionRequest(value,decisionId); setView(next);
      if(responseFinished(next)) { sessionStorage.removeItem(storageKey); setPending(null); }
    }).catch(failure => { if(generation.current===current) setError(message(failure)); });
    return () => { controller.abort(); ++generation.current; };
  }, [decisionId, session.user.id, attempt, path, storageKey]);

  async function respond(decision: 'approve'|'decline') {
    if (!view || locked.current || storageBlocked.current) return;
    let original: DecisionResponse|null=null;
    try { original=resumeResponse(view,session.user.id,pending); } catch { setError('The saved response conflicts with the recorded decision. Recovery is blocked.'); return; }
    if(!original && !mayRespond(view,session.user.id)) return;
    if(!original && (pending?.decision || decision)==='approve' && !approvalEvidence(view).ready) return;
    locked.current=true; setBusy(true); setError('');
    const current=++generation.current;
    const previousView=view;
    const body=original || responseIdentity(pending,decision,operationId);
    setView(applyOptimisticDecision(previousView, body.decision));
    try {
      // Persist before sending. An uncertain response always retries this exact body.
      sessionStorage.setItem(storageKey,JSON.stringify(body)); setPending(body);
      const result=await reconcileResponse(()=>post(`${path}/respond`,body),()=>request(path));
      const next=parseDecisionRequest(result.value,decisionId);
      if(current!==generation.current) return;
      setView(next);
      if(responseFinished(next)) { sessionStorage.removeItem(storageKey); setPending(null); }
      else {
        const failureMsg = result.failure ? message(result.failure) : 'The response is not confirmed. Retry the saved response.';
        setError(failureMsg);
        toast.error(failureMsg, { id: `decision:respond:${decisionId}` });
      }
    } catch(failure) {
      if(current===generation.current) {
        setView(previousView);
        const failureMsg = message(failure);
        setError(failureMsg);
        toast.error(failureMsg, { id: `decision:respond:${decisionId}` });
      }
    }
    finally { if(current===generation.current) { locked.current=false; setBusy(false); } }
  }
  useEffect(()=>{
    if(!view || !['approved','admitted'].includes(view.state) || responseFinished(view)) return;
    const current=generation.current;
    const controller=new AbortController();
    const timer=setTimeout(()=>{
      void request(path,{signal:controller.signal}).then(value=>{
        if(current!==generation.current) return;
        const next=parseDecisionRequest(value,decisionId); setView(next);
        if(responseFinished(next)) {sessionStorage.removeItem(storageKey); setPending(null); setError('');}
      }).catch(failure=>{if(current===generation.current && !controller.signal.aborted) setError(message(failure));}).finally(()=>{if(current===generation.current && !controller.signal.aborted) setPollTick(v=>v+1);});
    },2000);
    return ()=>{clearTimeout(timer); controller.abort();};
  },[view,path,storageKey,decisionId,pollTick]);
  const recovery=(()=>{
    if(!view || storageBlocked.current) return {body:null,error:''};
    try {return {body:resumeResponse(view,session.user.id,pending),error:''};}
    catch {return {body:null,error:'The saved response conflicts with the recorded decision. Recovery is blocked.'};}
  })();
  const evidence=view ? approvalEvidence(view) : null;
  const title=view ? {review:'Review revision',accept:'Accept delivery',release:'Approve release'}[view.action] : 'Decision request';
  if (!view && !error) {
    return <div className="app-shell"><PageShell screenKey={`decision:${decisionId}`}><PageContent fill><LoadingPulse label="Opening decision request…" /></PageContent></PageShell></div>;
  }
  return <div className="app-shell"><PageShell screenKey={`decision:${decisionId}`}><PageContent spacing="responsive">
    <PanelContentHeader title={title}/>
    {(error || recovery.error) && <p role="alert">{recovery.error || error}</p>}
    {!view ? error ? validDecisionId(decisionId) && <Button variant="outline" onClick={()=>setAttempt(v=>v+1)}>Try again</Button> : <LoadingPulse label="Opening decision request…" /> : <div className="flex flex-col gap-5">
      <dl className="grid gap-3">{(view.action==='accept' && evidence?.ready ? evidence.details : [...decisionDetails(view),...(view.action==='release' ? evidence?.details || [] : [])]).map(([label,value])=><div key={label}><dt className="text-sm text-muted-foreground">{label}</dt><dd className="break-words whitespace-pre-wrap">{value}</dd></div>)}</dl>
      {evidence?.document && <section aria-label="Frozen revision"><h2 className="text-lg font-medium">{evidence.document.title}</h2><div className="whitespace-pre-wrap break-words">{evidence.document.body}</div></section>}
      {view.state==='pending' && !evidence?.ready && <p role="alert">The frozen revision evidence is unavailable. Approval is disabled.</p>}
      {view.expiresAt && <p>Expires {new Date(view.expiresAt).toLocaleString(undefined,{timeZone:'UTC',timeZoneName:'short'})}</p>}
      <p role="status">{view.state==='pending' ? mayRespond(view,session.user.id) ? 'Awaiting your decision' : 'Awaiting the assigned respondent' : !responseFinished(view) && ['approved','admitted'].includes(view.state) ? 'Approval recorded; completing action…' : `Decision ${view.state}`}</p>
      {error && (!mayRespond(view,session.user.id) || storageBlocked.current) && <Button variant="outline" disabled={busy} onClick={()=>setAttempt(v=>v+1)}>Check request again</Button>}
      {view.receipt && <p>Response recorded{typeof view.receipt.operationId==='string' && validResponseOperation(view.receipt.operationId) ? ` · ${view.receipt.operationId}` : ''}</p>}
      {recovery.body ? <Button disabled={busy} onClick={()=>void respond(recovery.body!.decision)}>{busy?'Confirming…':'Retry saved response'}</Button> : mayRespond(view,session.user.id) && !storageBlocked.current ? <div className="flex gap-2">{pending ? <Button disabled={busy || (pending.decision==='approve' && !evidence?.ready)} onClick={()=>void respond(pending.decision)}>{busy?'Confirming…':'Retry saved response'}</Button> : <><Button disabled={busy || !evidence?.ready} onClick={()=>void respond('approve')}>{busy?'Confirming…':approvalLabel(view)}</Button><Button variant="outline" disabled={busy} onClick={()=>void respond('decline')}>Decline</Button></>}</div> : view.state==='pending' && <p>This request cannot be answered by your account.</p>}
    </div>}
  </PageContent></PageShell></div>;
}
function message(failure: unknown) {
  if(failure instanceof ApiError && failure.status===403) return 'You do not have access to this decision request.';
  if(failure instanceof ApiError && failure.status===409) return 'This request changed or expired. Check its current state before retrying.';
  if(failure instanceof ApiError && failure.status===400) return 'The saved response was rejected. Check this request before retrying.';
  if(failure instanceof ApiError && failure.status===404) return 'This decision request is unavailable. Check the link, or ask the sender for a new one.';
  return 'Could not confirm this decision request. Try again.';
}
