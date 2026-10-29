#!/usr/bin/env python3
"""Opt-in live duplicate-follow-up/busy-read probe; emits redacted observations only.
Use a fresh operation ID for each trial. Requires an already answered local team thread.
This scripted probe does not qualify the two-actual-client assertion.
"""
import argparse,concurrent.futures,datetime,json,pathlib,time,urllib.request
parser=argparse.ArgumentParser(description=__doc__)
parser.add_argument('--runtime',type=pathlib.Path,required=True)
parser.add_argument('--foundation-runtime',type=pathlib.Path,required=True)
parser.add_argument('--thread',required=True)
parser.add_argument('--conversation',required=True)
parser.add_argument('--operation',required=True)
parser.add_argument('--output',type=pathlib.Path,required=True)
args=parser.parse_args()
r=args.runtime;c=json.loads((r/'fixture/clients.json').read_text());secret=json.loads((args.foundation_runtime/'mcp-service.env.json').read_text())['ADAM_FOUNDRY_SERVICE_SECRET'];thread=args.thread;conversation=args.conversation
def history():
 q=urllib.request.Request('http://127.0.0.1:18790/internal/agent-access/operations',data=json.dumps({'grant_id':c['clients'][1]['grant'],'operation':'conversations.get','arguments':{'conversationId':conversation}}).encode(),headers={'Content-Type':'application/json','Authorization':'Bearer '+secret})
 with urllib.request.urlopen(q,timeout=30) as f:return json.load(f)
def mcp(i,op,args):
 q=urllib.request.Request('http://127.0.0.1:18791/eve/v1/mcp',data=json.dumps({'jsonrpc':'2.0','id':1,'method':'tools/call','params':{'name':'system_workflow','arguments':{'operation':op,'arguments':args}}}).encode(),headers={'Content-Type':'application/json','Accept':'application/json, text/event-stream','Authorization':'Bearer '+c['clients'][i]['token']})
 t=time.monotonic()
 with urllib.request.urlopen(q,timeout=30) as f:
  x=next(json.loads(line[6:]) for line in f.read().decode().splitlines() if line.startswith('data: '))['result'];v=x.get('structuredContent') or json.loads(x['content'][0]['text'])
 return {'http':v['httpStatus'],'seconds':time.monotonic()-t,'state':v['data'].get('state')}
def summary(h):
 es=h['events'];return {'session':h['agentSessionId'],'turns':[e['data']['turnId'] for e in es if e['type']=='turn.started'],'steps_started':sum(e['type']=='step.started' for e in es),'steps_completed':sum(e['type']=='step.completed' for e in es),'last':es[-1]['type']}
base=summary(history());message={'threadId':thread,'operationId':args.operation,'message':'First read the retained unpublished scope draft without changing it, then reconcile shared filesystem changes while preserving the draft. Inspect the accepted reviewer-settings decision; the unrelated billing-receipts guidance must not change this feature scope. Carefully compare the scope to the mandatory organization review checks, explain why the clarified scope preserves the invariant, and record a concise shared progress update citing the exact decision and draft IDs. Keep all files unchanged; do not publish, accept, implement or create new work.'}
with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool: admissions=list(pool.map(lambda _:mcp(1,'team.message',message),range(2)))
deadline=time.monotonic()+45
observation=None
while time.monotonic()<deadline:
 before=summary(history())
 if len(before['turns'])>len(base['turns']) and before['steps_started']>before['steps_completed']:
  started=datetime.datetime.now(datetime.timezone.utc).isoformat()
  with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:reads=list(pool.map(lambda i:mcp(i,'team.get',{'threadId':thread}),[0,1]))
  after=summary(history());observation={'at':started,'before':before,'reads':reads,'after':after};break
 time.sleep(1)
receipt={'scope':'actual Chief busy-read and concurrent duplicate follow-up probe; scripted callers, not two actual clients','thread':thread,'baseline':base,'admissions':admissions,'observation':observation}
args.output.write_text(json.dumps(receipt,indent=2));print(json.dumps(receipt))
assert observation,'No active inference interval observed; busy-read check remains unrun'
assert before['session']==after['session'] and before['turns']==after['turns']
assert before['steps_started']==after['steps_started'],'Existing inference advanced during sampling; repeat to isolate no-new-inference interval'
assert all(x['http']==200 for x in reads)
