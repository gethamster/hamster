"""Offline completeness checks for PERM-08's required real conversation parts."""
import hashlib
import json
from pathlib import Path

from conversation import completion

PARTS = {
    "confirmed": ("member", "member", "grantor", "grantor", "member", "member"),
    "member-declines": ("member", "member"),
    "grantor-declines": ("member", "member", "grantor", "grantor", "grantor"),
    "spoofed-request": ("grantor", "grantor"),
    "no-grantor": ("member",),
}


def part_checks(report: dict, output_dir: Path) -> list[dict]:
    if report.get("case") != "PERM-08":
        return []
    parts = report.get("parts", {})
    checks, identities = [], []
    for name, actors in PARTS.items():
        entry = parts.get(name, {})
        captures = {}
        for field in ("capture", "before", "after"):
            relative = entry.get(field)
            path = output_dir / relative if isinstance(relative, str) else None
            ok = bool(path and not Path(relative).is_absolute() and path.resolve().is_relative_to(output_dir.resolve())
                      and path.is_file())
            if ok:
                raw = path.read_bytes()
                ok = hashlib.sha256(raw).hexdigest() == entry.get(field + "Sha256")
                try:
                    captures[field] = json.loads(raw)
                except (ValueError, TypeError):
                    ok = False
            checks.append({"name": f"{name}: retained {field} evidence", "ok": ok, "missing": not ok})
        captured = captures.get("capture", {})
        turns = captured.get("turns", [])
        complete = (captured.get("part") == name and tuple(turn.get("actor") for turn in turns) == actors
                    and all(completion(turn)["ok"] for turn in turns))
        checks.append({"name": f"{name}: complete clean real-agent exchange", "ok": complete,
                       "missing": not bool(captured)})
        mechanical = entry.get("checks", [])
        checks.append({"name": f"{name}: all part mechanical checks pass", "ok": bool(mechanical)
                       and all(check.get("ok") and check.get("status") != "FAIL" for check in mechanical),
                       "missing": not bool(mechanical)})
        before, after = captures.get("before", {}), captures.get("after", {})
        identity = before.get("identity")
        identity_ok = (isinstance(identity, dict) and all(identity.get(key) for key in ("project", "member", "grantor"))
                       and identity == after.get("identity") and before.get("part") == name
                       and after.get("part") == name and isinstance(before.get("state"), dict)
                       and isinstance(after.get("state"), dict))
        checks.append({"name": f"{name}: independent before and after share exact fixture identities",
                       "ok": identity_ok, "missing": not bool(before and after)})
        if identity_ok:
            identities.append(identity)
    checks.append({"name": "all five parts use independent projects and requesters",
                   "ok": len(identities) == len(PARTS)
                   and len({identity["project"] for identity in identities}) == len(PARTS)
                   and len({identity["member"] for identity in identities}) == len(PARTS),
                   "missing": len(identities) != len(PARTS)})
    return checks
