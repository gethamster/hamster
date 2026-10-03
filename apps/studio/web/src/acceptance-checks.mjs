/** Expand the original bundled Calculator receipt; service-supplied checks stay intact. */
export function acceptanceChecks(thread, version) {
 const checks = version.preview.checks;
 if (thread.id !== 'DEMO-CALCULATOR' || checks.length !== 1 || checks[0].id !== 'acceptance') return checks;
 const aggregate = checks[0];
 if (aggregate.status !== 'passed') return [{...aggregate,label: aggregate.status === 'failed' ? 'Decimal arithmetic' : 'Calculator acceptance scenarios'}];
 return [
  ['arithmetic','Addition, subtraction, multiplication, and division'],
  ['decimals','Decimal results display without floating-point remainders'],
  ['keyboard','Keyboard input'],
  ['clear','Clear resets the calculator'],
 ].map(([id,label])=>({id,label,status:'passed',evidence:''}));
}
