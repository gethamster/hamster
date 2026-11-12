#!/usr/bin/env python3
"""Load a repository into a `cargo dev` stack's Our Git and connect it to the eval project.

    SUPABUILD_DEV_SLOT=N python3 -I .agents/skills/eval-repository/scripts/seed_repository.py \
        --from <checkout> [--ref <ref>] [--name <name>] [--project <id>] [--history]

It makes a snapshot of `<ref>` (one commit holding its tree; `--history` keeps the commits),
copies it into the slot's Our Git container, loads it with WALGIT's own `import` command and
connects the new repository to the project through Studio, as Source settings does.
Import creates a repository: it does not move a branch that exists, so each name is used once.
"""
import argparse
import json
import subprocess
import sys
import tempfile
import uuid
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "live-eval" / "scripts"))
import live_eval  # noqa: E402

CONFIG = "/config/walgit.toml"


def run(*command, **options):
    done = subprocess.run(command, capture_output=True, text=True, **options)
    if done.returncode != 0:
        raise SystemExit(f"{' '.join(command[:4])} failed:\n{(done.stderr or done.stdout).strip()[-800:]}")
    return done.stdout.strip()


def container():
    slot = live_eval.slot()
    name = "supabuild-dev-our-git" if slot == 0 else f"supabuild-dev-{slot}-our-git"
    running = run("docker", "ps", "--format", "{{.Names}}").splitlines()
    if name not in running:
        raise SystemExit(
            f"{name} is not running: set SUPABUILD_DEV_OUR_GIT=1 in .env and start this slot with `cargo dev up`."
        )
    return name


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
        raise SystemExit(f"{full_name} already exists. Import does not move an existing branch: pass another --name.")

    git = container()
    with tempfile.TemporaryDirectory() as scratch:
        bare = Path(scratch) / "snapshot.git"
        commit, files = snapshot(args.source, args.ref, args.history, bare)
        inside = f"/tmp/eval-{uuid.uuid4().hex[:12]}.git"
        run("docker", "cp", "--quiet", str(bare), f"{git}:{inside}")
    try:
        # The import must write as the server does, or the server cannot read what it stored.
        owner = run("docker", "exec", git, "stat", "-c", "%u:%g", "/data/cache")
        run("docker", "exec", git, "chown", "-R", owner, inside)
        imported = run(
            "docker", "exec", "-u", owner, "-e", "HOME=/tmp", git,
            "walgit", "import", "--config", CONFIG, "--from", inside, "--refs", "refs/heads/main", full_name,
        )
    finally:
        subprocess.run(["docker", "exec", git, "rm", "-rf", inside], capture_output=True)
    summary = [line for line in imported.splitlines() if line.startswith(("imported", "pack:", "  rejected"))]
    # The summary line counts rejections ("0 rejected"); a rejected ref has a line of its own.
    if any(line.lstrip().startswith("rejected") for line in summary):
        raise SystemExit("The import was rejected:\n" + "\n".join(summary))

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
        "import": summary,
    }, indent=2))
    print(
        "Check that Chief can read it: `live_eval.py call read '{\"path\":\"source\"}'` lists the repository, and a "
        "Discovery ask's research_list returns it. If it returns no sources, the member lacks git_read on the "
        "project: grant it in Studio (see the skill).",
        file=sys.stderr,
    )


if __name__ == "__main__":
    main()
