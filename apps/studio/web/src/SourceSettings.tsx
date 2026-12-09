import {repositoryLabel} from './repository-label.mjs';
import {Checkbox} from './components/ui/checkbox';
import { Field, formClass, reloadWarning } from './admin/AdminControls';
import {useEffect,useId,useMemo,useRef,useState} from 'react';
import {useQuery,useQueryClient} from '@tanstack/react-query';
import {request} from './api';
import {useAuth} from './auth/AuthBoundary';
import {settingsQueryKey} from './workspace-query-keys.mjs';
import {GitHubProject} from './GitHubSettings';
import {loadGitHubProject} from './github';
import {rememberSettings,settingsKey} from './settings-cache';
import {firstView} from './source-first-view.mjs';
import {Tabs,TabsContent,TabsList,TabsTrigger} from './components/ui/tabs';
import {Badge} from './components/ui/badge';
import {Button} from './components/ui/button';
import {Input} from './components/ui/input';
import {PillPicker} from './components/PillPicker';
import {ProjectSettings, type ProjectSettingsProps} from './components/ProjectSettings';
import {DetailRow} from './components/DetailRow';
import {DividedList} from './components/DividedList';
import {SettingsActions,SettingsNote,SettingsRow,SettingsSection,SettingsStatus} from './components/SettingsSection';
import {CopyValue} from './components/CopyValue';
import {PanelAddAction} from './components/PanelAddAction';
import {LoadingPulse} from './components/LoadingPulse';
import {FolderGit2,GitBranch} from 'lucide-react';
import {RepositoryPicker,type PickedRepository} from './components/RepositoryPicker';
import { isAccessRefusal, userMessage } from "./api-errors.mjs";
import { runAction } from './run-action';
import {SourceExports,kindLabel,kinds,type ExportKind,type SourceExportState} from './SourceExport';
import {PRODUCT_NAME} from './product-name.mjs';

type Provider = 'github'|'our_git';
type Creation = {operationId:string;name:string;baseBranch:string};
type Connected = {repositoryId:string;fullName:string;displayName?:string;baseBranch:string};
type Source = {exportAvailable?:boolean;exports?:SourceExportState[];provider:Provider;ourGitAvailable:boolean;ourGitCreationAvailable?:boolean;ourGitEnrollmentAvailable?:boolean;ourGitCreations?:Creation[];ourGitRepositories:Connected[];repositories:{repositoryId:string;fullName:string;defaultBranch:string;cloneUrl?:string}[]};
type Available = {repositories:{fullName:string}[]};
const providerLabel:Record<Provider,string> = {github:'GitHub',our_git:'Built-in Git'};
const providerHint:Record<Provider,string> = {github:'Connect repositories through the GitHub app',our_git:`Host repositories in ${PRODUCT_NAME}, or import a copy`};
const path=(org:string,project:string)=>`/api/v1/admin/organizations/${org}/projects/${project}/source`;

export function SourceSettings(props:ProjectSettingsProps) {
 return <ProjectSettings {...props} title="Source" empty="No project available">
  {projectId=><ProjectSource key={`${props.orgId}:${projectId}`} orgId={props.orgId} projectId={projectId}/>}
 </ProjectSettings>;
}

function ProjectSource({orgId,projectId}:{orgId:string;projectId:string}) {
 // Contributors choose, create and connect the project’s repositories. Pasted tokens and exports stay with the organization’s admins.
 const {session}=useAuth();
 const queryClient=useQueryClient();
 const canAdminister=!!session.organizations.find(org=>org.id===orgId)?.canManageOrganization;
 const sourceKey=useMemo(()=>settingsQueryKey(orgId,projectId,session.user.id,'source'),[orgId,projectId,session.user.id]);
 const githubKey=useMemo(()=>settingsQueryKey(orgId,projectId,session.user.id,'source-github'),[orgId,projectId,session.user.id]);
 const mounted=useRef(true);
 const [error,setError]=useState('');
 const [refused,setRefused]=useState(false);
 const [selectedView,setSelectedView]=useState<Provider|null>(null);
 const latchedView=useRef<Provider|null>(null);

 useEffect(()=>{
  mounted.current=true;
  setError('');
  setRefused(false);
  return()=>{mounted.current=false;};
 },[sourceKey]);

 // The project's GitHub read decides only the first view, and fills the GitHub view's cache. A failed read counts as GitHub not set up.
 const githubQuery=useQuery({
  queryKey:githubKey,
  staleTime:30_000,
  retry:false,
  queryFn:async({signal})=>{
   const data=await loadGitHubProject(orgId,projectId,signal);
   rememberSettings(settingsKey('github',orgId,projectId),data);
   return data;
  },
 });

 const sourceQuery=useQuery<Source>({
  queryKey:sourceKey,
  staleTime:30_000,
  retry:false,
  queryFn:async({signal})=>{
   try{
    const next=await request<Source>(path(orgId,projectId),{signal});
    if(!next||!Array.isArray(next.repositories)||!Array.isArray(next.ourGitRepositories)){
     throw new TypeError('Invalid source settings response.');
    }
    if(mounted.current&&!signal.aborted){setError('');setRefused(false);}
    return next;
   }catch(failure){
    if(!signal.aborted&&mounted.current){
     if(isAccessRefusal(failure)){
      queryClient.removeQueries({queryKey:sourceKey,exact:true});
      setError(userMessage(failure));
      setRefused(true);
     }else if(queryClient.getQueryData(sourceKey)===undefined){
      setError(userMessage(failure));
      setRefused(false);
     }
    }
    throw failure;
   }
  },
 });

 const source=sourceQuery.data??null;
 const githubReady=!!(githubQuery.data?.configured&&!githubQuery.data?.unusable);
 // Only an empty project's first view depends on GitHub, so only that case waits for its read.
 const needsGitHub=!!source&&firstView(source,true)!==firstView(source,false);
 const computedView=source&&(!needsGitHub||!githubQuery.isPending)?firstView(source,githubReady):null;
 if(!latchedView.current&&computedView)latchedView.current=computedView;
 const view=selectedView??latchedView.current;

 /** Reloads the source on screen. A refusal replaces it; any other failure calls `report`, if given. Resolves false when it failed. */
 const refresh=async(report?:(failure:unknown)=>void)=>{
  try{
   const next=await request<Source>(path(orgId,projectId));
   if(mounted.current){
    queryClient.setQueryData(sourceKey,next);
    setError('');
    setRefused(false);
   }
   return true;
  }catch(e){
   if(mounted.current){
    if(isAccessRefusal(e)){
     queryClient.removeQueries({queryKey:sourceKey,exact:true});
     setError(userMessage(e));
     setRefused(true);
    }else report?.(e);
   }
   return false;
  }
 };

 if(error)return <div className="grid gap-3"><p role="alert" className="text-sm text-destructive">{error}</p>{!refused&&<Button size="sm" variant="secondary" className="justify-self-start" onClick={()=>{setError('');void sourceQuery.refetch();}}>Try again</Button>}</div>;
 if(!source||!view)return <LoadingPulse label="Loading source…" />;
 const active=source.provider;
 // An installation without Built-in Git has one provider, so it offers no choice.
 const choice=source.ourGitAvailable||active==='our_git';
 const inUse=(value:Provider)=>value===active&&source.repositories.length>0;
 // One warning per save: the source's only when the GitHub reload did not already warn.
 const content=view==='github'?<GitHubProject orgId={orgId} projectId={projectId} canConnect={canAdminister} initialRepositories={source.provider==='github'?source.repositories:undefined} onSaved={github=>refresh(async failure=>{if(await github)reloadWarning('source settings','source:reload',failure)})}/>:<OurGit org={orgId} project={projectId} source={canAdminister?source:{...source,exportAvailable:false,exports:[]}} githubReady={githubReady} canAdminister={canAdminister} refresh={refresh}/>;
 if(!choice)return content;
 return <Tabs value={view} onValueChange={value=>setSelectedView(value as Provider)} className="gap-5">
  <TabsList variant="option" aria-label="Source provider" className="grid-cols-1 sm:grid-cols-2">
   {(['github','our_git'] as const).map(value=><TabsTrigger key={value} value={value}>
    <span className="flex w-full min-w-0 items-center gap-2"><span className="truncate">{providerLabel[value]}</span>{inUse(value)&&<Badge variant="outline">In use</Badge>}</span>
    <span className="w-full truncate text-xs font-normal text-muted-foreground" title={providerHint[value]}>{providerHint[value]}</span>
   </TabsTrigger>)}
  </TabsList>
  {view!==active&&source.repositories.length>0&&<p role="note" className="text-sm">Saving {providerLabel[view]} repositories switches the project’s source provider from {providerLabel[active]}.</p>}
  <TabsContent value={view}>{content}</TabsContent>
 </Tabs>;
}

function OurGit({org,project,source:data,githubReady,canAdminister,refresh}:{org:string;project:string;source:Source;githubReady:boolean;canAdminister:boolean;refresh:(report?:(failure:unknown)=>void)=>Promise<boolean>}) {
 const {session}=useAuth();
 const queryClient=useQueryClient();
 const availableKey=useMemo(()=>settingsQueryKey(org,project,session.user.id,'source-our-git-available'),[org,project,session.user.id]);
 const [error,setError]=useState('');const [notice,setNotice]=useState('');const [busy,setBusy]=useState(false);const [form,setForm]=useState<'create'|'import'|null>(null);
 const [name,setName]=useState('');const [branch,setBranch]=useState('main');const [token,setToken]=useState('');const [operation,setOperation]=useState(()=>crypto.randomUUID());
 const [hostKind,setHostKind]=useState<ExportKind>('github');const [remote,setRemote]=useState('');const [keepUpdated,setKeepUpdated]=useState(true);
 const [editing,setEditing]=useState(false);const errorId=useId();
 // A retried enrollment of the same repository and branch keeps its operation identity.
 const operations=useRef(new Map<string,string>());
 const enrollment=!!data.ourGitAvailable&&!!data.ourGitEnrollmentAvailable;
 const availableQuery=useQuery<string[]>({
  queryKey:availableKey,
  enabled:enrollment,
  staleTime:60_000,
  retry:false,
  queryFn:async({signal})=>{
   const result=await request<Available>(path(org,project)+'/our-git/available',{signal});
   return result.repositories.map(item=>item.fullName);
  },
 });
 const available=availableQuery.data??null;
 const listError=enrollment&&!availableQuery.isFetching&&availableQuery.error&&!availableQuery.data?userMessage(availableQuery.error):'';
 async function act(run:()=>Promise<void>,id?:string){setBusy(true);setError('');setNotice('');try{await runAction(run,{toastId:id,onFormError:setError})}finally{setBusy(false)}}
 const selectionPath=path(org,project)+'/our-git/selection';
 async function choose(repositoryId:string){
  await request(selectionPath,{method:'PUT',body:JSON.stringify({repositoryId})});
  await refresh(failure=>reloadWarning('source settings','source:reload',failure));
  setNotice('Repository connected.');
 }
 async function enroll(fullName:string,baseBranch:string,operationId:string){
  const result=await request<{repositoryId:string}>(path(org,project)+'/our-git/installation',{method:'POST',body:JSON.stringify({operationId,fullName,baseBranch})});
  void queryClient.invalidateQueries({queryKey:availableKey});
  return result.repositoryId;
 }
 async function save(chosen:PickedRepository[]){
  const repositoryIds:string[]=[];
  for(const pick of chosen){
   const connected=data.ourGitRepositories.find(repo=>repo.fullName===pick.key&&repo.baseBranch===pick.branch);
   if(connected){
    repositoryIds.push(connected.repositoryId);
   }else{
    if(!enrollment)throw new Error('Select this repository and branch from the installation’s available repositories.');
    const key=`${pick.key}@${pick.branch}`;
    const operationId=operations.current.get(key)??crypto.randomUUID();
    operations.current.set(key,operationId);
    repositoryIds.push(await enroll(pick.key,pick.branch,operationId));
   }
  }
  await request(selectionPath,{method:'PUT',body:JSON.stringify({repositoryIds})});
  await refresh(failure=>reloadWarning('source settings','source:reload',failure));
  setEditing(false);
 }
 async function createRepository(input:Creation){
  try{const result=await request<{repositoryId:string}>(path(org,project)+'/our-git/create',{method:'POST',body:JSON.stringify(input)});void queryClient.invalidateQueries({queryKey:availableKey});await choose(result.repositoryId);setForm(null);setOperation(crypto.randomUUID());setNotice('Repository created.');}
  catch(error){await refresh();throw error;}
 }
 // The copy succeeds even when keeping the other host updated fails; that failure shows after the repository is connected.
 async function importRepository(){
  const from={kind:hostKind,remote:remote.trim(),token};
  let repositoryId:string;
  try{repositoryId=(await request<{repositoryId:string}>(path(org,project)+'/our-git/create',{method:'POST',body:JSON.stringify({operationId:operation,name,baseBranch:branch,from})})).repositoryId}
  catch(error){await refresh();throw error;}
  void queryClient.invalidateQueries({queryKey:availableKey});
  let exportError='';
  if(data.exportAvailable&&keepUpdated){try{await request(path(org,project)+'/our-git/repositories/'+repositoryId+'/export',{method:'PUT',body:JSON.stringify(from)})}catch(e){exportError=userMessage(e)}}
  await choose(repositoryId);setToken('');setRemote('');setForm(null);setOperation(crypto.randomUUID());setNotice('Repository imported.');
  if(exportError)setError(exportError);
 }
 function closeForm(){setForm(null);setError('');setToken('')}
 function openForm(next:'create'|'import'){setForm(next);setHostKind('github');setRemote('');setKeepUpdated(true);setEditing(false);setName('');setBranch('main');setToken('');setOperation(crypto.randomUUID());}
 if(!data.ourGitAvailable)return <SettingsStatus label="Built-in Git" description="Not configured" />;
 const current=data.provider==='our_git'?data.repositories:[];
 // Connected repositories (by name, with the branch they were connected on) and the rest the installation can see.
 const names=[...new Set([...data.ourGitRepositories.map(repo=>repo.fullName),...(available??[])])].sort();
 const choices=names.map(fullName=>({key:fullName,fullName,defaultBranch:current.find(repo=>repo.fullName===fullName)?.defaultBranch??data.ourGitRepositories.find(repo=>repo.fullName===fullName)?.baseBranch??'main'}));
 const loading=enrollment&&(availableQuery.isLoading||(!availableQuery.data&&availableQuery.isFetching));
 return <div className="grid gap-4" aria-busy={busy}>{error&&!form&&<p role="alert" className="text-sm text-destructive">{error}</p>}{notice&&<p role="status" className="text-sm">{notice}</p>}
  {listError&&<div className="grid gap-2"><p role="alert" className="text-sm text-destructive">{listError}</p><Button size="sm" variant="secondary" className="justify-self-start" onClick={()=>void availableQuery.refetch()}>Try again</Button></div>}
  <SettingsSection label="Repositories" className="[&>div:first-child]:flex-wrap" actions={<>
   {!form&&!editing&&!loading&&(choices.length>0||current.length>0)&&<Button variant="secondary" size="sm" disabled={busy} onClick={()=>{setError('');setEditing(true)}}>Select repositories</Button>}
   {!editing&&data.ourGitCreationAvailable&&<>
    {(!form||form==='create')&&<PanelAddAction label="Create repository" open={form==='create'} disabled={busy} onToggle={()=>form?closeForm():openForm('create')}/>}
    {(!form||form==='import')&&<PanelAddAction label="Import repository" open={form==='import'} disabled={busy} onToggle={()=>form?closeForm():openForm('import')}/>}
   </>}
  </>}>
   {!editing&&!form&&<DividedList card><DetailRow icon={<FolderGit2 size={16}/>} title={current.length?current.map(repo=>`${repositoryLabel(repo.fullName)}: ${repo.defaultBranch}`).join(', '):loading?'Loading repositories…':choices.length?'No repositories selected':'No repositories available'} /></DividedList>}
   {editing&&<RepositoryPicker legend="Built-in Git repositories" busy={busy} repositories={choices}
    initial={current.filter(repo=>names.includes(repo.fullName)).map(repo=>({key:repo.fullName,branch:repo.defaultBranch}))}
    onSave={chosen=>void act(()=>save(chosen))} onCancel={()=>{setEditing(false);setError('')}}/>}
  {form==='create'&&<form className={formClass} aria-describedby={error?errorId:undefined} onSubmit={e=>{e.preventDefault();void act(()=>createRepository({operationId:operation,name,baseBranch:branch}))}}>
   <Field label="Repository name"><Input required autoFocus placeholder="my-project" maxLength={64} pattern={"[a-zA-Z0-9][a-zA-Z0-9_\\-]*"} value={name} onChange={e=>{setName(e.target.value);setOperation(crypto.randomUUID())}} disabled={busy}/></Field>
   <Field label="Base branch"><Input required value={branch} onChange={e=>{setBranch(e.target.value);setOperation(crypto.randomUUID())}} disabled={busy}/></Field>
   {error&&<p id={errorId} role="alert" className="text-sm text-destructive">{error}</p>}
   <SettingsActions busy={busy} submitLabel="Create and use repository" busyLabel="Creating…" />
  </form>}
  {form==='import'&&<form className={formClass} aria-describedby={error?errorId:undefined} onSubmit={e=>{e.preventDefault();void act(importRepository)}}>
   <p className="text-sm text-muted-foreground">{PRODUCT_NAME} copies a branch from another Git host into a new repository hosted here.{githubReady&&' To use a GitHub repository without copying it, choose GitHub above.'}</p>
   <Field label="Repository name"><Input required autoFocus placeholder="my-project" maxLength={64} pattern={"[a-zA-Z0-9][a-zA-Z0-9_\\-]*"} value={name} onChange={e=>{setName(e.target.value);setOperation(crypto.randomUUID())}} disabled={busy}/></Field>
   <Field label="Copy from"><PillPicker variant="field" ariaLabel="Git host" value={hostKind} onChange={value=>{setHostKind(value as ExportKind);setOperation(crypto.randomUUID())}} options={kinds.map(value=>({value,label:kindLabel[value]}))}/></Field>
   <Field label="Repository address"><Input required type="url" autoComplete="off" placeholder="https://gitlab.com/team/app.git" value={remote} onChange={e=>{setRemote(e.target.value);setOperation(crypto.randomUUID())}} disabled={busy}/></Field>
   <Field label="Branch"><Input required value={branch} onChange={e=>{setBranch(e.target.value);setOperation(crypto.randomUUID())}} disabled={busy}/></Field>
   <Field label="Access token"><Input required type="password" autoComplete="off" value={token} onChange={e=>setToken(e.target.value)} disabled={busy}/></Field>
   <p className="text-sm text-muted-foreground">The token needs read access. {PRODUCT_NAME} keeps it only if you connect the remote repository below.</p>
   {data.exportAvailable&&<div className="grid gap-1"><label className="flex items-center gap-2 text-sm"><Checkbox checked={keepUpdated} onCheckedChange={setKeepUpdated} disabled={busy} aria-describedby="import-keep-hint"/>Keep the remote repository connected</label><p id="import-keep-hint" className="text-sm text-muted-foreground">{PRODUCT_NAME} opens a remote pull request when a thread submits a change for review. Merges here update its base branch. Changes on the remote are not read back. The token must write repository contents and pull requests.</p></div>}
   {error&&<p id={errorId} role="alert" className="text-sm text-destructive">{error}</p>}
   <SettingsActions busy={busy} submitLabel="Import" busyLabel="Importing…" />
  </form>}
  </SettingsSection>
  {!editing&&<CloneAddresses repositories={current}/>}
  {!!data.ourGitCreations?.length&&<SettingsSection label="Finish creating a repository"><DividedList card>{data.ourGitCreations.map(item=><DetailRow key={item.operationId} icon={<GitBranch size={16}/>} title={item.name} meta={item.baseBranch} actions={<Button variant="outline" size="sm" disabled={busy||!data.ourGitCreationAvailable} onClick={()=>void act(()=>createRepository(item),'source:resume')}>Resume creation</Button>}/>)}</DividedList></SettingsSection>}
  {canAdminister&&data.provider==='our_git'&&<SourceExports base={path(org,project)} repositories={current} available={!!data.exportAvailable} exports={data.exports??[]} refresh={refresh}/>}
 </div>;
}

/** Where members clone and push each selected repository, with the credential they use for it. */
function CloneAddresses({repositories}:{repositories:Source['repositories']}) {
 const listed=repositories.filter(repo=>repo.cloneUrl);
 if(!listed.length)return null;
 return <SettingsSection label="Clone address">
  <DividedList card>{listed.map(repo=><SettingsRow key={repo.repositoryId} label={repositoryLabel(repo.fullName)} control={<CopyValue value={repo.cloneUrl!} label="Clone address" toastId="source:copy-clone"/>}/>)}</DividedList>
  <SettingsNote>To clone or push, create an access token in <a className="underline underline-offset-2" href="#settings/personal-source">Settings → Personal → Source</a>. Use it as your Git password.</SettingsNote>
 </SettingsSection>;
}
