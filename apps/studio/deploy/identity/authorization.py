"""Reconcile installation service principals and their OIDC clients in Zitadel.

Resource grants stay in System. This creates identities, one API audience, and
the confidential exchange client; no customer resources become identity objects.
"""
import json
import uuid


def reconcile(state, issuer, org, project, request, write, check_private, ca_file=None, transport_origin=None):
    """Reconcile the service principals and write each one's private identity file.

    `transport_origin` is the identity service's own loopback listener, such as
    `http://127.0.0.1:17314`. When given, each identity file names it as
    `issuer_transport_origin`, so a service on this host sends its discovery, key, token
    and introspection requests there and not through the public route. Each service still
    verifies the public `issuer` in metadata and tokens.
    """
    def read(name):
        path = state / name
        if not path.exists():
            return None
        check_private(path)
        return json.loads(path.read_text())

    def save(name, value):
        write(state / name, json.dumps(value, indent=2))

    def call(path, data=None, method=None):
        return request(path, data, method)

    # Stable IDs are reserved before creation so a retry cannot create another actor.
    actors = read("service-principals.json") or {}
    for role in ("studio", "runtime", "sandbox-owner", "network-policy"):
        if role not in actors:
            actors[role] = {"subject": str(uuid.uuid4()), "state": "pending"}
    save("service-principals.json", actors)
    for role, actor in actors.items():
        subject = actor["subject"]
        try:
            user = call(f"/v2/users/{subject}")["user"]
        except RuntimeError as error:
            if "HTTP 404" not in str(error) or actor["state"] != "pending":
                raise
            call("/v2/users/new", {"userId": subject, "organizationId": org,
                 "username": f"system-{role}-{subject}", "machine": {
                     "name": f"System {role}", "description": f"Installation {role} service",
                     "accessTokenType": "ACCESS_TOKEN_TYPE_JWT"}})
            user = call(f"/v2/users/{subject}")["user"]
        if (user.get("userId") != subject or user.get("details", {}).get("resourceOwner") != org
                or "machine" not in user or user.get("state") != "USER_STATE_ACTIVE"):
            raise ValueError(f"registered {role} principal is not the active installation machine")
        actor["clientId"] = user["preferredLoginName"]
        credential = state / f"{role}-client-secret"
        if not credential.exists():
            if actor["state"] == "active":
                raise ValueError(f"{role} credential is missing; explicit rotation is required")
            secret = call(f"/v2/users/{subject}/secret", {})["clientSecret"]
            write(credential, secret)
        check_private(credential)
        actor["state"] = "active"
        save("service-principals.json", actors)

    apps = call(f"/management/v1/projects/{project}/apps/_search", {"query": {"limit": 100}}).get("result", [])

    def application(name, kind, body, receipt):
        record = read(receipt)
        found = next((app for app in apps if app["name"] == name), None)
        if record:
            if not found or found["id"] != record["appId"]:
                raise ValueError(f"registered {name} client has changed")
            check_private(state / record["secretFile"])
            return record
        if found:
            raise ValueError(f"{name} exists without its private credential receipt; reconcile explicitly")
        value = call(f"/management/v1/projects/{project}/apps/{kind}", {"name": name, **body})
        secret_file = receipt.removesuffix(".json") + "-secret"
        write(state / secret_file, value["clientSecret"])
        record = {"appId": value["appId"], "clientId": value["clientId"], "secretFile": secret_file}
        save(receipt, record)
        return record

    api = application("System API", "api", {"authMethodType": "API_AUTH_METHOD_TYPE_BASIC"}, "api-client.json")
    exchange = application("System agent exchange", "oidc", {
        # Zitadel requires a response type and its matching grant even for a
        # token-exchange client. No redirect URI is registered for browser use.
        "redirectUris": [], "responseTypes": ["OIDC_RESPONSE_TYPE_CODE"],
        "grantTypes": ["OIDC_GRANT_TYPE_AUTHORIZATION_CODE", "OIDC_GRANT_TYPE_TOKEN_EXCHANGE"], "appType": "OIDC_APP_TYPE_WEB",
        "authMethodType": "OIDC_AUTH_METHOD_TYPE_BASIC", "accessTokenType": "OIDC_TOKEN_TYPE_JWT",
        "version": "OIDC_VERSION_1_0"}, "exchange-client.json")

    for role, actor in actors.items():
        configuration = {
            "issuer": issuer, "subject": actor["subject"], "audience": project,
            "client_id": actor["clientId"], "client_secret_file": str(state / f"{role}-client-secret"),
            "introspection_client_id": api["clientId"],
            "introspection_client_secret_file": str(state / api["secretFile"]),
            "scopes": ["openid", f"urn:zitadel:iam:org:project:id:{project}:aud"],
            "max_lifetime_seconds": 300,
        }
        if ca_file is not None:
            check_private(ca_file)
            configuration["issuer_ca_file"] = str(ca_file)
        if transport_origin is not None:
            configuration["issuer_transport_origin"] = transport_origin
        save(f"{role}-identity.json", configuration)
    save("session-principal.json", {"issuer": issuer, "subject": actors["studio"]["subject"]})
    return {
        "SYSTEM_SERVICE_AUDIENCE": project,
        "SYSTEM_SERVICE_IDENTITY_FILE": str(state / "studio-identity.json"),
        "SYSTEM_STUDIO_IDENTITY_FILE": str(state / "studio-identity.json"),
        "SYSTEM_SESSION_PRINCIPAL": json.dumps({"issuer": issuer, "subject": actors["studio"]["subject"]}, separators=(",", ":")),
        "SYSTEM_RUNTIME_IDENTITY_FILE": str(state / "runtime-identity.json"),
        "SYSTEM_OWNER_IDENTITY_FILE": str(state / "sandbox-owner-identity.json"),
        "SYSTEM_POLICY_IDENTITY_FILE": str(state / "network-policy-identity.json"),
        "SYSTEM_AGENT_SERVICE_SUBJECT": actors["runtime"]["subject"],
        "SYSTEM_OWNER_SUBJECT": actors["sandbox-owner"]["subject"],
        "SYSTEM_TOKEN_EXCHANGE_CLIENT_ID": exchange["clientId"],
        "SYSTEM_TOKEN_EXCHANGE_CLIENT_SECRET_FILE": str(state / exchange["secretFile"]),
    }


def signing_key(state, request, write, check_private):
    """Use Ed25519 for new installations; never rotate an installed issuer here.

    New installations stay on Ed25519 until every verifier that accepts RSA (Studio,
    sandbox access, the agent and OpenShell) is released on every track. On 5 December
    new installations signed with RSA-4096 while the released verifiers accepted only
    Ed25519, and a fresh Linux install could not start Chief's owner sandbox. Moving
    new installations to RSA is a separate change once those consumers ship."""
    prefix = "/zitadel.webkey.v2.WebKeyService/"
    keys = request(prefix + "ListWebKeys", {}, None).get("webKeys", [])
    active = [key for key in keys if key.get("state") == "STATE_ACTIVE"]
    if (state / "installation.json").exists():
        if not active:
            raise RuntimeError("The installed identity service has no active signing key. Restore its signing key before restarting.")
        # Existing issuers need an explicit, staged rotation after every client
        # can verify the new algorithm and has refreshed its cached public keys.
        return
    if any("ed25519" in key for key in active):
        return
    path = state / "ed25519-key.json"
    if path.exists():
        check_private(path)
        record = json.loads(path.read_text())
    else:
        key = request(prefix + "CreateWebKey", {"ed25519": {}}, None)
        record = {"id": key["id"]}
        write(path, json.dumps(record))
    # This issuer has no completed installation and therefore no cached clients.
    request(prefix + "ActivateWebKey", {"id": record["id"]}, None)
