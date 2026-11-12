/** Read the BDD definitions and the current result table from their owning documents. */
export function parseEvalCatalog(contracts, results, evidenceSections = {}) {
  const recordHeadings = [...results.matchAll(/^## (.+)$/gm)];
  const records = new Map(recordHeadings.map((heading, index) => [heading[1], {
    title: heading[1],
    content: results.slice(heading.index + heading[0].length, recordHeadings[index + 1]?.index ?? results.length).trim(),
  }]));
  const checklistStart = results.indexOf("## Scenario checklist\n");
  if (checklistStart < 0) throw new Error("The evaluation ledger has no scenario checklist");
  const remaining = results.slice(checklistStart + "## Scenario checklist\n".length);
  const checklistEnd = remaining.search(/^## /m);
  const checklist = checklistEnd < 0 ? remaining : remaining.slice(0, checklistEnd);
  const statuses = new Map([...checklist.matchAll(/^\| ([A-Z]+-\d{2}) \| (PASS|PARTIAL|PENDING|NOT RUN|FAIL|BLOCKED) \|(?: (.+) \|)?$/gm)]
    .map(([, id, status, note]) => [id, { status, ...(note === undefined ? {} : { note }) }]));
  const headings = [...contracts.matchAll(/^### ([A-Z]+-\d{2}) — (.+)$/gm)];
  return headings.map((heading, index) => {
    const [, id, title] = heading;
    const result = statuses.get(id);
    if (!result) throw new Error(`No recorded evaluation status for ${id}`);
    const section = contracts.slice(heading.index + heading[0].length, headings[index + 1]?.index ?? contracts.length);
    const end = section.search(/^## /m);
    const content = (end < 0 ? section : section.slice(0, end)).trim().replace(/\n(?=\*\*(Given|When|Then)\*\*)/g, "\n\n");
    const markers = [...content.matchAll(/^\*\*(Given|When|Then|Evidence:)\*\*\s*/gm)];
    const phases = Object.fromEntries(markers.map((marker, position) => [
      marker[1].replace(":", "").toLowerCase(),
      content.slice(marker.index + marker[0].length, markers[position + 1]?.index ?? content.length).trim(),
    ]));
    if (!phases.given || !phases.when || !phases.then) throw new Error(`Incomplete BDD scenario for ${id}`);
    const evidenceRecords = (evidenceSections[id] ?? []).map(title => {
      const record = records.get(title);
      if (!record) throw new Error(`Missing evidence record for ${id}: ${title}`);
      return record;
    });
    return { id, title, content, given: phases.given, when: phases.when, then: phases.then, evidence: phases.evidence ?? "", records: evidenceRecords, ...result };
  });
}
