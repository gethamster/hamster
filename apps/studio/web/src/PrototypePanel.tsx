import { useLocalDraft } from "./components/useLocalDraft";
import { useVersionSelection } from "./components/useVersionSelection";
import { VersionPicker } from "./components/VersionPicker";
import { LifecyclePanel, CheckEvidenceRow } from "./LifecyclePanel";
import { DividedList } from "./components/DividedList";
import { ChatComposer } from "./components/ChatComposer";
import { lifecycleFor } from "./lifecycle.mjs";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { PageContent } from "./components/PageContent";
import { EmptyList } from "./components/EmptyList";
import { useEffect, useState } from "react";
import { ChevronRight, FileCode2, RotateCw, ExternalLink } from "lucide-react";
import { Button } from "@/components/ui/button";
import { PageTabs } from "./components/PageTabs";
import { jobsFor } from "./jobs.mjs";
import type { ThreadCommand } from "./api";
import type { ThreadDetail } from "./thread-shapes";
import "./prototype-panel.css";
import { runAction } from "./run-action";

export function PrototypePanel({thread,command,currentUserId}:{thread:ThreadDetail;command?:ThreadCommand;currentUserId:string}) {
  const [view,setView]=useState<"preview"|"changes">("preview");
  const [refresh,setRefresh]=useState(0);
  const [revising,setRevising]=useState(false);
  const [error,setError]=useState("");
  const [acceptError,setAcceptError]=useState("");
  const [pending,setPending]=useState(false);
  // Only while the command runs: its answer brings the thread, which then says whether the preview is accepted.
  // An acceptance can lapse later, and the button must then offer it again.
  const [optimisticAccepted,setOptimisticAccepted]=useState(false);
  const lifecycle=lifecycleFor(thread);
  const [selectedVersion,setSelectedVersion]=useVersionSelection(`${thread.id}:prototype`,"");
  const version:any=lifecycle.versions.find((v:any)=>v.id===selectedVersion)||lifecycle.versions.find((v:any)=>v.id===lifecycle.currentVersionId);
  useEffect(()=>{setOptimisticAccepted(false);},[thread.id,version?.id]);
  const [revisionText,setRevisionText,clearRevision]=useLocalDraft([thread.id,"prototype",version?.id||"none","revision"]);
  const repository=jobsFor(thread).build.repository;
  const record=thread.records.prototypes.find((p:any)=>p.revision===version?.number);
  const previewUrl=record?.url || version?.preview?.url;
  const validUrl=isolatedPreviewUrl(previewUrl);
  const changes=record?.changes || version?.changes || [];
  const currentSelection=version?.id===lifecycle.currentVersionId;
  const exactPreview=!!(version?.commit&&version?.id&&version?.previewId&&version?.artifactDigest);
  const executionReady=!thread.backend?.inputsPending&&thread.backend?.checkpoint?.payload?.validation_id===lifecycle.currentVersionId&&!["running","queued","waiting"].includes(thread.backend?.summary?.status ?? "");
  const currentExecution=currentSelection&&executionReady&&thread.backend?.checkpoint?.payload?.commit_sha===version?.commit;
  const activePreview=currentExecution&&exactPreview&&thread.backend?.preview?.state==="ready"&&thread.backend?.preview?.validation_id===version?.id&&thread.backend?.preview?.commit_sha===version?.commit&&thread.backend?.preview?.preview_id===version?.previewId&&thread.backend?.preview?.artifact_digest===version?.artifactDigest&&isolatedPreviewUrl(thread.backend?.preview?.url)===validUrl;
  const activeUrl=activePreview?validUrl:null;
  const acceptedPreview=thread.backend?.acceptanceEligible===true&&thread.backend?.acceptance?.payload?.validation_id===version?.id&&thread.backend?.acceptance?.payload?.commit_sha===version?.commit&&thread.backend?.acceptance?.payload?.preview_id===version?.previewId&&thread.backend?.acceptance?.payload?.artifact_digest===version?.artifactDigest;
  if(!version)return <PageContent spacing="responsive"><PanelContentHeader title="Prototype"/><EmptyList message="No preview is available."/></PageContent>;
  return <PageContent spacing="responsive" className="prototype-panel" aria-label="Prototype workspace">
    <PanelContentHeader title="Prototype" titleAccessory={<VersionPicker value={version.id} onChange={setSelectedVersion} versions={lifecycle.versions.map((v:any)=>({value:v.id,label:`v${v.number}${v.id===lifecycle.currentVersionId&&executionReady?" · Current":""}`}))}/>} actions={command&&<Button size="sm" variant="ghost" disabled={!currentExecution} onClick={()=>setRevising(!revising)}>{revising?"Cancel":"Revise"}</Button>}/>
    {revising&&<ChatComposer value={revisionText} label="Describe the revision" submitLabel="Revise prototype" error={error} disabled={pending} textareaProps={{placeholder:"What should change?",onChange:event=>setRevisionText(event.target.value),maxLength:4000}} onSubmit={async()=>{
      if(!command||pending)return;setPending(true);setError("");
      const revised=await runAction(()=>command("feedback",{text:revisionText,commit:version.commit}),{onFormError:setError});setPending(false);
      if(revised==="ok"){clearRevision();setRevising(false);setSelectedVersion("");}
    }}/>}
    <div className="prototype-toolbar"><div className="prototype-view-controls"><PageTabs ariaLabel="Prototype view" value={view} onChange={setView} items={[{value:"preview",label:"Preview"},{value:"changes",label:"Changes"}]}/></div>
      <div className="prototype-toolbar-actions panel-muted-actions">
        {activeUrl&&<Button nativeButton={false} variant="ghost" size="icon-sm" aria-label="Open preview in new tab" render={<a href={activeUrl} target="_blank" rel="noopener noreferrer"/>}><ExternalLink size={15}/></Button>}
        <Button variant="ghost" size="icon-sm" aria-label="Refresh preview" disabled={!activeUrl} onClick={()=>setRefresh(value=>value+1)}><RotateCw size={15}/></Button>
      </div>
    </div>
    <div hidden={view!=="preview"} className="prototype-running">
      {activeUrl ? <iframe key={`${version.id}:${refresh}`} src={activeUrl} title={`Preview version ${version.number}`} referrerPolicy="no-referrer" sandbox="allow-scripts allow-forms allow-same-origin allow-popups" style={{width:"100%",minHeight:520,border:0}}/> : <PreviewMissing failed={version.preview?.status === "failed"} current={currentSelection} canRevise={!!command&&currentExecution} onShowChanges={()=>setView("changes")} onShowCurrent={()=>setSelectedVersion("")}/>}
      {(version.preview?.checks||[]).length>0&&<section className="lifecycle-section" aria-label="Acceptance checks"><PanelContentHeader title="Acceptance checks"/><DividedList>{version.preview.checks.map((check:any)=><CheckEvidenceRow key={check.id} label={check.label||check.name} status={check.status} evidence={check.evidence}/>)}</DividedList></section>}
    </div>
    <section hidden={view!=="changes"} className="prototype-changes" aria-label="Prototype changes">
      {record?.commit&&<p className="prototype-summary">Commit {record.commit}</p>}
      {repository&&<p className="prototype-summary"><a href={repository} target="_blank" rel="noreferrer">Source repository</a></p>}
      {changes.length===0 ? <p className="prototype-summary">Changes are unavailable for this version.</p> : <div className="prototype-change-list">{changes.map((change:any,index:number)=><article className="prototype-change" key={change.id||index}><h3>{change.title||change.path}</h3>{change.summary&&<p>{change.summary}</p>}{change.diff&&<SourceFile filename={change.path||change.title} source={change.diff}/>} {(change.files||[]).map((file:any)=><SourceFile key={file.path} filename={file.path} source={file.diff||file.content||""}/>)}</article>)}</div>}
    </section>
    {validUrl && command && thread.permissions?.approve && <Button disabled={pending||!activePreview||acceptedPreview||optimisticAccepted} onClick={async()=>{setPending(true);setAcceptError("");setOptimisticAccepted(true);await runAction(()=>command("accept",{commit:version.commit,validationId:version.id,previewId:version.previewId,artifactDigest:version.artifactDigest}),{toastId:"prototype:accept",onUncertain:setAcceptError});setOptimisticAccepted(false);setPending(false);}}>{(acceptedPreview||optimisticAccepted)?"Accepted":"Accept preview"}</Button>}
    {acceptError&&<p role="alert">{acceptError}</p>}
    <LifecyclePanel thread={thread} command={command} currentUserId={currentUserId} versionId={version.id}/>
  </PageContent>;
}
/** Why no live preview shows, with the step that exists in that state: only the current version runs one,
 * a failed start leaves the built changes to read (and Revise, when it can run), and a starting preview appears
 * here by itself. */
function PreviewMissing({failed,current,canRevise,onShowChanges,onShowCurrent}:{failed:boolean;current:boolean;canRevise:boolean;onShowChanges:()=>void;onShowCurrent:()=>void}) {
  const [message,action,onAction]=!current
    ? ["Only the current version has a live preview.","Show the current version",onShowCurrent]
    : failed
      ? [`The preview didn’t start. See what was built${canRevise?", or use Revise to describe a fix":""}.`,"See the changes",onShowChanges]
      : ["The preview isn’t ready yet. It shows here when it starts.","See the changes",onShowChanges];
  return <div className="prototype-summary flex flex-wrap items-center gap-2" role="status"><span>{message}</span><Button size="sm" variant="outline" onClick={onAction}>{action}</Button></div>;
}
function SourceFile({filename,source}:{filename:string;source:string}) {
 return <details className="prototype-source-file"><summary><ChevronRight size={13} className="prototype-file-chevron"/><FileCode2 size={14}/><span>{filename}</span></summary><div className="prototype-code" role="region" aria-label={`${filename} changes`} tabIndex={0}><pre><code>{source}</code></pre></div></details>;
}

function isolatedPreviewUrl(value:unknown):string|null {
 try{if(typeof value!=="string")return null;const url=new URL(value);return ["https:","http:"].includes(url.protocol)&&!url.username&&!url.password&&url.origin!==window.location.origin?url.href:null;}catch{return null;}
}
