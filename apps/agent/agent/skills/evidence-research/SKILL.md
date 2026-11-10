---
name: evidence-research
description: Gather and synthesize evidence for a bounded question with exact provenance, currentness, and audience limits.
---

# Evidence Research

Start with the question, scope, and decision the evidence should support. Search authorized workspace sources and available external research. Inspect primary sources for technical or consequential claims and verify unstable information with current evidence when such research is available.

For questions about the project's code, use `research_list` to find connected repositories. Use `research_search` to find the place in whichever repositories the question spans (mode `paths` for files by name, `files` for files that contain a match, `lines` for the matching lines; `path` narrows to a directory or glob), and `research_read` to read the lines around it, not the whole file. Cite the repository, commit, and path for each finding.

Keep a compact evidence ledger: claim, source reference, observation date or version, scope, and confidence. Quote only relevant source material; separate facts from inference. Reconcile conflicting sources by their authority, applicability, and currentness rather than choosing the convenient answer. A search hit is a lead, not a verified claim.

Return a synthesis that answers the question and identifies material gaps. Use only actual returned references; do not generate plausible links or cite private evidence to a broader audience. If a needed source is inaccessible, say which conclusion remains unsupported without disclosing hidden resource metadata. Stop when the evidence is sufficient for the bounded decision.
