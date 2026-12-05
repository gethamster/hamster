#!/usr/bin/env python3
"""Exercise an extracted native package with synthetic local-only configuration."""
import argparse
import base64
import json
import os
import pathlib
import re
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request

sys.dont_write_bytecode = True
import native_package as package


def unsigned(value):
    return base64.urlsafe_b64encode(json.dumps(value).encode()).decode().rstrip("=")


def launch_environment(state, manifest):
    env = package.clean_environment()
    env.update({"SYSTEM_AGENT_STATE_DIR": str(state),
                "SYSTEM_AGENT_INTERNAL_SECRET": secrets.token_hex(32),
                "SYSTEM_OBSERVATION_SPOOL": str(state / "observations"),
                "ADAM_OAUTH_SECRET": secrets.token_hex(32),
                "ADAM_LOCAL_MODE": "loopback-compose",
                "ADAM_STUDIO_TOOLS_URL": "http://127.0.0.1:1/",
                # Synthetic fixture keys; this smoke never sends a callback.
                "SYSTEM_SESSION_VERIFY_KEY": "uuem2cjf" + "iViMXPMTWz0htskC5C6kFdr2KiNM1c9KL0k",
                "SYSTEM_CALLBACK_SIGNING_KEY": "HsdYH01b" + "xIw5q9Rau3RjCWUtQLT-v-UZEb7B3AW0xRs",
                "SYSTEM_SESSION_PRINCIPAL": json.dumps({
                    "issuer": "https://identity.example.invalid", "subject": "system-package-smoke"}),
                "SYSTEM_AGENT_PRINCIPAL": json.dumps({
                    "issuer": "https://identity.example.invalid", "subject": "runtime-package-smoke"}),
                "ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON": json.dumps({
                    "11111111-1111-4111-8111-111111111111": {
                        "applicationId": "system-agent", "revision": manifest["application"]["revision"]}})})
    provider = manifest["build"]["execution"]["modelProvider"]
    if provider == "vertex":
        # Public startup binding only. This smoke never invokes a model or metadata.
        env.update({"SYSTEM_AGENT_NATIVE_BUDGETS": "1",
                    "SYSTEM_AGENT_VERTEX_PROJECT": "native-smoke",
                    "SYSTEM_AGENT_VERTEX_LOCATION": "global",
                    "SYSTEM_AGENT_VERTEX_SERVICE_ACCOUNT":
                        "native-smoke@native-smoke.iam.gserviceaccount.com"})
    elif provider in ("openrouter", "tuara"):
        env[{"openrouter": "OPENROUTER_API_KEY", "tuara": "TUARA_API_KEY"}[provider]] = "synthetic-package-smoke-only"
    elif provider == "chatgpt":
        # Synthetic parser fixture, never an owner credential or provider request.
        account = "package-smoke-only"
        payload = {"exp": int(time.time()) + 3600,
                   "https://api.openai.com/auth": {"chatgpt_account_id": account}}
        token = unsigned({"alg": "none", "typ": "JWT"}) + "." + unsigned(payload) + "."
        fixture = state / "synthetic-access.json"
        fixture.write_text(json.dumps({"auth_mode": "chatgpt",
                                      "tokens": {"access_token": token, "account_id": account}}))
        fixture.chmod(0o600)
        env["SYSTEM_AGENT_CHATGPT_ACCESS_FILE"] = str(fixture)
    return env


def rejected(root, message):
    try:
        package.verify(root)
    except (ValueError, KeyError, OSError):
        return
    raise AssertionError(message)


def started_deployment(log_path, expected):
    # The SDK writes this public identity before opening its listener. Do not
    # publish startup logs or infer identity from a healthy HTTP response.
    assert log_path.stat().st_size <= 1024 * 1024, "Native deployment identity log exceeded bound"
    identities = re.findall(r"^adam serve: deployment (build:[0-9a-f]{32}) on ",
                            log_path.read_text(errors="replace"), re.M)
    assert identities == [expected], "Native deployment identity does not match the package"
    return identities[0]


def smoke(root, launch=True, evidence=None):
    manifest = package.verify(root)
    with tempfile.TemporaryDirectory(prefix="system-package-smoke-") as directory:
        temporary = pathlib.Path(directory).resolve()
        state = temporary / "state"
        state.mkdir(mode=0o700)
        env = launch_environment(state, manifest)
        helper = root / "bin/native_package.py"
        command = [sys.executable, str(helper), "launch", "--package", str(root)]
        # This is an actual owning-revision admission failure, before native serve.
        denied = dict(env)
        denied["ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON"] = json.dumps({
            "11111111-1111-4111-8111-111111111111": {"applicationId": "system-agent", "revision": "wrong"}})
        result = subprocess.run(command, env=denied, capture_output=True, timeout=15)
        assert result.returncode == 2 and not (state / "applications").exists()
        if launch:
            with socket.socket() as listener:
                listener.bind(("127.0.0.1", 0))
                port = listener.getsockname()[1]
            with (temporary / "startup.private.log").open("wb") as log:
                process = subprocess.Popen(command + ["--", "--host", "127.0.0.1", "--port", str(port)],
                                           env=env, cwd=root, stdout=log, stderr=log)
                try:
                    deadline = time.monotonic() + 30
                    while time.monotonic() < deadline:
                        assert process.poll() is None, "Native package exited before listening"
                        try:
                            with urllib.request.urlopen(f"http://127.0.0.1:{port}/", timeout=1) as response:
                                assert response.status == 200
                            break
                        except OSError:
                            time.sleep(0.1)
                    else:
                        raise AssertionError("Native package did not become ready")
                    started_deployment(temporary / "startup.private.log",
                                       manifest["artifacts"]["nativeDeploymentId"])
                finally:
                    process.terminate()
                    try:
                        process.wait(timeout=15)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait(timeout=5)
                    if evidence:
                        package.private_directory(evidence)
                        log.flush()
                        shutil.copyfile(temporary / "startup.private.log", evidence / "startup.private.log")
                        (evidence / "startup.private.log").chmod(0o600)
            runtime = package.runtime_snapshot(root, state, manifest)
            assert not (root / "app/.adam/oauth.db").exists()
            assert not (root / "app/.adam/oauth.secret").exists()
            assert (runtime / ".adam/oauth.db").exists()
            # Persisted runs belong to the original namespace; the helper never
            # invents a compatible-deployment grant or copies prior OAuth state.
            assert "ADAM_COMPATIBLE_DEPLOYMENTS_JSON" not in env
            victim = runtime / ".adam/compile/module-map.json"
            victim.chmod(0o600)
            victim.write_bytes(victim.read_bytes() + b" ")
            result = subprocess.run(command, env=env, capture_output=True, timeout=15)
            assert result.returncode == 2, "Changed private compiler snapshot was admitted"
        original = root / "bin/system-agent"
        for relative in ("bin/system-agent", "app/.adam/compile/module-map.json", "app/agent/agent.rs"):
            candidate = temporary / ("changed-" + pathlib.Path(relative).name)
            shutil.copytree(root, candidate)
            victim = candidate / relative
            victim.chmod(0o600)
            victim.write_bytes(victim.read_bytes() + b" ")
            rejected(candidate, "Changed native artifact was admitted")
        extra = temporary / "unlisted"
        shutil.copytree(root, extra)
        (extra / "operator.env").write_text("SYNTHETIC_PRIVATE_STATE=not-a-credential\n")
        rejected(extra, "Unlisted private configuration was admitted")
        assert package.digest(original) == manifest["artifacts"]["binarySha256"]
        package.verify(root)
    print(json.dumps({"packageVerified": True, "nativeLaunch": launch, "nativeDeploymentIdentityVerified": launch,
                      "owningRevisionMismatchRejected": True, "changedArtifactsRejected": True,
                      "unlistedConfigurationRejected": True, "ownerCredentialsUsed": False,
                      "modelInvocations": 0, "immutableInstallUnchanged": True}))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--package", type=pathlib.Path, required=True)
    parser.add_argument("--verify-only", action="store_true")
    parser.add_argument("--evidence-dir", type=pathlib.Path)
    options = parser.parse_args()
    try:
        smoke(options.package.absolute(), not options.verify_only,
              options.evidence_dir.resolve() if options.evidence_dir else None)
    except (AssertionError, ValueError, KeyError, OSError, subprocess.SubprocessError):
        print("Native package smoke failed; private startup output was not published.", file=sys.stderr)
        sys.exit(1)
