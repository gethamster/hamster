#!/usr/bin/env python3
"""Opt-in WALGIT atomic promotion proof in an independent disposable repository."""
from __future__ import annotations
import argparse
import importlib.util
import json
import os
from pathlib import Path
import secrets
import subprocess
import tempfile
import urllib.request

SPEC = importlib.util.spec_from_file_location('local_stack', Path(__file__).with_name('local_stack.py'))
local_stack = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(local_stack)
CHECKS = ('atomic_success', 'changed_run_denied', 'changed_main_denied', 'non_fast_forward_denied', 'fixture_main_preserved_after_denials')

RUST_HARNESS = r'''
use releases::{atomic_git::{authorize_git,AtomicPush,push},git::GitRepo};
use std::{error::Error,path::Path,process::{Command,Output}};
fn execute(dir:&Path,args:&[&str])->Result<Output,Box<dyn Error>> {
    let mut command=Command::new("git");
    command.args(["-c","commit.gpgSign=false","-c","core.hooksPath=/dev/null"]).args(args).current_dir(dir);
    authorize_git(&mut command,Some("GIT_ACCEPTANCE_TOKEN"))?;
    Ok(command.output()?)
}
fn git(dir:&Path,args:&[&str])->Result<String,Box<dyn Error>> {
    let output=execute(dir,args)?;
    if !output.status.success(){return Err("fixture Git operation failed".into());}
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}
fn remote_main(dir:&Path)->Result<String,Box<dyn Error>> {
    let output=git(dir,&["ls-remote","origin","refs/heads/main"])?;
    Ok(output.split_whitespace().next().ok_or("fixture main missing")?.into())
}
fn source(remote:&str)->Result<GitRepo,Box<dyn Error>> {
    GitRepo::open_with_auth(remote,"main","refs/heads/run",Some("GIT_ACCEPTANCE_TOKEN"))
}
fn commit(dir:&Path,file:&str,value:&str)->Result<String,Box<dyn Error>> {
    std::fs::write(dir.join(file),value)?;git(dir,&["add",file])?;git(dir,&["commit","--quiet","-m",value])?;git(dir,&["rev-parse","HEAD"])
}
fn transaction(dir:&Path,remote:&str,merge:&str,main:&str,run:&str)->Result<(),Box<dyn Error>> {
    push(AtomicPush{dir,remote,main:"main",branch:"refs/heads/run",merge,expected_main:main,checkpoint:run,token_env:Some("GIT_ACCEPTANCE_TOKEN")})
}
fn main()->Result<(),Box<dyn Error>> {
    let remote=std::env::args().nth(1).ok_or("fixture remote missing")?;
    let temp=tempfile::tempdir()?;let dir=temp.path();
    git(dir,&["init","--quiet","-b","main"])?;git(dir,&["config","user.name","Acceptance"])?;git(dir,&["config","user.email","acceptance@localhost"])?;
    let base=commit(dir,"file","base")?;git(dir,&["remote","add","origin",&remote])?;git(dir,&["push","origin","main"])?;
    git(dir,&["checkout","--quiet","-b","run"])?;let run=commit(dir,"file","checkpoint")?;git(dir,&["push","origin","run"])?;
    let repo=source(&remote)?;let merge=repo.merge_checkpoint(&base,&run,"acceptance-first")?;
    let tree=repo.tree(&run)?;if repo.tree(&merge)?!=tree{return Err("merge tree differs".into());}
    repo.push_main_checked(&merge,&base,&run)?;
    if remote_main(dir)?!=merge{return Err("atomic main promotion missing".into());}
    // Integrate the successful main into the next fixture checkpoint.
    git(dir,&["fetch","origin"])?;git(dir,&["merge","--quiet","--no-edit",&merge])?;
    let run_next=commit(dir,"file","next checkpoint")?;git(dir,&["push","origin","run"])?;
    let candidate=source(&remote)?;let stale_merge=candidate.merge_checkpoint(&merge,&run_next,"acceptance-run-race")?;
    let moved_run=commit(dir,"file","concurrent branch update")?;git(dir,&["push","origin","run"])?;
    let run_denied=candidate.push_main_checked(&stale_merge,&merge,&run_next).is_err();
    if !run_denied || remote_main(dir)?!=merge{return Err("changed Run advanced main".into());}
    // Prepare an accepted candidate, then independently advance fixture main.
    let candidate=source(&remote)?;let stale_main_merge=candidate.merge_checkpoint(&merge,&moved_run,"acceptance-main-race")?;
    git(dir,&["checkout","--quiet","--detach",&merge])?;let moved_main=commit(dir,"main-file","concurrent main update")?;
    git(dir,&["push","origin","HEAD:refs/heads/main"])?;
    let main_denied=candidate.push_main_checked(&stale_main_merge,&merge,&moved_run).is_err();
    if !main_denied || remote_main(dir)?!=moved_main{return Err("changed main was overwritten".into());}
    let forced=format!("{base}:refs/heads/main");let force=execute(dir,&["push","--force","origin",&forced])?;
    let force_denied=!force.status.success();
    if !force_denied || remote_main(dir)?!=moved_main{return Err("force-push policy did not hold".into());}
    println!("{}",serde_json::json!({"atomic_success":true,"changed_run_denied":run_denied,"changed_main_denied":main_denied,"non_fast_forward_denied":force_denied,"fixture_main_preserved_after_denials":true,"built_commit":run,"validated_tree_sha":tree,"merge_commit_sha":merge,"main_after_denials":moved_main,"run_after_denials":moved_run}));
    Ok(())
}
'''


def require(condition, message):
    if not condition: raise ValueError(message)


def fixture_policy():
    return {'version': 1, 'groups': [], 'rules': [
        {'name': 'operator-fixture-only', 'match': {'refs': ['refs/**']},
         'effect': {'protect': {'restricts': ['create', 'update', 'delete'], 'bypass': ['operator']}}},
        {'name': 'no-force-push', 'match': {'refs': ['refs/**']},
         'effect': {'protect': {'restricts': ['force-push'], 'bypass': []}}}]}


def http_request(url, method, token, payload=None):
    body = None if payload is None else json.dumps(payload).encode()
    request = urllib.request.Request(url, method=method, data=body,
        headers={'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json'})
    class NoRedirect(urllib.request.HTTPRedirectHandler):
        def redirect_request(self, *args, **kwargs): return None
    with urllib.request.build_opener(NoRedirect).open(request, timeout=30) as response:
        data = response.read(1024**2 + 1)
        require(len(data) <= 1024**2, 'fixture API response exceeds limit')
        return json.loads(data) if data and method == "GET" else None


def source_identity(release_repo):
    return subprocess.check_output(['git', '-C', str(release_repo), 'rev-parse', 'HEAD'], text=True).strip()


def run_harness(remote, release_repo, *, token):
    require((release_repo / 'Cargo.toml').is_file(), 'Release source checkout is unavailable')
    environment = dict(os.environ, GIT_ACCEPTANCE_TOKEN=token, CARGO_TARGET_DIR=str(release_repo / 'target'))
    with tempfile.TemporaryDirectory(prefix='walgit-live-probe-') as directory:
        root = Path(directory); (root / 'src').mkdir()
        (root / 'src/main.rs').write_text(RUST_HARNESS)
        (root / 'Cargo.toml').write_text('[package]\nname="walgit-live-probe"\nversion="0.0.0"\nedition="2024"\n[dependencies]\nreleases={path=' + json.dumps(str(release_repo)) + '}\nserde_json="1"\ntempfile="3"\n')
        (root / 'Cargo.lock').write_bytes((release_repo / 'Cargo.lock').read_bytes())
        commands = [['cargo', 'generate-lockfile', '--offline', '--manifest-path', str(root / 'Cargo.toml')],
                    ['cargo', 'run', '--quiet', '--locked', '--offline', '--manifest-path', str(root / 'Cargo.toml'), '--', remote]]
        result = None
        for command in commands:
            completed = subprocess.run(command, env=environment, text=True, capture_output=True, timeout=180)
            require(completed.returncode == 0, 'live Release atomic harness failed; credentials were not exported')
            if command[1] == 'run': result = json.loads(completed.stdout)
        return result


def acceptance(scope, state, release_repo, receipt):
    require(scope in local_stack.SCOPES, 'invalid installation scope')
    state, release_repo, receipt = Path(state).resolve(), Path(release_repo).resolve(), Path(receipt).resolve()
    require(not receipt.exists(), 'acceptance receipt already exists')
    credentials = json.loads((state / 'credentials.json').read_text())
    require(credentials.get('scope') == scope, 'private state scope mismatch')
    token = credentials['git_operator']
    repository = 'git-acceptance-' + secrets.token_hex(12)
    base = f'http://127.0.0.1:{local_stack.SCOPES[scope] + 5}/{scope}/{repository}'
    api = base + '/api'; remote = base + '.git'
    created = False; removed = False
    try:
        http_request(api, 'PUT', token); created = True
        policy = fixture_policy(); http_request(api + '/policy', 'PUT', token, policy)
        require(local_stack.normalize_policy(http_request(api + '/policy', 'GET', token)) == policy, 'fixture policy was not verified')
        checks = run_harness(remote, release_repo, token=token)
        require(all(checks.get(check) is True for check in CHECKS), 'live Git acceptance did not pass')
    finally:
        if created:
            http_request(api, 'DELETE', token); removed = True
    result = {'schema_version': 1, 'scope': scope, 'fixture_remote': remote, 'fixture_removed': removed,
              'release_source_commit': source_identity(release_repo), 'checks': checks,
              'mismatched_tree_gate': 'covered by Release signed_tree_mismatch_holds_without_promotion unit test; not exercised against this fixture'}
    local_stack.write_private(receipt, result)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--scope', choices=local_stack.SCOPES, required=True)
    parser.add_argument('--state-dir', type=Path, required=True)
    parser.add_argument('--releases-repo', type=Path, required=True)
    parser.add_argument('--receipt', type=Path, required=True)
    args = parser.parse_args()
    print(json.dumps(acceptance(args.scope, args.state_dir, args.releases_repo, args.receipt), indent=2))


if __name__ == '__main__': main()
