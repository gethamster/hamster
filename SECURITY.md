# Security Policy

Hamster maintains Hamster OSS and handles security reports for it.

## Reporting a vulnerability

Report vulnerabilities through
[GitHub's private reporting form](https://github.com/gethamster/oss-system/security/advisories/new)
(**Report a vulnerability** on the repository's Security tab), or by email to
**max@tryhamster.com**. Only you and the
Hamster maintainers can see the report. Do not disclose vulnerabilities in
public issues, discussions or pull requests.

If the problem is in one of the projects Hamster OSS is built on, report it there
too: [Adam](https://github.com/gethamster/adam/security/policy), our
[OpenShell fork](https://github.com/gethamster/oss-openshell/security/policy) or the
[OpenShell microVM driver](https://github.com/gethamster/oss-openshell-kata/security/policy).

Include:

- The affected release or commit.
- What the problem is, its impact, and what an attacker needs to exploit it.
  Studio authorizes every request and every sandbox operation, and the code a
  delivery sandbox runs is treated as untrusted. A way for one member, project,
  team or sandbox to reach another's data or credentials is in scope.
- Reproduction steps and what you observed, or the code path that shows it.
- The relevant configuration, with secrets and personal information removed.

AI tools may help you investigate and write the report, but a person must check
it and be able to explain the attack. Raw scanner output or agent transcripts on
their own are not enough.

## What to expect

We acknowledge the report, assess it, and agree a disclosure date with you.
Please keep the details confidential until then. We aim to publish a GitHub
security advisory together with a fix or a mitigation.

## Supported versions

Security fixes land on `main` and ship in the next release. Older releases do
not receive backports.
