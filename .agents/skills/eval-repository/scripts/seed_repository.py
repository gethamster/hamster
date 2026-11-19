#!/usr/bin/env python3
"""Load a repository into a `cargo dev` stack's Our Git and connect it to the eval project.

    SUPABUILD_DEV_SLOT=N python3 -I .agents/skills/eval-repository/scripts/seed_repository.py \
        --from <checkout> [--ref <ref>] [--name <name>] [--project <id>] [--history]

It makes a snapshot of `<ref>` (one commit holding its tree; `--history` keeps the commits),
creates the repository in the slot's Our Git, pushes the snapshot through Studio's `/git/`
and connects the new repository to the project through Studio, as Source settings does.
Each name is used once: a repository that exists is refused.
"""
import argparse
import json
import os
import subprocess
import sys
import tempfile
import urllib.error
import urllib.request
import uuid
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "live-eval" / "scripts"))
import live_eval  # noqa: E402

STUDIO_BASE_PORT = 28800


def run(*command, **options):
    done = subprocess.run(command, capture_output=True, text=True, **options)
    if done.returncode != 0:
        raise SystemExit(f"{' '.join(command[:4])} failed:\n{(done.stderr or done.stdout).strip()[-800:]}")
    return done.stdout.strip()


def publish(bare, full_name):
    """Create `full_name` in Our Git and push the snapshot's `main`, as the Source principal."""
    tokens = live_eval.state_dir() / "our-git" / "tokens.json"
    if not tokens.exists():
        raise SystemExit(
            "This slot has no Our Git: set SUPABUILD_DEV_OUR_GIT=1 in .env and start it with `cargo dev up`."
        )
    authorization = f"Bearer {json.loads(tokens.read_text())['source']}"
    git = f"http://127.0.0.1:{STUDIO_BASE_PORT + live_eval.slot() * live_eval.PORT_STEP}/git/{full_name}"
    create = urllib.request.Request(git, method="PUT", headers={"Authorization": authorization})
    try:
        urllib.request.urlopen(create, timeout=60).close()
    except urllib.error.URLError as error:
        raise SystemExit(f"Our Git did not create {full_name}: {error}. Is the slot running with Our Git?")
    # The token goes to git in its environment: it must not show in `ps` or a trace.
    environment = os.environ | {
        "GIT_CONFIG_COUNT": "2",
        "GIT_CONFIG_KEY_0": "http.extraHeader",
        "GIT_CONFIG_VALUE_0": f"Authorization: {authorization}",
        "GIT_CONFIG_KEY_1": "credential.helper",
        "GIT_CONFIG_VALUE_1": "",
    }
    run("git", "-C", str(bare), "push", "--quiet", f"{git}.git", "refs/heads/main", env=environment)


def snapshot(source, ref, history, bare):
    """A bare repository holding `ref` on `main`, in one pack."""
    run("git", "init", "--quiet", "--bare", str(bare))
    if history:
        commit = run("git", "-C", source, "rev-parse", "--verify", f"{ref}^{{commit}}")
    else:
        short = run("git", "-C", source, "rev-parse", "--short", ref)
        commit = run(
            "git", "-C", source, "-c", "user.name=Eval", "-c", "user.email=eval@example.com",
            "commit-tree", f"{ref}^{{tree}}", "-m", f"Snapshot of {Path(source).resolve().name} at {short} for live evals",
        )
    run("git", "-C", source, "push", "--quiet", str(bare), f"{commit}:refs/heads/main")
    run("git", "-C", str(bare), "symbolic-ref", "HEAD", "refs/heads/main")
    run("git", "-C", str(bare), "repack", "-ad", "--quiet")
    files = len(run("git", "-C", str(bare), "ls-tree", "-r", "--name-only", "main").splitlines())
    return commit, files


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--from", dest="source", required=True, help="a checkout of the repository to load")
    parser.add_argument("--ref", default="HEAD", help="the commit, branch or tag to load (default HEAD)")
    parser.add_argument("--name", help="the repository's name in Our Git (default <checkout>-snapshot)")
    parser.add_argument("--project", help="the Studio project to connect it to (default: the account's first)")
    parser.add_argument("--history", action="store_true", help="keep the commit history, not one snapshot commit")
    args = parser.parse_args()

    browser = live_eval.Browser(live_eval.origin())
    session = live_eval.sign_in(browser, False)
    org = session["organizations"][0]["id"]
    project = args.project or (session.get("projects") or [{}])[0].get("id")
    if not project:
        raise SystemExit("The account has no project yet: create one in Studio first.")
    name = args.name or f"{Path(args.source).resolve().name}-snapshot"
    # Studio lists and enrolls only repositories under the installation's own owner.
    full_name = f"system-{org.replace('-', '')}/{name}"
    base = f"/api/v1/admin/organizations/{org}/projects/{project}/source/our-git"
    listed = [r["fullName"] for r in browser.json("GET", base + "/available").get("repositories", [])]
    if full_name in listed:
        raise SystemExit(f"{full_name} already exists: pass another --name.")

    with tempfile.TemporaryDirectory() as scratch:
        bare = Path(scratch) / "snapshot.git"
        commit, files = snapshot(args.source, args.ref, args.history, bare)
        publish(bare, full_name)

    enrolled = browser.json(
        "POST", base + "/installation",
        {"operationId": str(uuid.uuid4()), "fullName": full_name, "baseBranch": "main"},
    )
    selected = browser.json("PUT", base + "/selection", {"repositoryId": enrolled["repositoryId"]})
    print(json.dumps({
        "repository": full_name,
        "repositoryId": enrolled["repositoryId"],
        "sourceId": f"repository:our_git:{enrolled['repositoryId']}",
        "commit": commit,
        "files": files,
        "project": project,
        "connected": selected.get("repositoryIds", []),
    }, indent=2))
    print(
        "Check that Chief can read it: `live_eval.py call read '{\"path\":\"source\"}'` lists the repository, and a "
        "Discovery ask's research_list returns it. If it returns no sources, the member lacks git_read on the "
        "project: grant it in Studio (see the skill).",
        file=sys.stderr,
    )


if __name__ == "__main__":
    main()
