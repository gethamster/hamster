import json, os, pathlib, shutil, subprocess, tempfile, time
GIB = 1024**3
root = pathlib.Path(tempfile.mkdtemp(prefix="horde-storage-canary-", dir="/workspace"))
env = dict(os.environ)
for key in list(env):
    if key.startswith(("HORDE_", "CODEHORDE_")):
        env.pop(key)
env["XDG_CONFIG_HOME"] = str(root / "config")
env["HOME"] = str(root / "home")
(root / "config/horde").mkdir(parents=True)
(root / "home").mkdir()
(root / "config/horde/config.toml").write_text("concurrency = 1\n")
data = root / "data"
cache = root / "cache.bin"
log = open(root / "daemon.log", "w")
daemon = subprocess.Popen(["horde", "--data-dir", str(data), "daemon"], env=env, stdout=log, stderr=log)
def cli(*args):
    result = subprocess.run(["horde", "--data-dir", str(data), *args], env=env, text=True, capture_output=True, timeout=20)
    if result.returncode:
        raise RuntimeError(result.stderr)
    return json.loads(result.stdout)
def call(name, args):
    return cli("call", name, json.dumps(args))
def wait(test, seconds=30):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        result = test()
        if result: return result
        time.sleep(0.25)
    raise RuntimeError("canary condition timed out")
try:
    wait(lambda: (data / "daemon.sock").exists())
    baseline = shutil.disk_usage(root).free
    assert baseline > 64*GIB, "need 64 GiB free for the bounded cache canary"
    call("runtime_storage_configure", {"min_free_bytes": GIB, "warning_free_bytes": baseline-15*GIB, "resume_free_bytes": baseline-5*GIB, "automatic_cleanup": False, "watch_paths": [str(root)]})
    block = bytes(16*1024**2)
    with cache.open("wb") as stream:
        for i in range(30*64):
            stream.write(block)
        stream.flush()
        os.fsync(stream.fileno())
    used = cache.stat().st_blocks*512
    assert used >= 30*GIB, "cache allocation must consume actual disk blocks"
    pressured = wait(lambda: (s if (s:=call("runtime_storage_status", {}))["pressure"] else None))
    assert pressured["state"] == "cleanup_requested" and not pressured["paused"]
    capabilities = call("runtime_capabilities", {})
    print("PRESSURE", json.dumps({"state": pressured["state"], "allocated_bytes": used, "capacity": capabilities["runtimes"][0]["capacity"]}), flush=True)
    assert capabilities["runtimes"][0]["capacity"]["available"] == 0
    repo = root / "repo"
    (repo / ".horde/templates").mkdir(parents=True)
    (repo / ".horde/templates/cache-proof.toml").write_text('name = "cache-proof"\nversion = "1.0.0"\ninputs = ["task"]\n[[steps]]\nid = "verify"\nkind = "command"\ncommand = ["sh", "-c", "printf recovered > receipt.txt"]\n')
    for args in [["init", "-b", "main"], ["config", "user.name", "Canary"], ["config", "user.email", "canary@invalid"], ["add", "."], ["commit", "-m", "test: cache canary"]]:
        subprocess.run(["git", "-C", str(repo), *args], check=True, capture_output=True)
    project = call("project_create", {"slug": "cache-canary", "concurrency": 1})["id"]
    call("project_runtime_grant", {"project": project, "runtime": "local"})
    call("project_repo_add", {"project": project, "path": str(repo)})
    task = call("submit_task", {"project": project, "repo": str(repo), "objective": "Prove storage recovery admits queued work", "template": "cache-proof"})["id"]
    time.sleep(2)
    held = cli("inspect", task)
    print("HELD", json.dumps({"task": task, "attempts": held["attempts"], "queue": held["project_runtime"]["queue"]}), flush=True)
    assert not held["attempts"], "work must not start under pressure"
    assert any("disk space" in row["reason"] for row in held["project_runtime"]["queue"])
    cleanup = root / "cleanup.py"
    cleanup.write_text("from pathlib import Path\nPath(" + repr(str(cache)) + ").unlink(missing_ok=True)\n")
    call("runtime_storage_configure", {"cleanup_command": ["/usr/bin/python3", str(cleanup)]})
    recovered = wait(lambda: (s if not (s:=call("runtime_storage_status", {}))["pressure"] and not cache.exists() else None), 60)
    done = wait(lambda: (s if (s:=cli("inspect", task))["task"]["status"] == "succeeded" else None), 30)
    proof = {"cache_bytes": used, "pressure_state": pressured["state"], "held_task": task, "held_attempts": len(held.get("attempts", [])), "recovered_state": recovered["state"], "cleanup_hook": recovered["cleanup_hook"], "task_status": done["task"]["status"]}
    pathlib.Path("storage-proof.json").write_text(json.dumps(proof, indent=2)+"\n")
    assert recovered["cleanup_hook"]["success"]
    subprocess.run(["git", "add", "storage-proof.json"], check=True)
    subprocess.run(["git", "-c", "user.name=Canary", "-c", "user.email=canary@invalid", "commit", "-m", "test: record cache pressure recovery"], check=True)
    print("PROOF", json.dumps(proof), flush=True)
finally:
    cache.unlink(missing_ok=True)
    daemon.terminate()
    try: daemon.wait(timeout=10)
    except subprocess.TimeoutExpired:
        daemon.kill(); daemon.wait()
    log.close()
    shutil.rmtree(root)
