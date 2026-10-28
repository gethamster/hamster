#!/usr/bin/env python3
"""Read-only, redacted checks of a real Chief trial. Never emits private transcripts.

This is a contract probe, not a substitute for actual-client or full case qualification.
Credentials are loaded only from private fixture files; output contains IDs and hashes.
"""
import argparse
import hashlib
import json
from pathlib import Path
import time
import urllib.error
import urllib.request


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--runtime', type=Path, required=True)
    parser.add_argument('--foundation-runtime', type=Path, required=True)
    parser.add_argument('--thread', required=True)
    parser.add_argument('--conversation', required=True)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    fixture = json.loads((args.runtime / 'fixture/clients.json').read_text())
    service = json.loads((args.foundation_runtime / 'mcp-service.env.json').read_text())
    clients = fixture['clients']

    def owner_history(client):
        request = urllib.request.Request(
            'http://127.0.0.1:18790/internal/agent-access/operations',
            data=json.dumps({'grant_id': clients[client]['grant'],
                             'operation': 'conversations.get',
                             'arguments': {'conversationId': args.conversation}}).encode(),
            headers={'Content-Type': 'application/json',
                     'Authorization': 'Bearer ' + service['ADAM_FOUNDRY_SERVICE_SECRET']})
        try:
            with urllib.request.urlopen(request, timeout=30) as response:
                return response.status, json.load(response)
        except urllib.error.HTTPError as error:
            return error.code, None

    def mcp(client, operation, arguments):
        request = urllib.request.Request(
            'http://127.0.0.1:18791/eve/v1/mcp',
            data=json.dumps({'jsonrpc': '2.0', 'id': 1, 'method': 'tools/call',
                             'params': {'name': 'system_workflow', 'arguments': {
                                 'operation': operation, 'arguments': arguments}}}).encode(),
            headers={'Content-Type': 'application/json', 'Accept': 'application/json, text/event-stream',
                     'Authorization': 'Bearer ' + clients[client]['token']})
        started = time.monotonic()
        with urllib.request.urlopen(request, timeout=30) as response:
            raw = response.read().decode()
            if response.headers.get('Content-Type', '').startswith('text/event-stream'):
                messages = [json.loads(line[6:]) for line in raw.splitlines() if line.startswith('data: ')]
                envelope = next(message for message in messages if message.get('id') == 1)
            else:
                envelope = json.loads(raw)
        result = envelope['result']
        body = result.get('structuredContent')
        if body is None:
            body = json.loads(result['content'][0]['text'])
        return body['httpStatus'], body['data'], round(time.monotonic() - started, 4)

    def summary(history):
        events = history['events']
        return {'session': history['agentSessionId'],
                'turns': [e['data']['turnId'] for e in events if e['type'] == 'turn.started'],
                'model_steps': sum(e['type'] == 'step.started' for e in events),
                'last_event': events[-1]['type'] if events else None}

    code, before = owner_history(1)
    assert code == 200, 'Private owner history unavailable'
    reads = [mcp(i, 'team.get', {'threadId': args.thread}) for i in (0, 1)]
    code, after = owner_history(1)
    assert code == 200
    private_denial, _ = owner_history(0)
    outside, _, _ = mcp(2, 'team.get', {'threadId': args.thread})
    accepted = [mcp(i, 'knowledge.accepted', {'applicability': 'reviewer-settings'}) for i in (0, 1)]
    before_count, after_count = summary(before), summary(after)
    observations = []
    for event in after['events']:
        if event['type'] != 'action.result':
            continue
        result = event['data']['result']
        output = result.get('output')
        if not isinstance(output, dict) or result.get('toolName') != 'system_knowledge_files':
            continue
        observations.append({'turn': event['data']['turnId'], 'sandbox': output.get('sandboxId'),
                             'base_revision': output.get('baseRevision'), 'draft': output.get('draft', False),
                             'path': output.get('path'),
                             'files': [{'id': f['id'], 'path': f['path'],
                                        'sha256': hashlib.sha256(f['content'].encode()).hexdigest()}
                                       for f in output.get('files', [])]})
    questions = reads[0][1].get('questions', [])
    checks = {
        'both_members_read_shared_state': all(r[0] == 200 for r in reads),
        'private_conversation_denied_to_other_member': private_denial in (403, 404),
        'other_project_denied': outside in (403, 404),
        'same_session_across_read': before_count['session'] == after_count['session'],
        'no_new_turn_for_reads': before_count['turns'] == after_count['turns'],
        'no_new_model_step_during_reads': before_count['model_steps'] == after_count['model_steps'],
        'two_members_retrieve_same_accepted_revision': all(a[0] == 200 for a in accepted) and accepted[0][1] == accepted[1][1],
        'founder_answer_attributed': bool(questions) and all(q['answeredBy'] == clients[0]['actor'] for q in questions),
    }
    receipt = {'scope': 'partial real Chief and direct MCP checks; not ALIGN-01/TEAM-01 acceptance',
               'thread': args.thread, 'conversation': args.conversation,
               'actors': [c['actor'] for c in clients[:2]], 'before': before_count, 'after': after_count,
               'reads_seconds': [r[2] for r in reads], 'checks': checks,
               'question_ids': [q['id'] for q in questions], 'filesystem_observations': observations,
               'private_denial_http': private_denial, 'other_project_denial_http': outside,
               'busy_read_qualification': 'not established by this read-only snapshot; requires correlated active-step timing',
               'accepted': [{'file': d['acceptance']['fileId'], 'revision': d['acceptance']['revision'],
                             'sha256': hashlib.sha256(d['file']['content'].encode()).hexdigest()}
                            for d in accepted[0][1].get('decisions', [])]}
    args.output.write_text(json.dumps(receipt, indent=2) + '\n')
    print(json.dumps({'checks': checks, 'receipt': str(args.output)}))
    if not all(checks.values()):
        raise SystemExit(1)


if __name__ == '__main__':
    main()
